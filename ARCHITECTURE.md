# DeepRusting Harness 架构

DeepRusting 是 deeppyro 的 Rust 重写：同一套"会话是事实日志"的语义，同一个插件化内核，
但用 Rust 的类型系统把契约钉死。范本有两个——`D:\Code\deeppyro`（行为与 schema）和
DSH（seam/impl 分离、bundle 即配置补丁、UI 状态是日志投影）。

## 1. 分层

```
                    ┌──────────────┐
                    │  drust-cli   │  headless 入口，唯一可执行文件
                    └──────┬───────┘
                           │
   ┌───────────────┬───────┴────────┬──────────────────┐
   │ drust-headless│   drust-agent  │  drust-kernel    │  ← 组装 + 插件
   │  (会话/运行)   │  (turn 循环)    │  (typed DI)      │
   └───────┬───────┴───────┬────────┴──────────────────┘
           │               │
   ┌───────┴───────┐ ┌─────┴──────────┐ ┌────────────────────┐
   │ drust-session │ │  drust-llm     │ │ drust-tools (seam) │
   │  JSONL 日志    │ │  provider seam │ │ drust-tools-builtin│
   └───────┬───────┘ └─────┬──────────┘ └────────────────────┘
           │               │
           └───────┬───────┘
                   │
             ┌─────┴─────┐
             │drust-core │  消息/ID/时间，无 IO 无 tokio
             └───────────┘
```

两条硬边界，靠 `cargo tree` 就能验：

1. `drust-core` 不依赖 tokio / reqwest / clap / 任何 IO crate。它是纯数据与校验。
2. `drust-session` 不依赖 provider、tools、agent。它只认事件，不认模型。

## 2. 会话日志是唯一事实

- 一个会话一个文件：`<DRUST_HOME>/sessions/<session-id>.jsonl`，首行 header，其后每行一个事件。
- 写入是单写者 + 锁文件 + 每次 append 都 fsync；seq 连续、ts 非减由 writer 保证。
- **不存 token 增量**：一个 step 只写一条 `assistant.message`。流式只活在前端。
- 所有 UI 状态都是 `fold(header, events)` 的纯函数投影（见 `drust-session::fold`）。
  这保证回放、断点续跑、导出、评测读的是同一份数据。

### 2.1 续跑（resume）

`AgentLoop::resume` 只做一件事：找最后一条 `run.started`，确认它后面没有 `run.finished`，
据此恢复 run_id / turn_id / trace_id / budgets / 已发起的 tool_calls，然后接着往下走。

- **不重写任何历史事件**：不补 `turn.started`、不重发 `user.message`、不重放工具调用。
- 崩溃时未配对的 `tool.call` 不重试；`fold` 会为它派生一条 repair 消息
  （"tool result was never recorded…"），模型看到的就是"这个工具没有返回"。
- 恢复不了（会话已收尾）就报 `NothingToResume`，且一个字节都不写。
- 续跑和前一轮共享同一个会话文件、同一个锁，所以第二个写者依然会被 `SessionLocked` 挡住。

### 2.2 遥测：trace 与 usage

跑一次 run 会写三份互不混淆的数据：

- `sessions/<id>.jsonl`：事实。模型看到什么、工具返回什么，全在这里。
- `traces/<run_id>.jsonl`：证据。只有 hash、计数、时延、id，**没有正文**
  （`run_started` / `model_call` / `tool_call` / `run_finished` 四种行）。
- `usage/usage.jsonl`：账本。每个 run 一行 run_id / session_id / tokens / cost_usd。

trace 里的 `request_hash` 是对"system + 每条消息 + 工具名"逐行拼接后的 sha256，
`args_hash` 是对工具实参的 sha256；因此同一份 trace 可以离线对比"改了什么导致行为变了"，
又不会把用户正文泄到证据文件里（crates/drust-telemetry）。

### 2.3 上下文压缩（compaction）

压缩是"会话里新增一条事实"，不是改写历史：

- 策略 `CompactionPolicy { threshold_tokens, keep_recent, min_messages }`，默认 6000/6/4，
  `threshold_tokens == 0` 即关闭（CLI：`--compact-threshold` / `--compact-keep-recent` / `--compact-min-messages`）。
- 选取区间是纯函数 `select_range`：起点固定为 0，终点取 `len - keep_recent`；
  若切点前紧邻"带 tool_call 的 assistant"且其后紧跟 tool 结果，终点前移——宁可少压，也不制造悬空配对。
- 摘要由同一个 provider 发一次**旁路请求**（无工具、temperature 0），**先拿到文本再写事件**；
  摘要为空则什么都不写（绝不写占位事件）。旁路请求不计入 `BudgetUsage`，也不触发 step 钩子。
- 摘要消息的 `source` 是 `compaction { compaction_id }`，id 由 `session_id + 首条 id + 末条 id` 的 sha256 决定，
  因此**重放会算出同一个 compaction_id**。
- `fold` 把 `covers` 覆盖的连续块原位替换成摘要；`covers` 必须非空、互异、连续且都存在。
  不合法时只记 `FoldIssue` 并把摘要追加到末尾——摘要永远不丢，日志永远可恢复。

### 2.4 流式输出（不落盘）

边跑边报只走一条通道：loop 的 `RunHooks`。headless 的 `StreamHooks` 把回调翻译成 `TurnEvent`，
经 tokio mpsc 推给前端；桌面端用 Tauri `Channel` 把它转成 IPC 消息。

- 10 种事件：`turn_started` / `text_delta` / `reasoning_delta` / `assistant_message` /
  `tool_call_started` / `tool_finished` / `usage` / `compacted` / `turn_finished` / `error`；
  serde 形状是 `tag = "type"`、字段 camelCase（与前端 `js/bridge.js` 一一对应）。
- 取消是**事实**不是猜测：`CancelToken` 绑定 loop 的 `AtomicBool`，置位后 loop 自己写
  `turn.ended { reason: aborted, by: user }`，前端只是显示。
- 流式事件不是事实：进程崩了，日志里只有那条 `assistant.message`，重放不会重新产生 delta。

### 2.5 标题：推导出来的投影

会话没有 `session.title` 事件时，标题由`drust_headless::view::derive_title` 现算：
取首条 user 消息的第一行，去掉包裹的引号/书名号，空白折叠，30 字截断加 `…`。
纯函数，同一份日志永远得到同一个标题；**不写回日志**，所以不会多出一种"事实"。
侧栏（`list_rows`）和对话区（`load_view`）用同一个函数，两处不会打架。

## 3. 事件与关联

- envelope：`seq / ts / run_id? / turn_id? / step_id? / trace_id?` + `type` + `data`。
- 关联强度由事件类型决定（`EventKind::correlation()`）：
  run.* 只带 run；turn.* 只带 run+turn；step 内事件四件套齐全；状态事件（title/todo/…）全可选。
- 未知事件类型读取即失败；`plugin.<id>.<event>` 例外，只校验 envelope。

## 4. 插件内核（drust-kernel）

四要素跟 DSH 对齐：`id` / `requires` / `schema`（JSON Schema）/ `apply(ctx, config)`。

- 服务是**类型化**的：`ctx.provide::<T>(v)` / `ctx.require::<T>()`，没有字符串服务名。
- 启动顺序由 `requires` 拓扑排序决定，环和未知依赖都在 build 期报错。
- 配置用 JSON Merge Patch 分层叠加（bundle → 用户 → 显式 patch），
  所以"产品变体"是配置补丁，不是 `cfg!` 分支。
- bundle 是 `[[plugins]]` 的层叠：同 id 后层即 patch（`config` 用 JSON Merge Patch 叠、
  `plugin` 变了直接报错），`before` / `after` 与 `requires` 一起参与拓扑排序，
  `critical = false` 的缺失插件告警后跳过。

## 5. 工具

- `drust-tools` 只有 trait + registry：名字、描述、JSON Schema、`parallel_safe`、`requires_approval`。
- 具体工具在 `drust-tools-builtin`（read_file / write_file / list_dir / shell）。
- 工具返回 `ToolOutcome{content, is_error}`，loop 把它写成 `tool.result` 事件；
  工具层永远不写日志。

## 6. 里程碑

| 阶段 | 内容 | 验收 |
|---|---|---|
| M0 ✅ | core + session + tools + llm + agent + cli(headless)、run/resume | 真实模型两轮对话落盘（loopback llama.cpp），fold 一致，事件序与关联合规，`resume` 不重写历史 |
| M1 完成 | 续跑 ✅、trace/usage ✅、compaction ✅、CLI 压缩参数 ✅ | 长会话自动压缩；traces 只存 hash/计数；崩溃后 `drust run --resume` 续跑 |
| M2 进行中 | Tauri 桌面 + 复用 dsh-ui-reference 组件 | 桌面端能流式显示、能取消、能回放 |

## 7. 数据目录

```
~/.drust/            # 或 $DRUST_HOME
  sessions/*.jsonl
  traces/<run_id>.jsonl
  usage/usage.jsonl
  plugins.toml
```
与 Python 版的 `~/.dpro` 完全独立：schema 各自演化，不互读。

## 8. 桌面（Tauri）

- `apps/desktop` 是**独立 workspace**（空 `[workspace]` 表阻止被根 workspace 吸入），
  因此 `cargo test --workspace` 不会拖进 WebView2 的工具链。
- 前端零构建：`web/` 是手写 HTML + 普通 CSS + 若干 `<script defer>`，没有 npm、没有打包器。
  `js/bridge.js` 有两套实现——`file://` 下走 mock，Tauri 下走 `invoke` / `Channel`——
  页面代码里没有 `if (window.__TAURI__)` 分支。
- 只暴露六个窄语义命令：`settings_get` / `settings_set` / `session_list` / `session_load` /
  `turn_submit`（带 `Channel`）/ `turn_abort`。绝不暴露 `read_file` / `exec` 这类通用能力，
  否则一次 XSS 就等于任意命令执行。
- `frontendDist` 是**编译期嵌入**的：改完 `web/` 必须重新 `cargo build`，否则窗口还是旧页面。
- `settings_get` 回报**生效值**而不是文件值：文件 → `DRUST_*` 环境变量 → 默认值，
  标了 `baseUrlFromEnv` / `modelFromEnv` 的字段由前端加「（环境变量）」后缀。
  只报文件值会让窗口显示 `deepseek-chat` 而实际跑的是 `DRUST_MODEL`，这是真出现过的 bug。
- 端到端验证只有一条可信路径：CDP。`e2e.mjs` 给应用设
  `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222`，
  用 `Runtime.evaluate` 填输入框并点发送，用 `Page.captureScreenshot` 留证，
  最后打印每一步的 title/model/status/token 与 JS 侧全部 error。
  合成键鼠（`SendKeys` / `SetCursorPos`）打不进 WebView2，别再试了。
- 截图留在 `apps/desktop/shots/`：boot / typed / running / done / settings 各一张。
- **草稿会话不是会话**：新建会话在前端只是个 `draft-<ms>` 占位对象（`bridge.js` 的
  `draftSession`），真正的 `session-<uuid>` 要等第一轮提交时由 Rust 侧建出来。
  所以 `send()` 必须把 draft 当作"没有会话"，给 `turn_submit` 传 `sessionId: null`，
  再 `session/adopt` 回来的 id。直接把 draft id 传下去会被 `SessionId::parse` 拒绝，
  现象是空会话列表下**第一轮就报** `invalid session id "draft-…"` ——这是真出现过的 bug。
- 分发形态：`dist/DeepRusting/` 里是 `drust-desktop.exe` + `DeepRusting.cmd`
  （把 `DRUST_HOME` 指到同目录 `data\`，整个文件夹可搬）+ `data/settings.json`。
  双击 cmd 而不是 exe，否则数据会写进 `%USERPROFILE%\.drust`。

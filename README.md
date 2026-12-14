# DeepRusting Harness

一个用 Rust 写的、日志优先（log-first）的编码 agent。它是同名的 Python 实现 deeppyro 的
Rust 重写，同时把 DeepSeek Harness 的工程结构当作第二范本：**一切能力皆插件、UI 状态是日志投影、
产品变体是配置补丁**。

仓库里只有源码与文档：构建产物（`target/`、`dist/`）和一切会话数据都不入库。

三条不变量，代码里处处守着：

1. **会话日志是唯一事实**。一个会话一个 JSONL 文件，先落盘（fsync）再走下一步。UI、回放、续跑、
   评测读的是同一份数据。
2. **状态是纯函数投影**。`fold(header, events) -> SessionView` 不读时钟、不做 IO，因此任何人都能
   从日志重建"模型当时看到了什么"。
3. **证据与事实分离**。正文只进会话日志；trace 里只有 hash、计数、时延。

## 快速开始

默认连 DeepSeek 的 OpenAI 兼容端点；换 wire 只改配置，不用重编译：

```powershell
# 本地 llama.cpp（OpenAI 兼容）
cargo run -p drust-cli -- --base-url http://127.0.0.1:8000/v1 --model my-model run "列一下当前目录的文件"

# DeepSeek 官方
$env:DRUST_API_KEY = "sk-..."
cargo run -p drust-cli -- --model deepseek-chat run "解释一下这个仓库的目录结构"

# Anthropic 原生 Messages API
$env:DRUST_API_KEY = "sk-ant-..."
cargo run -p drust-cli -- --provider anthropic --model claude-sonnet-4-5 run "解释一下这个仓库的目录结构"
```

常用命令：

```powershell
drust sessions                      # 列出会话（--json 机器可读）
drust run --session <ID> "接着上面那个继续说"   # 在已有会话里再加一轮
drust run --session <ID> --resume   # 续跑上次中断的 run（不带新 prompt）
drust usage                         # token 与成本汇总（按天/按模型/按会话）
drust search "关键字"                # 扫会话正文，命中带会话 id 与事件 seq
drust fork <ID> [--at <SEQ>]        # 从某个完整 turn 边界分叉出新会话（源日志只加一条记录）
drust delete <ID>                   # 删除会话日志（正在写入时拒绝）
drust rename <ID> "新标题"          # 追加一条 session.title 事件，不改会话头
drust eval --cases cases.json --recordings run.jsonl   # 离线回放录制的模型回复，跑断言
drust --mode json run ...           # 每行一个 JSON 事件，便于管道处理
```

全局参数：`--provider deepseek|anthropic|openai`、`--data-dir`、`--model`、`--base-url`、`--api-key`、`--mode text|json|quiet`、`--verbose`。
环境变量回退：`DRUST_PROVIDER`（默认 `deepseek`）、`DRUST_HOME`、`DRUST_MODEL`、`DRUST_BASE_URL`、`DRUST_API_KEY`。
未知 provider kind 会报错并列出注册表里已知的 kind；`model.selected` 事件只记 kind 与 model，不记 key。

行为开关（都可用全局参数覆盖）：

| 参数 | 默认 | 作用 |
|---|---|---|
| `--provider deepseek` / `anthropic` / `openai` | deepseek | 选 wire adapter：deepseek 与 openai 走 chat completions，anthropic 走原生 Messages API + SSE |
| `--compact-threshold` / `--compact-keep-recent` / `--compact-min-messages` / `--compact-target` | 6000 / 6 / 4 / 0（按阈值一半） | 上下文压缩；阈值 0 关闭 |
| `--auto-title` | 关 | 第一轮结束后让模型给会话起标题，写成 `session.title` 事件 |
| `--approval allow` / `deny` | allow | 声明要确认的工具（`shell`）放行还是直接拒 |
| `--no-subagents` | 开 | 不注册委派工具（`subagent` / `team` / 异步那组，整体关闭） |
| `--async-agents` | 关 | 委派改成异步：`spawn_agent` / `wait_agent` / `list_agents` / `send_message` / `interrupt_agent`，`team` 仍保留 |
| `--no-mcp` | 开 | 不加载 `<data-dir>/mcp.toml` |
| `--preset standard` / `minimal` | standard | 能力行固定来自 standard；预设决定工具行来源（standard=全部工具行，minimal=只装文件工具）；`drust presets` 可列出 |
| `--sandbox read-only` / `workspace-write` / `danger-full-access` | danger-full-access | 用 OS 级沙箱约束每个工具调用；workspace-write 的根是当前目录 |
| `--plan` | 关 | 新一轮从只读计划开始：只能读/搜索/改待办，`exit_plan_mode` 之后才允许写文件与执行命令 |
| `--goal-rounds <N>` | 1 | 会话里有 active 目标时自动续跑，最多 N 轮（每轮都是新的 run） |
| `--price-in` / `--price-out` | 内置价目表 | 覆盖当前模型每百万 token 的输入/输出单价（美元）；未覆盖的模型按内置表查 |
| `--no-workspace-diff` | 开 | 关掉每轮前后的 git 快照；关掉后不再写 `workspace.changed` |
| `--stream` | 关 | `run` 把 `TurnEvent` 逐行写成 JSONL（含 `subagent_progress` 与 `subagent_progress_lagged`）；`--resume` 不能与它同用 |
| `--ptc` | 关 | PTC 执行：模型只看到 `run_code`，程序里的工具调用由宿主执行（需要本机 node） |

预设是配置而不是代码分支：`presets/standard.toml` 内嵌在二进制里，运行时可被
`<data-dir>/presets/<name>.toml` 与 `<data-dir>/plugins.toml` 两层补丁覆盖（同 `id` 即 patch）。

沙箱是"默认关、显式开"的：打开 `workspace-write` 后，shell 在受限 token 下运行、
fs 工具在动手前先问策略，往工作区外写会得到 `Access to the path ... is denied`（实测）：

```powershell
drust --sandbox workspace-write run "把构建日志写到 build.log"
drust --sandbox read-only run "总结一下这个仓库"        # 能读不能写
```

沙箱的实现按平台分工：Windows 上是受限 token + 合成 workspace SID + Job Object（真隔离）；
其它平台没有等价设施，退到 `PathGuardSandbox`——它只放行工作区根内的路径读写（词法归一 `..`、
软链也解析），并且 `run()`（执行子进程）**一律拒绝**，宁可失败也不假装执行过。要跑命令要么用
Windows，要么显式 `danger-full-access`。

成本不是猜的：`drust-telemetry` 内置一张价目表（DeepSeek 与 GPT-4o 系列，美元/百万 token），
`usage.jsonl` 每条记录多了 `priced` 与 `parent_session_id`，汇总里的 `unpriced_runs` 用来告诉 UI
「这几次模型不在表里、成本按 0 计」。子代理各自装 telemetry hooks，账按父会话归集，不再少算。

上下文压缩默认开启（估算 token 超过阈值就把最老的一段换成摘要），三个参数都可调：

```powershell
drust --compact-threshold 6000 --compact-keep-recent 6 --compact-min-messages 4 run "..."
drust --compact-threshold 0 run "..."    # 关闭压缩
```

计划模式与目标驱动：

```powershell
drust --plan run "先给方案，别动文件"           # 只读计划；exit_plan_mode 之后才放行写与执行
drust --goal-rounds 5 run "把仓库里的 TODO 清空"  # 有 active 目标就自动续跑，最多 5 轮
drust --price-in 0.27 --price-out 1.10 run "..."  # 覆盖当前模型单价（美元/百万 token）
```

PTC 把「工具调用」换成「写一段程序」：模型只看到一个 `run_code`，程序里再按逐行 JSON 调
宿主注册的工具（审批与沙箱仍逐次生效，不内嵌 JS 运行时，需要本机 node）：

```powershell
drust --ptc run "统计每个 crate 的测试数量，打印一张表"
```

## 数据目录

```
~/.drust/                     # 或 $DRUST_HOME
  sessions/<session-id>.jsonl # header 行 + 事件行，单写者 + 锁
  traces/<run_id>.jsonl       # run_started / model_call / tool_call / run_finished
  usage/usage.jsonl           # 每个 run 一行 token 与成本
```

与 Python 版的 `~/.dpro` 完全独立：schema 各自演化，不互相读取。

## 桌面端（Tauri v2）

```powershell
cd apps\desktop
cargo build --offline          # 独立 workspace，不参与根 workspace 的测试
.\target\debug\drust-desktop.exe
```

- 本机 cargo 的 HTTP/2 下载器会卡死：首次构建先跑 `apps\desktop\prefetch-crates.ps1`
  预取 `.crate` 到 `%USERPROFILE%\.cargo\registry\cache`，再加 `--offline`。
- 前端在 `apps/desktop/ui/`（Vite 8 + React 19 + TypeScript，`npm run build` → `ui/dist`），
  Tauri 的 `frontendDist` 指 `ui/dist` 并在**编译期嵌入**：改完 `ui/src/**` 必须
  `npm run build` 再 `cargo build`，否则窗口还是旧页面。`ui/node_modules` 与 `ui/dist` 都不入库。
- `ui/src/bridge/*` 有两套实现：浏览器/`file://` 下打开 `ui/dist/index.html` 走 mock 数据，
  Tauri 窗口里走真实 IPC（`session_list` / `session_load` / `turn_submit` 的 `Channel` 推流 / `turn_abort`）。
- 端到端验证走 CDP（合成键鼠打不进 WebView2，`run-live.ps1` 只留作截图用）：

  ```powershell
  $env:DRUST_BASE_URL='http://127.0.0.1:8000/v1'; $env:DRUST_MODEL='<模型>'
  $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS='--remote-debugging-port=9222'
  Start-Process .\target\debug\drust-desktop.exe
  node e2e.mjs "列一下当前目录" apps/desktop/e2e
# 十三个场景一起跑（假 provider 就够，不需要真模型）：
  node e2e.mjs --scenario normal,approval,abort,rename,search,settings,usage,tasks,team,question,workspace,delete,parallel
  ```

  `e2e.mjs` 用 `Runtime.evaluate` 填输入框、点发送、轮询状态，再用 `Page.captureScreenshot`
把十三个场景（normal/approval/abort/rename/search/settings/usage/tasks/team/question/workspace/delete/parallel）的截图写进
  `apps/desktop/shots/`，最后打印一段 JSON（每步的 title/model/status/tokens 与 JS 侧 error）。
- mock 分支也有端到端：`npm run preview` 后在 `apps/desktop` 跑 `node mock-e2e.mjs`，它用 Edge
  headless + CDP 打开 `?mock=chat`，真发一轮、开设置、读插件页与计划任务，断言没有 JS 错误。
- 字体是一套阶梯：latin 用打包进 exe 的 **Inter Variable**（`npm run fonts` 只拷 latin
  子集），等宽用 **JetBrains Mono Variable**；中文走系统的 **Noto Sans SC**（排在 YaHei
  之前，避免 YaHei 的拉丁字形与数字混进来）。字号全走 `--dr-fs-*` 变量，数字 `tabular-nums`。
- 转写区**按轮分组**：每轮一个可折叠标题（「已处理 N 步 · M 次工具 · 时长 · 输入/输出」），
  轮内每一步一行并带步号；assistant 的思考默认收起、工具调用 ≥2 个时显示「工具调用 ×N」，
  失败步标红；点标题整轮折叠。检查器出现时转写列自动让出 316px 沟槽，气泡不会被压住。
- 输入框上方只有一块紧凑面板（`#taskPanel`），只放**待办**和**目标**：待办三态 + `完成/总数`，
  目标是日志里的 `goal` 投影（目标正文 + `进行中 · 第 N 轮`）；两样都没有就整块隐藏。
  交付物和子代理都不放在这里，输入区保持是一个输入框而不是仪表盘。
- 右侧有一个**浮动检查器**（`#inspector`，300px，`position:absolute`，不压窄对话区，
  高度留出输入区的空间）：顶栏按钮或 Ctrl+J 折叠/展开，`localStorage["dr.inspector"]` 记住状态；
  **没有内容时整块不出现**。四节都是可折叠小节（标题行带 chevron、右侧值、计数徽章）——
  环境（标题右侧就是 cwd，点一下复制；正文模型/接口/数据目录/执行模式/界面）、
  会话（状态/会话 id/消息/工具调用/上下文/待办）、
  子智能体（每个 `task.state` 一行：标题、短 id、状态、handoff 结果；**点一行打开那个子会话**，
  子会话不出现在侧栏）、**工作区改动**（本轮 `workspace.changed` 的文件数、逐文件状态与增删行）、
  后台任务（运行中的工具 + 最近四条完成记录）。前四节来自内存投影，
  子智能体读最近一次 `session_load` 的 `tasks` 投影。
- 顶栏标题与侧栏标题是**投影**：日志里没有 `session.title` 时，取首条 user 消息的第一行
  （去掉引号/括号、折叠空白、30 字截断加省略号），读的时候算，不落盘。
- 窗口是**无边框 + 透明**的：12px 圆角由页面自己画，顶栏可拖动、双击切换最大化，
  右上角是最小化/最大化/关闭三个自绘按钮（走 `window_control` 等窄命令），
  左上太阳/月亮切浅色/深色。视觉语言与图标（单线环 + 斜线）参考 SglyBot。
- 窗口里能做的事：发送 / **停止本轮**（独立停止按钮或 Esc）、行内**改名**（追加 `session.title` 事件）、
  **删除**会话（锁被占用时拒绝）、侧栏**搜索**（高亮片段）、设置里改 API 地址/模型/系统提示词/API Key
  （来自环境变量的字段带徽标且保存时不发送）、**文件与命令权限**（只读 / 工作区可写 / 完全访问，默认工作区可写）、
  **异步委派**开关（`spawn_agent` 那组工具）、**自动起标题**、**上下文压缩**三个阈值、设置底部看**累计用量**。
  另有一页**预设插件**：按 schema 渲染每个插件的可编辑字段（工具行才真有字段），保存写
  `<data>/plugins.toml` 用户层补丁，下一轮对话生效；运行时插件只显示「没有可编辑配置」。
  一轮进行中可以把 `run.finished` 落成 `cancelled`：取消是每 100ms 轮询的，模型不出字也能停。
- 设置里还有**计划任务**（`schedules.json` + 30 秒 ticker）：到点用 `origin=schedule` 开一个新会话跑，
  机停期间错过多次只补一次，随窗口退出而停止。
- `settings_get` 回报的是**本轮实际生效**的值（文件 + 环境变量），标了「环境变量」的字段
  来自进程环境 —— 早期版本只报文件值，窗口于是显示 `deepseek-chat` 而实际用的是 `DRUST_MODEL`。

## 能力清单

- **会话**：JSONL 追加、单写者锁、`fold` 投影、续跑（`--resume`）、标题投影与模型起标题、关键词搜索。
- **循环**：预算（步数/时长/token/成本）、上下文计划、压缩、并行工具批次、取消。
- **工具**：十六个内置工具——`read_file` / `write_file` / `edit_file` / `list_dir` / `shell` /
  `shell_persistent` / `working_directory` / `skill` / `memory` / `jobs` / `todo_write` / `present` /
  `ask_user_question` / `web_fetch` / `exit_plan_mode` / `goal`（后两个由循环代答，不真执行）。`web_fetch` 只做 GET：30 秒、重定向 ≤5、512 KiB 截断、HTML 去噪。`shell_persistent` 让同一个解释器跨调用保留 `$x`/`cd`，挂 OS 沙箱时拒绝执行。
  外加 MCP 服务器与委派工具（`subagent` 单个、`team` 并行多任务）。`ask_user_question` 由循环代答：
  桌面端弹框问人，没有 UI 的一方一律失败关闭；`edit_file` 只替换命中字节，CRLF 原样保留。
  开 `--ptc` 时工具表换成单个 `run_code`（由 `drust-ptc` 的 node 子进程执行，程序内的调用再回灌宿主）。
  工具想改状态时返回 `ToolEffect`，由 loop 写成 `todo.written` / `deliverable.presented` / `task.state`
  事件（工具从不自己写日志）。`jobs` 是进程级后台命令表（start/list/output/kill），`skill` 读
  `<cwd>/.drust/skills/*/SKILL.md`，`memory` 读写 `<cwd>/.drust/MEMORY.md`。
- **界面投影**：`drust-projection` 的注册表把 fold 结果算成
  `transcript/todos/approvals/deliverables/session/goal/planMode/tasks/questions/workspace` 十份文档，
  桌面端直接渲染（输入框上方消费 `todos`/`goal`，检查器消费 `tasks`/`workspace`）。
- **沙箱**：`--sandbox workspace-write` 用 Windows 受限 token + 合成 workspace SID 真的挡住越界写入，
  `read-only` 连读也按策略拒绝。
- **评测**：`drust-eval` 录制模型回复并离线回放（`drust eval`），无需网络即可断言一次对话的行为。
- **审批**：工具声明 `requires_approval`，由 loop 的 `ApprovalPolicy` 决定放行、拒绝还是询问。
- **遥测**：trace（只有 hash/计数/时延）与 usage 账本，`drust usage` 出汇总。
- **插件**：`drust-kernel` 的类型化 DI + bundle 层叠（配置即补丁）。

MCP 服务器写在 `<data-dir>/mcp.toml`：

```toml
[[servers]]
name = "filesystem"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "D:/work"]
```

工具名会变成 `mcp__filesystem__<tool>`；`startup = "warn"`（默认）让坏 server 只记状态，
`startup = "fail"` 让装配直接失败。进程外管理用 `drust mcp status` 与 `drust mcp restart <name>`
（读同一份 `mcp.toml`，不创建会话），装配期的 server 表在下一轮生效。

## 待办

没做完、只做了占位、以及需要先拍板的事都记在 [TODOS.md](TODOS.md)。

## 工作区结构

| crate | 职责 |
|---|---|
| `drust-core` | 消息、ID、时间。无 IO、无 tokio |
| `drust-session` | JSONL 读写、事件 schema、`fold` 投影 |
| `drust-telemetry` | trace 与 usage 落盘（只存 hash/计数）+ 价目表与用量汇总 |
| `drust-llm` / `drust-llm-{openai,deepseek,anthropic}` | provider seam 与三种 wire 实现（SSE 增量解析） |
| `drust-llm-catalog` | 内置 provider 候选的唯一注册点（新 provider 在此登记候选） |
| `drust-tools` / `drust-tools-builtin` | 工具 seam 与十六个内置工具（fs / shell / 持久 shell / 工作目录 / skill / memory / jobs / todo / present / 提问 / 计划与目标 / web） |
| `drust-sandbox` / `drust-sandbox-windows` | 沙箱 seam 与实现：Windows 受限 token；其它平台 `PathGuardSandbox`（`run()` 一律拒绝） |
| `drust-agent` | turn 循环、预算、上下文计划、续跑、压缩、审批、起标题 |
| `drust-kernel` | 类型化 DI 与插件装配（bundle / patch） |
| `drust-runtime` | 运行时装配：provider / tools / approval / sandbox / team / prompt / session / telemetry / workspace / goal / ptc / schedule / agent 等能力插件 + `assemble`，headless 与桌面共用 |
| `drust-plugin-schema` | runtime 插件行配置 schema 的集中目录（runtime 插件与插件清单共用） |
| `drust-presets` | bundle 预设：内置 TOML + 两层用户补丁 → 声明式行清单 + 工具行工厂（不自建 kernel） |
| `drust-mcp` | MCP 子进程客户端、host（连接/状态/重启）与工具适配 |
| `drust-team` | 子代理与团队宿主（独立会话、深度上限、并发上限、继承沙箱/审批、取消传导、进度广播） |
| `drust-workspace` | 工作区快照：git `status`/`diff` 的薄封装，给每轮 diff 用 |
| `drust-schedule` | 计划任务规则、任务表持久化与触发编排（桌面保留 30s ticker 与窗口适配） |
| `drust-ptc` | PTC 执行器、`run_code` 工具与 CodeRunner 后端（node；默认关闭） |
| `drust-projection` | 界面投影注册表（日志 → 前端要的形状） |
| `drust-prompt` | 系统提示装配（人格/环境/AGENTS.md/追加段） |
| `drust-eval` | 录制与离线回放（`drust eval`） |
| `drust-headless` | 把上面这些组装成"跑一轮"的函数，桌面端复用 |
| `drust-cli` | `drust` 可执行文件 |
| `apps/desktop` | Tauri v2 桌面端 |

两条硬边界可以直接验：`drust-core` 不依赖 tokio/reqwest/clap；`drust-session` 不依赖
provider/tools/agent。

## 测试

```powershell
cargo test --workspace --offline
```

不依赖网络的集成测试用 `tokio::net::TcpListener` 起一个假 provider，因此
`crates/drust-headless/tests/run.rs` 能完整验证 HTTP 流式解析 → 循环 → 日志 → trace/usage 这条链路。

## 打包与 CI

```powershell
pwsh ./scripts/package.ps1 -Version 0.1.0 -Offline   # 出 dist/DeepRusting 与 zip
```

脚本会先构建前端（`apps/desktop/ui`），再 touch `apps/desktop/src/lib.rs` 触发 release 重编（前端
产物是编译期嵌入的），最后把 exe、`DeepRusting.cmd`、`使用说明.txt`、`data/settings.json` 组进
`dist/DeepRusting/`，并打一个 `dist/DeepRusting-<版本>-win-x64.zip`（Windows 资源管理器直接能解，
文件名用 UTF-8 标志）。已存在的 `data/settings.json` 不会被覆盖。

`.github/workflows/ci.yml` 跑两件事：`test`（fmt → clippy `-D warnings` → `cargo test --workspace`）
与 `desktop`（Node 22 构建前端 → `package.ps1` → 上传 `DeepRusting-win-x64` 构建产物）。

架构细节见 [ARCHITECTURE.md](ARCHITECTURE.md)。

<!-- diff probe -->

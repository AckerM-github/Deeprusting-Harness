# DeepRusting 待办（backlog）

> 这里只记**还没做**和**做了一半**的事，以及为什么还没做。做完就删掉这一条，
> 历史留在会话日志和 `ARCHITECTURE.md` 里。编号只是引用锚点，不表示顺序。
>
> 状态：`待做` / `占位`（有 UI 或接口但没有真实实现）/ `待定`（需要先拍板）
>
> 架构差异：历史版见 [`docs/ALIGNMENT.md`](docs/ALIGNMENT.md)；
> **与 DSH 最新版（app.asar 2026-12-12）的逐项差距与取舍见
> [`docs/ALIGNMENT-LATEST.md`](docs/ALIGNMENT-LATEST.md)** —— 那里的 P0/P1 就是下面的 A 条目。

## 上一轮已清空（留作索引，不再是待办）

D1 停止本轮、D2 设置可编辑、D3 删除/重命名会话、D4 压缩参数进桌面、
S1 `session.title` 写入、S2 审批策略、S3 presets/bundle 运行时、S4 usage 汇总、
L1 子代理、L2 MCP、L3 会话搜索——全部落地，实现说明见 `ARCHITECTURE.md` 与
`README.md`。下面只列这轮**新暴露**的问题。

（原先记在这里的 N7「审批 UI 还没有」也已补上：`apps/desktop/src/approval.rs` 的
`TauriApprover` 把 `approval.requested` 推到窗口、`approval_decide` 收回决定，
设置里的「shell 需要确认」打开后即走 Ask；Esc / 300 秒 / 前端丢失一律按拒绝处理。）
N12 桌面设置里的沙箱与异步开关也已补上：`settings.json` 的 `sandbox`（只读 / 工作区可写 /
完全访问，默认工作区可写）与 `asyncAgents`，保存即重建配置；坏值回退并只提示一次。

本轮团队相关也已收口：`subagent` 继承父的 sandbox 与审批策略、父轮取消 100ms 内
停掉子轮、新增 `team {tasks[], max_concurrency?}` 并行派工（Semaphore，默认 4、上限 8，
每个子任务写 `task.state` → `task.handoff` → `task.handoff.result`），子会话是真实日志但
`list_sessions` 不再把它们列进侧栏；桌面端检查器与任务面板都有「子代理」一节，点一行
用 `session_load` 打开那个子会话（`e2e-team.png` / `e2e-team-child.png`）。

本轮（按 m05412 的四步）又清空四条：**成本计价 + 子代理账本**（N1 / N9 关闭：内置价目表、
`priced` 与 `parent_session_id` 写进 `usage.jsonl`、`unpriced_runs` 进汇总，子会话各自装 hooks）、
**非 Windows 沙箱 fail-closed**（`drust-sandbox` 的 `PathGuardSandbox`，`run()` 一律拒绝）、
**计划模式与目标轮**（`plan.mode` 事件 + 只读门 + `exit_plan_mode`；`goal` 工具由循环代答，
`--goal-rounds` 自动续跑）、**安装包与 CI**（`scripts/package.ps1` 出 zip，
`.github/workflows/ci.yml` 跑 fmt/clippy/test 并上传 zip）。说明见 `ARCHITECTURE.md` §2.21–§2.24。

## 对齐 DSH 最新版（A1–A8 已清空）

详见 [`docs/ALIGNMENT-LATEST.md`](docs/ALIGNMENT-LATEST.md)。A1–A8 全部落地，说明见
`ARCHITECTURE.md` 的 §2.16（提问）、§2.17（剪枝）、§2.18（运行时装配）、§2.19（权限默认）、
§2.20（异步委派）：

- A1 `edit_file`（唯一匹配，0/多次明确报错，保留 CRLF）
- A2 `ask_user_question`（`question.requested` / `question.answered` 事件 + `questions` 投影 +
  桌面弹框；无 UI 时 fail-closed 为 unavailable；子代理不能问人）
- A3 系统提示去易变内容（cwd/时间走每轮 context，注入最新 user 消息，不落盘）
- A4 工具结果剪枝（8192 / head 4096 / tail 1024，只在压缩触发后跑）
- A5 运行时插件化（`drust-runtime` 四插件 + `assemble`，headless 只留入口职责）
- A6 `shell_persistent`（长驻解释器 + 哨兵行；挂 OS 沙箱时明确拒绝）
- A7 异步委派（`spawn_agent`/`wait_agent`/`list_agents`/`send_message`/`interrupt_agent`，`--async-agents`）
- A8 桌面默认 `workspace-write`（CLI 默认仍是显式 danger-full-access）

### 明确不抄（详见 docs/ALIGNMENT-LATEST.md 第 3 节）
cordis 隐式 fiber 树 · 整行覆盖 patch · 65 事件/surfaceOp · Typert/API gateway · profile/.env/HMR ·
SQLite/投影缓存/FTS · workflow · PTC `run_code` · Office 工具 · exec-host · 跨会话 query/control 工具 ·
客户端插件市场 · 多前端（SDK/TUI/Web）。

## 对齐 DSH 下一批（A1–A8 之后，2026-12-13 复盘）

> 验收口径见 [`docs/ALIGNMENT-LATEST.md`](docs/ALIGNMENT-LATEST.md) §6；B1–B10 与 N2–N10 去重，交叉引用已标注。
>
> **详细工作单（可直接交给执行 agent）：[`docs/ALIGNMENT-WORKORDER.md`](docs/ALIGNMENT-WORKORDER.md)** ——
> 每个任务的目标、现状证据（file:line）、设计、验收、测试清单、风险与提交拆分都在那里；本节只保留索引与一句话需求。

### B1 多模型 provider · 已完成
`ProviderRegistry` + `ProviderSpec` 在 `drust-llm`；`drust-llm-deepseek` 复用 OpenAI wire，
`drust-llm-anthropic` 走原生 Messages API（含 `input_json_delta` 分片重组与 thinking）。
CLI `--provider deepseek|anthropic|openai`、`DRUST_PROVIDER`；未知 kind 报错并列出已知。
`model.selected` 只落 kind+model，API key 不进日志。见 ARCHITECTURE §2.25。

### B2 插件化收尾 · 已完成
`presets/standard.toml` 现在就是唯一接线处：四条工具行 + 八条 `kind = "runtime"` 行
（provider / tools / policy / prompt / session / projection / telemetry / mcp）。
`drust-runtime` 的 `Runtime::build` 读 `drust_presets::layers()`，按 `FactoryRegistry`
（8 个工厂）装配，并把 session/telemetry/projection/mcp 四个服务交回调用方；
`drust-headless` 只剩 turn driver，依赖降到 core + agent + runtime。
验收实测：删 `runtime-telemetry` 行仍能跑完一轮（`hooks()` 为 None、不建 traces/usage）；
删 `runtime-session` 行报 `MissingService { service: "SessionService" }`。
见 ARCHITECTURE §2.27。

### B3 插件契约补全 · 已完成
`Plugin` 增加 `optional_requires()` / `provides()`（additive，旧插件不改）；optional 缺失即
skip 并级联，硬 `requires` 缺失仍是错误。`Builder::validate_config(true)` 用自研 JSON-Schema
子集（type/required/properties/additionalProperties/enum/minimum/maximum，错误带 plugin id 与
JSON Pointer，约 120 行、零依赖）；`Ctx::provide_raw/get_raw` 提供字符串键的松散通道；
`fail_fast(false)` + `build_report()` 返回 applied/skipped/failed。kernel 测试 40 → 56。
见 ARCHITECTURE §2.28。

### B4 事件总线 + hook veto · 已完成
`drust_agent::events` 的 `EventBus` + `ToolCallHandler`（`Verdict::{Allow,Deny{reason}}`）；
veto 在审批之后、执行之前，Deny 仍写配对的失败 `tool.result`（`error_code=hook_denied`）
并追加 step 级 `hook.denied` 事件（fold 不投影）。`AgentLoop::with_event_bus`。
12 个新测试。

### B5 MCP 管理面 · 待做（P1）
静态 `mcp.toml` → 动态增删 + `resources` + 账户级配置；每个 server 走「进程句柄」：
spawn → READY 握手 → 运行 → 带诊断退出（状态码 + stderr 尾部 + 超时）。
约 2–3 天。

### B6 子代理进行中进度 · 待做（P1，关联 N10）
目前只有 `AgentHandle` 快照（running 时父轮看不到子轮在调哪个工具）。需把子 loop 的
`tool_call_started` / `text_delta` 转发到父轮 `TurnEvent`；改 schema 前先拍板。约 2–3 天。

### B7 会话 fork / revert · 已完成（内核 + CLI）
`drust_session::fork` 在完整 turn 边界复制 header + 事件前缀到新会话（`parent_id`/`fork_at`/
`Origin::Fork`），源日志只追加一条 `session.forked`；CLI `drust fork <SESSION> [--at SEQ]`。
revert 用「fork + 继续」表达，源日志永不修改。见 ARCHITECTURE §2.26。桌面入口未做。

### B8 web_fetch · 已完成
`web_fetch` 工具（仅 GET、30s、redirect≤5、512 KiB 截断、HTML 去噪、8 个实体解码）；
标准预设以 `tool-web`（`critical=false`）挂入，可一行关闭。11 个单测。

### B9 workspace 变更卡 / diff · 已完成
新 crate `drust-workspace`（git CLI 快照 + `changed_since`）；`drust_runtime::WorkspaceWatch`
在每轮（与每个 goal 轮）前后各拍一次，有差异写一条 `workspace.changed` 事件（free、fold 替换
上一轮），无差异不写。投影 `workspace` 给 `{files, additions, deletions}`，桌面检查器渲染
「工作区改动」。CLI `--no-workspace-diff` 可关。见 ARCHITECTURE §2.29。

### B10 schedule 宿主 · 已完成（桌面 ticker，无守护进程）
`<data>/schedules.json` + 30s ticker：`take_due` 先落盘 `last_fired` 再跑（崩溃最多重复一次），
停机错过多次只补一次（`missed` 计数）。到点的轮走 `drust_headless::run_scheduled_turn`，
会话 `origin=schedule`、首事件 `schedule.fired`。设置页有面板；随窗口退出而停。
见 ARCHITECTURE §2.30。

## 运行时

### N2 中止发生在工具步时的观感 · 待做
用户在工具执行中按停止，日志会留一条未配对的 `tool.call`，fold 派生
`is_error = true` 的修复消息（"tool result was never recorded…"），桌面端因此
显示一张**红色失败**工具卡。语义正确，但用户的心智是「我停了」而不是「工具坏了」。
可在渲染层把 `source.kind == "repair"` 且原因为中止的卡片画成中性「已停止」，
不要改日志（日志不能撒谎）。

### N3 起标题的默认值 · 待定
`auto_title` 默认关（`HeadlessConfig`），桌面端在 `build_config` 里打开，
所以桌面端每个新会话首次 run 会多一次模型调用。是否要在设置里给一个开关？
另外标题只在**首次 run 且日志无 `session.title`** 时才起，手工改名后不会再被覆盖，
这一点已经符合预期。

### N4 mock 分支没有 e2e · 待做
`file://?mock=chat` 的 mock bridge 实现了全部新命令（设置保存、删除、重命名、
用量、搜索），但只有 `node --check` 验证过语法，没在浏览器里真跑过。
Tauri 真 IPC 那条路径已由 `apps/desktop/e2e.mjs` 全量覆盖。

## 桌面（Tauri）

### N5 压缩参数不可编辑 · 待做
`build_config` 现在固定 `CompactionPolicy::default()`（阈值 6000、保留 6 条、至少 4 条）。
CLI 有三个 flag，桌面端没有 UI。要在设置里加三个数字，还是保持固定默认，
取决于用户是否真的要调——先记着。

### N6 删除/重命名只在桌面端 · 待做
`session_delete` / `session_rename` 是 `apps/desktop/src/commands.rs` 里的 Tauri 命令，
headless 层没有对应函数，所以 CLI 没有 `drust delete` / `drust rename`。
如果 CLI 也要，应该把逻辑下沉到 `crates/drust-headless`（带锁检查与事件追加），
桌面端只剩转发。

### N8 schedule 工具族没有宿主可跑 · 待定
deeppyro 的 `schedule` 插件依赖常驻调度器：进程里要有一个 ticker 按时把 prompt
送进会话。我们的 headless 是"跑完一轮就退出"，桌面端虽然常驻但没有调度服务，
所以这轮只做了 `jobs`（后台命令），没做 `schedule`（定时任务）。
要做就先得有一个宿主级服务：桌面端用 `tauri::async_runtime` 起 ticker、
规则持久化到 `<data_dir>/schedules.json`、到点用现有 `turn_submit` 的路径起一轮。
CLI 模式下只能是"下次启动时补跑最近一次错过"，与 DSH 的 missed-occurrence 语义一致。
不先拍板宿主，写出来的只会是一个不会响的闹钟。
### N10 子代理只有快照，没有逐 token 进度 · 待做
同步 `team` 仍要等 tool.result；异步那组（`spawn_agent`/`wait_agent`/`list_agents`）能给
到 `AgentHandle` 快照（status/steps/tokens/最终文本），但**运行中没有逐任务事件流**：
子代理跑到一半时父轮只知道它 `running`，看不到它在调哪个工具、生成了多少字。
要做实时进度就得从子 loop hooks 把 `text_delta`/`tool_call_started` 转发到父轮 TurnEvent，
并给检查器行加实时状态；这会改 `TurnEvent` schema，先拍板再做。
（终态已经在观测时补写 `task.state`，见 ARCHITECTURE §2.20；这一条只剩「进行中」。）

## 已定的技术债（不是待办，是纪律）

- `agent-core` 不许依赖 tauri / axum / clap；`ui/` 不许出现 Tailwind 类名。
- 日志是唯一事实：任何 UI 状态都必须是日志的纯函数投影，不许"另存一份"。
- 流式事件不是事实：进程崩了只留那条 `assistant.message`，重放不会再产生 delta。
- 合成键鼠打不进 WebView2，端到端只走 CDP（`apps/desktop/e2e.mjs`）。
- 取消是轮询出来的：provider 不出事件时也要能停（`CANCEL_POLL` = 100ms），
  但**已到达的文本要落盘**，空回复不写消息。

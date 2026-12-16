# DeepRusting Harness 架构

DeepRusting 是 deeppyro 的 Rust 重写：同一套"会话是事实日志"的语义，同一个插件化内核，
但用 Rust 的类型系统把契约钉死。范本有两个——`D:\Code\deeppyro`（行为与 schema）和
DSH（seam/impl 分离、bundle 即配置补丁、UI 状态是日志投影）。

## 1. 分层

```
入口        drust-cli                 apps/desktop（Tauri，独立 workspace）
               └────────────┬──────────────────┘
                  drust-headless（turn driver：建 runtime、跑一轮、流式）
                            │
             ┌──────────────┼──────────────┐
    drust-runtime      drust-presets   drust-projection
  （8 个装配插件）     （TOML 层叠）      （10 个投影）
             │
       drust-agent（turn 循环 / 审批 / 压缩 / 委派 / 事件总线）
             │  ── drust-prompt · drust-telemetry · drust-team · drust-mcp · drust-workspace
     ┌───────┴────────┐
drust-tools      drust-llm
(+builtin,       (+openai / deepseek / anthropic)
 sandbox 两件)
     └───────┬────────┘
       drust-session（JSONL 事实日志 / 事件 / fold / fork）
             │
       drust-core（消息 / ID / 时间 / 校验，无 IO）
```

两条硬边界，靠 `cargo tree` 就能验：

1. `drust-core` 不依赖 tokio / reqwest / clap / 任何 IO crate。它是纯数据与校验。
2. `drust-session` 不依赖 provider、tools、agent。它只认事件，不认模型。
3. `drust-headless` 只依赖 core / agent / runtime（B2 之后 session、telemetry、llm、tools
   都经 `drust_runtime::drust_*` re-export 使用）。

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

- 策略 `CompactionPolicy { threshold_tokens, keep_recent, min_messages, target_tokens }`，默认 6000/6/4/None，
  `threshold_tokens == 0` 即关闭（CLI：`--compact-threshold` / `--compact-keep-recent` / `--compact-min-messages` / `--compact-target`）。
- 选取区间是纯函数 `select_range_by_budget`：起点固定为 0，终点取 `len - keep_recent`；
  若切点前紧邻"带 tool_call 的 assistant"且其后紧跟 tool 结果，终点前移——宁可少压，也不制造悬空配对。
  设了 `target_tokens` 时只在**安全刀**（不切开工具配对的位置）里挑，使"剩余估算 + 512 预留"最接近目标；
  平局取压得更多的一侧，目标不可达则退回按条数选的 `select_range`。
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

### 2.6 审批：策略在 loop 里，不在工具里

工具只**声明**自己是否要确认（`Tool::requires_approval`），要不要问由 loop 的
`ApprovalPolicy` 决定：

- `Allow`（默认）：不写任何事件，直接执行——所以既有会话的事件数不变。
- `Deny`：不执行，写一条失败的 `tool.result`（`error_code = "approval_rejected"`）。
- `Ask { approver, timeout }`：写 `approval.requested` → 询问 → 写 `approval.decided`，
  超时按 `unavailable` 记，调用不执行。

headless 的 `ApprovalMode` 也是三档（Allow / Deny / Ask）：`Ask` 必须由嵌入方给
`HeadlessConfig::approver`，**没给就按 `DenyAll` 处理**——缺 UI 时失败关闭，绝不静默执行命令。
桌面端把自己的 Tauri approver 塞进去，等待上限 300 秒（`APPROVAL_TIMEOUT`）。

三条不变量：**每个 tool.call 一定配一条 tool.result**（拒绝也要写，否则 fold 会派生 repair 消息）；
审批段在全部 `tool.call` 与 `run.checkpoint(running)` 之后、执行之前，**串行**发生；
`approval_id = "apv_" + sha256(call_id)[..8]`，重放能算出同一个 id。

### 2.7 起标题：模型写的也是一条事实

2.5 的 `derive_title` 是兜底投影；开启 `auto_title` 后，第一轮结束时会额外发一次
**旁路请求**让模型起标题，成功则写一条 `session.title { title, source: "model" }`。

- 只在"新 run + 未取消 + 日志里还没有 session.title + 有首条 user 消息"时尝试；
- 事件写在 `run.finished` 之后，是日志最后一条；
- 起标题失败（provider 报错、标题为空、写盘失败）全部静默跳过，
  `RunResult` 完全不变——**标题是装饰，不是运行结果**；
- 事件优先于投影：有 `session.title` 就用它，没有才 `derive_title`。
  默认关闭（`HeadlessConfig::auto_title = false`），桌面端开启，CLI 用 `--auto-title`。

### 2.8 用量汇总（usage）

账本是 append-only 的 `usage/usage.jsonl`，汇总**只读**它、不写任何东西：
`drust_telemetry::summarize(dir)` 返回 `UsageSummary { totals, by_session, by_day, by_model, skipped_lines }`。

- 日期用 UTC 天数整除再转公历（Hinnant 算法），不引 chrono；
- 坏行不致命：计入 `skipped_lines` 继续；
- 排序是确定的（会话按 last_ts 降序、天按日期升序、模型按 tokens 降序），同一份账本永远同一份输出；
- 入口：CLI `drust usage [--json]`、桌面 `usage_summary` 窄命令。

### 2.9 会话搜索

`drust_headless::search` 直接扫 `sessions/*.jsonl`，不建索引（会话是几百 KB 级的文本，建索引是过度设计）：

- 只匹配 `text` / `reasoning` 正文，不匹配工具参数与系统提示；
- ASCII 大小写折叠；snippet 前后各 40 **字符**（按 `char_indices` 切，CJK/emoji 不会被切碎）；
- 坏文件跳过而不是整体失败；`sessions_matched` 统计全部，`truncated` 只在真有命中被截掉时为 true；
- 命中的 `seq` 是真事件序号（从事件表里查 message.id 得到），可以据此跳到日志的对应行。

### 2.10 取消：轮询出来的，不是等出来的

`CANCEL_POLL`（`crates/drust-agent/src/runner.rs`）= 100ms。等待 provider 的事件流时，
循环不是 `rx.recv().await`，而是 `timeout(CANCEL_POLL, rx.recv())`：模型长时间不出字时，
没有任何事件可以触发检查，只能主动轮询取消标志。

取消的落盘规则（与日志契约一致）：

- **已到达的文本要落盘**：`stream()` 累积 delta，取消时返回
  `ModelReply { finish_reason: Aborted, text, reasoning, tool_calls: [] }`，
  loop 照常写一条 `assistant.message`（`finish_reason = "aborted"`）；
- **一个字都没出就不写消息**：reply 的 parts 为空，loop 只写 `step.ended` 就收尾；
- **半截的工具调用丢弃**：参数可能没传完，执行它等于让模型"说了一半就动手"；
- 终态恒为 `run.finished { status: "cancelled" }` + `turn.ended { reason: { kind: "aborted", by: "user" } }`。

### 2.11 系统提示：装配出来的，不是拼出来的

`drust-prompt` 把系统提示拆成按 `priority` 排序的段落：

- 人格（10）→ 工作环境（20，本地时间 + 工作目录）→ 项目指令（30，沿途 `AGENTS.md`）→ 调用方追加（90）。
- `AGENTS.md` 从工作目录向上最多找 8 层，每份最多读 8 KiB，超长截断并标 `[truncated]`；
  读不到就跳过，不报错；多份时标题带父目录名去重。
- 时间由 `TimeParts::from_unix_ms(now_ms, tz_offset_minutes)` 算，**不引入 chrono**；
  时区偏移由 headless 的 `tz.rs` 问 `GetTimeZoneInformation`（非 Windows 回落 UTC）。
- headless 只在调用方**没有**给 `config.system` 时才装配默认提示——显式给的提示永远优先，
  所以既有测试与会话不受影响。

**易变的东西不进系统提示。** 工作目录与本地时间每轮都在变，写进系统提示会让 prefix cache
每轮失效。`runtime_context()` 把它们渲染成两行（`Current working directory: …` /
`Local time: … (周六)`），由 `ContextPlan::plan` 追加到**最新一条 user 消息的第一个文本段前面**；
它只出现在请求里，**不落盘**，resume 时没有 user 消息就整段丢弃。系统提示因此逐字节稳定。

### 2.12 投影：界面读到的是注册表算出来的

`drust-projection` 把"日志 → 某个界面要的形状"做成可注册的纯函数：

```rust
pub trait Projection { fn key(&self) -> &'static str; fn version(&self) -> u32 { 1 } fn project(&self, view: &SessionView) -> Value; }
```

- 注册表按 key 排序（BTreeMap），同 key 后注册覆盖先注册——宿主想改界面的字段，不用改内核。
- 内置九个：`transcript`（camelCase 的 parts）、`todos`、`approvals`、`deliverables`、`session`、
  `goal`、`planMode`、`tasks`、`questions`。`planMode` 的 key 是驼峰，因为它是前端的变量名。
- `session_load` 一次返回 `projections` 对象（全部 key），桌面端直接渲染，不再自己解析事件。
- 投影**不落盘**：它跟 `derive_title` 一样是 fold 之后的一次计算，日志里没有它的副本。

### 2.13 执行器：并发策略是换实现，不是改循环

`drust-agent` 的循环只管"什么时候该调工具"，"怎么调"在 `ToolExecutor`：

```rust
async fn execute(&self, calls: &[(CallId, ToolCall)], ctx: &ToolContext, cancel: &AtomicBool) -> Vec<Option<ToolRun>>;
```

- 默认 `NativeExecutor`：按 `parallel_safe` 切连续批次，批内并发，批间串行；`tool_call_finished`
  在 executor 内按批发出，所以跨批的交错顺序**不再按调用顺序**（语义不变，时间线更真实）。
- 审批被拒的调用不经过 executor，由循环补一条失败结果，保证"每个 tool.call 必有 tool.result"。
- 换成 PTC（只给模型一个 `run_code`）或远端执行，只要实现这个 trait，循环一行不动。

### 2.14 离线评测：把"一次真实对话"变成可重放的断言

`drust-eval` 记下模型回复（`Recording`），回放时用 `ReplayProvider` 顶替 provider：

- `request_digest` 忽略消息 id / 创建时间 / 工具调用 id，只对"真正影响模型的内容"做 sha256，
  所以同一段对话重录一次 hash 不变。
- `Case { name, prompt, expect }`，`Expectation` 只有五件事：必含、禁含、步数上限、工具调用上限、终态。
- `drust eval --cases cases.json --recordings run.jsonl [--json]`：全部通过退出码 0，否则 1；
  每个 case 在临时目录里真跑一遍 loop、写真实会话日志，跑完删掉。
- 没有网络也能跑，所以它可以进 CI；`manifest_hash` 用来确认"回放的是同一份 fixture"。

### 2.15 沙箱：策略在 seam，强制在平台

`drust-sandbox` 只定义"允许什么"和"怎么起一个受控的子进程"，不含任何 OS 调用：

- `SandboxMode`：`read-only` / `workspace-write{root}` / `danger-full-access`（kebab-case，可直接写进事件）。
- `Sandbox::{check_path, run}`：`run` 同步阻塞，调用方决定放不放 worker 线程；
  失败一律返回 `SandboxError`，**绝不静默降级成不受限启动**。
- `drust-sandbox-windows`：受限 token（DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED）
  + 合成 workspace SID 的 ACL 授权 + `KILL_ON_JOB_CLOSE` 的 job object。
  超时返回 `CommandOutput{timed_out:true, status:None}` 并保留已捕获输出。

接入方式（三处，职责不重叠）：

1. `AgentLoop::with_sandbox` 把 sandbox 放进每次工具调用的 `ToolContext`；
   `ToolContext::sandbox()` 是工具唯一能看到的口子。
2. `fs` 三个工具先 `check_path`（读用 Read、写用 Write）——**写新文件时查最近的存在祖先**，
   否则不存在的路径一律被拒（`drust-sandbox` 的语义），这也是"不能在 workspace 外新建文件"的来源。
3. `shell` 在有 sandbox 时改走 `Sandbox::run`（在 `spawn_blocking` 里，因为它是阻塞的），
   按候选壳表逐个尝试；非零退出仍是 `is_error`，不是 loop 失败。

默认是 `danger-full-access`，即与引入沙箱之前完全一致；CLI 用 `--sandbox read-only|workspace-write|danger-full-access`
打开，`workspace-write` 的根取进程当前目录。实测（Windows 11，release 级代码路径）：
`--sandbox workspace-write` 下 shell 往 `%USERPROFILE%` 写文件得到
`Access to the path 'C:\Users\...' is denied.` + `exit code: 1`，往 cwd 写得到 `exit code: 0`。

### 2.16 提问：工具不执行，循环代它问

`ask_user_question` 的 `asks_user()` 是 `true`，所以它**永远不会被 executor 执行**。循环在审批门
之前先认领它：写 `question.requested` → 等 `QuestionAsker` → 写 `question.answered` → 再写配对的
`tool.result`。四条事件顺序固定，所以问过什么、谁答的、答了什么都可重放。

```rust
pub trait QuestionAsker: Send + Sync { async fn ask(&self, request: &QuestionRequest) -> QuestionAnswer; }
pub enum QuestionAnswer { Answered(String), Dismissed, TimedOut, Unavailable }
```

`question_id` 用 `qst_` + `sha256(call_id)[..8]` 确定性派生，同一调用重放得到同一 id。
没有 asker 时一律 `Unavailable`，工具结果是失败（`question_unavailable`）——**绝不假装有人回答**。
桌面端把 `question-asked` 事件发给窗口，窗口用 `question_answer` 命令回话；CLI 没有 UI，
所以 CLI 里提问总是失败关闭。子代理同样没有 asker：要问人必须由父轮代问。

### 2.17 工具结果剪枝：只改请求，不改日志

上下文计划的第二步是「先剪枝、再压缩」：一旦估算超阈值，先把已经读过去的工具结果截短为
头 4096 字符 + 尾 1024 字符（中间留 `…[pruned N chars of tool output; the full text is in the session log]…`），
**不调用模型**；只有剪完仍然超阈值才走摘要式压缩。

`PrunePolicy` 可配（默认 8192/4096/1024），阈值 0 关闭。剪枝发生在 `plan.messages` 这份**请求副本**上，
日志里的原文一个字都不少——所以它不改变事实，只改变这一轮送给模型的内容。

### 2.18 运行时装配：能力全是插件

headless 不再自己决定工具集、MCP、委派、沙箱、提示词，也不再自己构造循环。`drust-runtime` 把装配
拆成插件，挂在一个 `drust-kernel` 内核上：

| 插件 | id | 依赖（ServiceKey） | 提供（ServiceKey） |
|---|---|---|---|
| ProviderPlugin | `runtime-provider` | — | `LlmService`、`ModelInfoService`（provider 标签 + 模型名，不含密钥/端点） |
| ToolsPlugin | `runtime-tools` | `ToolHost` | `ToolsService`（只收口共享工具表；工具行、MCP、委派分别注册） |
| ApprovalPlugin | `runtime-approval` | — | `ApprovalService`（审批策略） |
| SandboxPlugin | `runtime-sandbox` | — | `SandboxService`（后端可选：auto / path-guard / windows，fail-closed） |
| PolicyPlugin | `runtime-policy` | — | `AskerService`/`CompactionService`/`PruneService`/`AutoTitleService`（一插件四服务；行配置开关单独停用；旧 `runtime-asker`/`runtime-compaction`/`runtime-prune`/`runtime-auto-title` 行自动迁移） |
| TeamPlugin | `runtime-team` | `LlmService`/`ModelInfoService`/`SessionHandle`/`ToolsService`/`ApprovalService`/`SandboxService`（可选 `McpService`/`InterceptorService`/`SubagentHooksService`） | `TeamService` + subagent/team 委派工具 |
| PromptPlugin | `runtime-prompt` | — | `PromptService`（系统提示 + 每轮上下文） |
| SessionPlugin | `runtime-session` | `ModelInfoService` | `SessionService`（store 读取/折叠）+ `SessionHandle`（session_id + 一次性 writer 槽）；`apply` 中打开会话；行配置 `backend = fs|memory`，`RuntimeConfig.session_store` 注入优先 |
| TelemetryPlugin | `runtime-telemetry` | `ModelInfoService`/`SessionHandle` | `TelemetryService`（遥测 + observer fanout）+ `SubagentHooksService`（子会话 hooks 工厂；宿主注入优先） |
| AgentPlugin | `runtime-agent` | `LlmService`/`ModelInfoService`/`ToolsService`/`PromptService`/`ApprovalService`/`SandboxService`/`PruneService`（可选 `TelemetryService`/`AskerService`/`CompactionService`/`AutoTitleService`/`TeamService`/`PtcService`/`McpService`/`InterceptorService`） | `AgentService`（`Arc<dyn Agent>`） |
| ProjectionPlugin | `runtime-projection` | — | `ProjectionService` |
| McpPlugin | `runtime-mcp` | `ToolHost`（可缺省行） | `McpService` + MCP 工具注册进共享 `ToolHost` |
| WorkspacePlugin | `runtime-workspace` | — | `WorkspaceService`（`workspace_diff` 开关；每轮取 watcher） |
| GoalPlugin | `runtime-goal` | 可选 `SessionService` | `GoalService`（active goal 自动续跑，可缺省） |
| PtcPlugin | `runtime-ptc` | `ToolsService`（可选 `TeamService`/`McpService`） | `PtcService`（`run_code` 执行器与模型可见表；默认关闭） |
| SchedulePlugin | `runtime-schedule` | — | `ScheduleService`（规则/持久化/触发编排；桌面宿主保留 ticker） |
| InterceptorPlugin | `runtime-interceptors` | — | `InterceptorService`（循环内拦截链注册表；可缺省） |

`Runtime::build(&RuntimeConfig)` / `assemble(&RuntimeConfig)` 只做「结构性预检（provider/session 行存在）
→ 按行序调用工厂 → `Kernel` 按服务契约与排序提示 apply → 从服务表组装 `Runtime`」。provider 的
解析/构造由 `runtime-provider` 的工厂完成并在 `apply` 安装服务；会话 store 构造与打开在
`runtime-session` 的 `apply` 完成（`BuildEnv` 只剩 `config` 与 provider 候选表）；装配顺序由
`requires()` 的 `ServiceKey` 依赖图与
`before`/`after` 行提示拓扑排序保证，写错顺序会被 kernel 直接拒绝；`Runtime` 只持有 kernel 与本次
会话 writer，是薄 facade；调用方（headless / 桌面）用 `Runtime::service::<T>()` /
`Runtime::require::<T>()` 按类型取 agent、session、workspace、goal 等服务，不再有专用字段。
详见 §2.40。

**Plugin 与 Service 的分工（服务契约）**：预设行 id 是配置 / `plugins.toml` 补丁 / `before` / `after`
的字符串键；插件间的能力依赖一律用类型化 `ServiceKey { name, TypeId }`（`name` 只作诊断/文档标签）。
`Plugin::provides` / `requires` / `optional_requires` 返回 `&'static [ServiceKey]`，内核按 `TypeId`
解析：提供方先于消费方；硬依赖缺失报 `UnknownRequirement { plugin, missing: 服务名 }`；同一 `TypeId`
被两个插件声明提供报 `DuplicateService`；可选依赖缺失仍记 `missing_optional` 且插件照常 `apply`。
`HostPlugin`（内部插件）提供 `ToolHost`；5 个工具行与 `runtime-tools` / `runtime-mcp` 都依赖它，
工具行先于 `runtime-tools` 的 order hint 仍按行 id。`Plugin::provides` 是对 `ctx.provide::<T>` 的
类型声明，且**构建期强制校验**：`Ctx::provide` 只接受已声明服务的 TypeId，重复/覆盖其他 owner 被拒绝；
内核对每个插件 apply 后的实际注册集合与 `provides()` 逐一对照（`ProvidesMismatch`），所以条件提供
必须在 `provides()` 中如实返回子集（`TeamPlugin` 在 `subagents=false` 时返回空；`GoalPlugin` 把
`SessionService` 声明为硬依赖并总是提供 `GoalService`）。构建成功后服务表 seal，晚到
`ctx.provide` 报 `ServiceTableSealed`；插件写入未声明服务报 `UndeclaredProvide`，重复/覆盖报
`ServiceAlreadyProvided`（不再 last-writer-wins）。raw/any 通道退出核心服务表，`Kernel::services()`
不再暴露，类型化服务只能经 `ctx.provide`/`Ctx::get`/`Kernel::get` 使用。
`Kernel::plugin_contracts()` / `Runtime::plugin_contracts()` 给出已应用插件的只读契约快照（含内部
`HostPlugin`），供测试与插件页诊断；`Runtime::service::<T>() -> Option<Arc<T>>` 是宿主按类型取服务的
统一入口，`Runtime::require::<T>(service, row)` 对必需服务报 `MissingService`；`provider` / `session`
的两个新服务（`ModelInfoService`、`SessionHandle`）与遥测的 `SubagentHooksService` 也走同一契约。
`Runtime` 的专用服务字段已移除（只剩 kernel 与 writer）；`HostServices` / `TurnContext` 的长期
宿主/每轮分层见 §2.41 与 `docs/HOST-TURN-OWNERSHIP.md`。

循环本身也是插件：`drust-agent` 定义 `Agent` trait（run / resume / cancel）与装配声明 `AgentSpec`、
工厂 `AgentFactory`。生产默认只有 `AgentLoopFactory -> AgentLoop` 一套实现；`RuntimeConfig.agent_factory`
（或插件行选择的工厂）在装配期替换成另一实现，子代理宿主与评测也经同一个工厂获取循环，不做运行中热换。

每个 runtime 插件都声明非空 `schema()`（统一目录在 `drust-plugin-schema`，与各行的
`deny_unknown_fields` 配置结构体由测试逐字段对齐）；`RuntimeError::MissingSchema` 拒绝没有 schema 的
runtime 行。`Runtime::plugin_schemas()` 过滤内部 `HostPlugin`，按应用顺序列出真正行的 schema；
`drust_presets::inventory` 同样为工具行与 runtime 行填 schema，插件页因此可以编辑全部行。

调用方仍保留两件事，这是边界不是遗漏：provider 的凭据/配置来源（环境变量/密钥是入口约定）、
hooks 怎么接（终端/窗口观测是入口职责）。provider 实例本身、session store/writer 与 `AgentLoop`
怎么建都不再是入口职责。

### 2.19 权限默认：窗口收紧到工作区

`--sandbox` 仍是显式可选（read-only / workspace-write / danger-full-access），CLI 默认不变。
桌面窗口把默认改成 `workspace-write{cwd}`：提示注入即使骗模型跑命令，也写不出当前工作区。

权限与开关都落在 `settings.json` 里，改完即时重建配置、下一轮生效：

- `sandbox`: `read-only` / `workspace-write` / `danger-full-access`，缺省 `workspace-write`；
  坏值回退到 `workspace-write` 并在 stderr 提示一次（不让一个手误把窗口降成完全访问）。
- `asyncAgents`: 是否用 `spawn_agent` 那组异步委派工具（默认 `true`）。
- `askShell`: 是否对声明需要确认的工具（`shell`、`shell_persistent`）逐个人工确认，
  映射到 `ApprovalMode::Ask` + `TauriApprover`。

`settings_get` 回报的是**生效值**（含环境变量来源），不是文件里的原样，
因此界面上看到的就是本轮真正会用的权限。

### 2.20 异步委派：spawn 立刻返回

同步 `subagent` 会阻塞一整轮，长任务只能干等。开 `async_agents` 后换成 DSH 同款工具：

- `spawn_agent{prompt,system?,model?}` → 立刻返回 `spawned agent-1 (session …)`，后台跑；
- `wait_agent{names?,timeout_ms?}` / `list_agents{}` 读快照；`send_message` 给运行中的子代理投递下一条
  用户消息；`interrupt_agent` 置取消位（沿用 100ms 轮询）。
- `runtime-team` 插件把 `SubagentHost` 与异步运行时收进 `TeamService` 服务；缓存归服务实例所有，
  不放进进程级静态表，因此不同 runtime / 不同会话不共享子代理表。宿主可用
  `RuntimeConfig.team_service` 注入同一会话的既有服务，让活的子代理跨轮保留。
- 终态在**观测时**记一次，不回溯造事件：工具只在自己调用期间能写 effect，所以 `spawn_agent` 只
  记 `running`；第一次看见某个子代理进入终态的 `wait_agent` / `list_agents` 调用会补一条
  `task.state{status:completed|failed|cancelled}`（每行只报一次，`AgentRuntime` 里 `reported` 位去重）。
  事件时间等于观测时间，不是完成时间——这一点写在这里，免得以后把 `ts` 当成完成时刻。
  子会话 JSONL 仍是完整记录，文本快照同时给模型。

### 2.20.1 子代理进行中进度：瞬时广播，不进日志

子代理在跑的时候父会话看不到它正在做什么，只能等 `wait_agent`——那就退化回同步委派了。
所以异步委派旁边挂一条只读旁路，让「进行中」可观察：

- 每个子代理有一份 `ProgressState`（`crates/drust-team/src/progress.rs`），`ProgressHooks`
  把 `tool_call_started` / `tool_call_finished` / `text_delta` / `run_finished` 转成
  `AgentProgress` 发进 `broadcast` 频道。容量 `PROGRESS_CAPACITY = 128`；跟不上的接收者
  丢最旧事件并计数（`AgentHandle::progress_lagged`），广播永不反压子代理。
- 运行时可选地由 `TeamRuntime::with_progress_bus` 挂一条**会话级**总线：每次 spawn 后 fork
  一个转发任务，把该子代理的事件并进总线。`list_agents` 每行在 tokens 之后追加
  `progress=<n>`（`AgentHandle::progress_count`），即这个子代理已发布的事件数——它是不是
  真在动，一眼能看出来，不必等终态。
- headless 的流式 turn 建一条 `broadcast::channel(128)`，通过
  `RuntimeConfig.subagent_progress` 交给运行时；`TurnEvent::SubagentProgress{agent,kind,…}`
  是唯一上报格式（`kind = tool_started|tool_finished|text_delta|finished`），`--json`
  里就是一行 `{"type":"subagent_progress",…}`。总线 `Lagged` 只发一条
  `error: subagent progress lagged by N` 告警，不补发、不重试。
- **进度是瞬时的，绝不写 SessionWriter**：日志仍然只有终态 `task.state`（见 2.20），
  子代理崩了也不会留下半截进度记录。装配层按父会话缓存运行时，缓存命中时忽略新总线
  （不重建运行时，否则会丢掉已 spawn 的子代理）。

### 2.21 成本计价：价目表 + 子代理各自的账

provider 回报的 `usage` 只有 token；本地 vLLM / llama.cpp 连成本都不报，于是账本曾长期是 `$0.0000`。
现在两件事分开：

- `drust-telemetry::price` 内置一张价目表（每百万 token 的输入/输出单价，`deepseek-chat`、
  `deepseek-reasoner`、`gpt-4o`、`gpt-4o-mini`），查询按「大小写不敏感精确匹配 → 最长前缀 → 兜底」；
  `--price-in` / `--price-out` 只覆盖当前模型的单价（只给一边时另一边沿用内置值）。
- `UsageRecord` 因此多了 `priced`（本次是否真的查到了价）与 `parent_session_id`（子代理的账归到哪个
  父会话）。`UsageSummary.totals` 里多 `unpriced_runs`，桌面设置底部会明确写「其中 N 次运行的模型
  不在价目表内，成本按 0 计」——宁可标「未计价」，也不用假数字凑。
- 子代理不再漏账：`SubagentHost::with_hooks_factory` 让每个子会话在**自己的**线程里建一份
  `TelemetryHooks`（带自己的 `session_id`、父会话 id、同一张价目表），于是子会话同时写 `traces/`
  与 `usage/usage.jsonl`。账本按 `parent_session_id` 就能把一次团队的消耗归回去。

### 2.22 沙箱的平台分工：Windows 用受限 token，其它平台 fail-closed

`--sandbox workspace-write` 在 Windows 上是真隔离（受限 token + 合成 workspace SID + Job Object）。
其它平台没有等价内核设施，所以不假装能挡：`drust-runtime` 按 `#[cfg]` 选实现——

- `#[cfg(windows)]` → `drust-sandbox-windows::WindowsSandbox`；
- `#[cfg(not(windows))]` → `drust_sandbox::PathGuardSandbox`：读放行，`read-only` 拒一切写，
  `workspace-write` 只允许写工作区**根内**（词法归一 `..` + canonicalize 最近存在祖先做组件级包含，
  Windows 下大小写不敏感），悬空软链也拒；
- 关键一条：`PathGuardSandbox::run()` **一律**返回 `Denied`（含 `path-guard cannot confine child
  processes`）——它能管住文件路径，管不住子进程，所以宁可拒绝执行，也不假装执行过。要跑命令就得
  显式选 `danger-full-access` 或去 Windows。
- 路径守卫构造时拒绝 `DangerFullAccess`（那是 `Unrestricted` 的职责）；工作区根不存在时写入失败闭合。

### 2.23 计划模式：只读门 + exit_plan_mode

`--plan`（桌面端是设置里的「计划模式」）让新一轮从只读开始，分三层：

1. **提示词**：`drust-runtime` 的 `PromptPlugin` 在 system 后面追加一段计划模式说明（可以读、搜索、
   更新待办、给出计划；不能改文件或执行命令；完成后调用 `exit_plan_mode`）。
2. **门（真正的约束）**：`AgentLoop` 每步读 fold 出来的 `state.plan_mode`；等于 `"plan"` 时，
   `write_file` / `edit_file` / `shell` / `shell_persistent` / `jobs` 以及 `memory` 的写操作在派发前被拦，
   直接生成失败结果 `code = plan_mode_read_only` 并写进日志——提示词只是建议，门才是边界。
3. **退出**：`exit_plan_mode` 是内置工具，返回一段文本并把 effect `plan.mode = {mode:"execute"}`
   带出循环；`effect_event` 把它映射成 `plan.mode` 事件，下一步的门随之放行。

事件 `plan.mode` 只在进入/退出时各写一次（fold 已经是同一个模式就不重复写），所以日志里能看出
「什么时候开始计划、什么时候开始动手」。

### 2.24 目标驱动：goal 由循环代答，--goal-rounds 自动续跑

`goal{action:set|pause|resume|clear, objective?, max_rounds?}` 不是可执行工具：它没有副作用，
状态属于会话。所以派发循环在真正调用工具前拦下它，由 `resolve_goal` 按 fold 出的 `GoalState` 代答：

- `set` 需要非空 objective，`goal_id = "goal_" + sha256(session_id + objective)[..16]`；同一个目标
  再 `set` 只把 `revision` 加一并保留已花轮次；
- `pause` / `resume` 要求已有目标；`clear` 写 `goal.changed{goal:null,rounds:0}`；
- 只写 `goal.changed`，`tool.result` 由公共路径补齐（每个 `tool.call` 必有结果这条不变量不破）。

`--goal-rounds N` 由 `runtime-goal` 行提供的 `GoalService` 驱动：首轮 `Completed` 之后读日志里的
active 目标，还有轮次就再发一条「（自动继续 r/N）当前目标：…」的用户消息继续；没有目标就停在一轮。
续跑的每轮都是新的 run（新 run/turn 事件），不是把多轮揉进一个 run，日志语义不变；headless 只调用
`runtime.goal.drive(...)`，不再内建 goal 过程。删掉 `runtime-goal` 行时 `runtime.goal` 为 `None`，
退化为单轮（`GoalService` 仍带每轮 workspace 记录钩子）。

### 2.25 多 provider 注册表：按 kind 构造，配置换线不重编译

`drust-llm` 定义 `ProviderSpec{kind, model, base_url?, api_key?, options}` 与
`ProviderFactory`/`ProviderRegistry`；`ProviderFactory` 带 `display_name`/`description`/`config_schema`
元数据，注册表按 `kind` 查工厂、构造 `Arc<dyn LlmProvider>`。内置候选集中登记在 `drust-llm-catalog`
（runtime 不再硬编码厂商列表）；`RuntimeConfig.provider_registry` 允许宿主/测试注入整表替换候选。
新 provider = 新 crate 实现 `ProviderFactory` + 在 catalog 登记候选 +（可选）预设行，不改 runtime/headless。
内置三家：`openai`（chat/completions）、`deepseek`（复用 OpenAI wire，默认
`https://api.deepseek.com/v1`）、`anthropic`（原生 Messages API：`message_start` /
`content_block_delta`(text|thinking|input_json_delta) / `message_delta` / `message_stop`，
`tool_use`/`tool_result` 映射回 `Part`）。

选择顺序：`--provider` > `DRUST_PROVIDER` > `deepseek`；凭据 `spec.api_key` > 各家环境变量
（`DEEPSEEK_API_KEY`/`ANTHROPIC_API_KEY`/`OPENAI_API_KEY`）> `DRUST_API_KEY`。未知 kind 的
`LlmError::UnknownProvider{kind, known}` 会把已知列表带进 headless/CLI 报错，且不建会话目录。
`model.selected` 只记录 kind+model：base_url 可能内嵌凭据或查询参数，按「key 不进日志」的
硬约束一并省略。

### 2.26 会话 fork：在完整 turn 边界切前缀，源日志只留一条记录

`drust_session::fork(data_dir, id, at)` 复制 `header + events[..=at]` 成一个新会话文件，
`at` 是 1-based 事件 seq，缺省取最后一个合法边界。边界规则：前缀内不能有未闭合的 turn，
且必须止于 `turn.ended`（无 turn 的会话止于 `run.finished`）——所以切出来的日志折叠后
与源会话前缀逐项相等（messages / todos / last_seq / last_message_id）。

新会话 `parent_id = Some(源)`、`fork_at = Some(at)`、`origin = Fork`（旧的 `parent_id` 补了
`#[serde(default)]`，缺字段的旧日志照读）。源日志只追加一条 `session.forked{from, at_event,
new_session}`；写新文件失败会删掉半成品，源文件字节始终不变。`revert` 不用单独机制：
fork 到目标点再继续就是回退，旧日志永不被改写。

CLI：`drust fork <SESSION> [--at SEQ] [--json]`；错误区分 `invalid session id` / `no session` /
`NotABoundary` / `OutOfRange` / `Locked`（别的 writer 持锁时提示重试）。

### 2.27 运行时装配：预设文件是唯一接线处

B2 之后 `crates/drust-headless` 只剩"参数 → `RuntimeConfig` → turn driver"，
`cargo tree -p drust-headless --depth 1` 只有 core / agent / runtime / serde / serde_json /
thiserror / tokio（session、llm、tools、projection、sandbox、telemetry 都经 `drust_runtime::drust_*`
re-export 使用，不再直接依赖）。

`presets/standard.toml` 现在两条腿都写全：五条工具行（`kind = "tool"`：fs / agent / shell /
web_fetch / 默认关闭的 run_code）+ 二十条运行时行（`kind = "runtime"`：provider / tools /
approval / sandbox / team / asker / compaction / prune / auto-title / goal / interceptors / prompt /
session / workspace / telemetry / agent / projection / mcp / ptc / schedule）。
`drust_kernel::PluginKind{Tool, Runtime}` 挂在
`BundleEntry.kind` 上（`#[serde(default)]`，旧文件照读），`BundleEntry.inactive`（`Option<bool>`，
`#[serde(default)]`）支持 `inactive = true` 停用行、后层 `inactive = false` 重新启用；`Bundle::merged()`
负责把多层叠成一个 bundle，`drust_presets::layers()` 依次叠内置层、用户预设、`plugins.toml`。
装配由 `drust_runtime::FactoryRegistry::default_registry()` 的 `RuntimeFactory` 完成（standard 有
17 条 active runtime 行；旧四个策略工厂保留做直接兼容）；`Runtime::assemble_with` 把服务装进 kernel 的 `Services`，`Runtime` 只持有 kernel 与 writer，
通过 `service::<T>()`/`require::<T>()` 交回 `SessionService` / `TelemetryService` / `AgentService` /
`McpService` / `TeamService` / `WorkspaceService` / `GoalService` / `ScheduleService` / `PtcService`
等服务，并提供 `hooks()`、`take_session_writer()`。

降级语义是这一节的重点：`runtime-telemetry` 行标了 `critical = false`，删掉它 build 照样成功，
只是 `telemetry` 与 `hooks()` 为 None、不建 traces/usage，一轮仍然能跑完（测试
`a_runtime_without_the_telemetry_row_still_runs_a_turn`）；而 `runtime-session` 是硬依赖，
删掉直接报 `RuntimeError::MissingService { service: "SessionService" }`
（测试 `removing_the_session_row_reports_missing_session_service`）。

服务契约是 trait + 实现分离：`SessionStore`/`FsSessionStore` 与 `SessionService`、
`TelemetryService`（内含 `TelemetryHooks`）、`ProjectionService`、`McpService`、
`TeamService`、`WorkspaceService`、`GoalService`、`ScheduleService`、`PtcService`。
headless 仍是 turn driver 的宿主（B2a 的决定），但不再知道这些服务怎么造。

### 2.28 插件契约：可选依赖、能力声明、配置校验、降级报告

`Plugin` 通过三个默认方法声明**类型化服务契约**（名字只作诊断，依赖按 `ServiceKey` 的 `TypeId`
解析；详见 §4.3）：

- `provides()`：声明本插件应用后提供的服务（与 `ctx.provide::<T>` 对应的类型声明）；供依赖图、
  `plugin_contracts()` 与插件页诊断使用。一个插件可以声明多个服务。
- `optional_requires()`：缺失时插件照常 `apply`（自行用 `Ctx::get` 判断降级），不会 build 失败；
  缺失的服务名记进 `BuildReport::missing_optional`；满足时提供方排在使用方之前。
- `requires()`：硬依赖；缺失即 `UnknownRequirement { plugin, missing: 服务名 }`。`before`/`after`
  排序提示仍按行 id；plugin id 不再是依赖匹配键。同一 `TypeId` 被两个插件声明提供报
  `DuplicateService`。

`Kernel::builder()` 多了两个开关与一个报告入口：

```rust
builder.validate_config(true)   // 默认 true
builder.fail_fast(false)        // 默认 true
let (result, report) = builder.build_report();
```

`validate_config` 用自研的 JSON-Schema 子集（约 120 行，无第三方依赖、无 unsafe）：
`type`（含类型数组与 integer/number 区分）、`required`、`properties`、
`additionalProperties: false`、`enum`、`minimum`/`maximum`。错误带 plugin id 与
JSON Pointer（`/plugins/3/config/model`，`~` 与 `/` 按 RFC 6901 转义），`null` 配置视作 `{}`。

构建失败统一走 `critical` / `fail_fast` 与可查询的 `BuildReport`：`fail_fast(false)` 时非关键失败
（工厂构造、apply、apply 后契约校验）记入 `failed: [{id, stage, error}]`（`FailureStage` 为
factory / apply / contract）并继续；关键行或 `fail_fast(true)` 时中止（预构建失败为
`KernelError::EntryFailed`，apply 失败保留原错误形状）。`BuildReport` 还带 `applied`、
`missing_optional`、`inactive`（运行时过滤掉的 inactive 行）与历史 `skipped`（恒空）；一个插件都
没应用成功时返回 `NothingApplied`。工厂失败不再绕过审计/报告，失败插件已写入的服务与清理回调会回滚。

raw/any 松散通道已退出核心服务表；插件间能力交换只能用类型化 `ServiceKey`/`Ctx::provide`。
需要跨进程/领域扩展的无类型数据走外部协议或明确的领域边界，不进入内核服务表。

### 2.29 工作区改动：每轮前后各拍一次 git 快照

`drust-workspace` 用 git CLI（`status --porcelain=v2 -z` + `diff --numstat -z HEAD`）拍快照，
`Snapshot::changed_since(&before)` 给出 `FileChange{path, status, additions, deletions}`，
`ChangeStatus` 是 added/modified/deleted/renamed/untracked。非 git 仓库或没装 git 时返回 None，
整条链静默降级（不是错误）。

`runtime-workspace` 行提供 `WorkspaceService`（`workspace_diff` 开关来自 `RuntimeConfig` 或行配置），
`watch_for(&writer)` 每轮按会话 header 的 cwd 取一个新 `WorkspaceWatch`：`new(root)` 先拍首个快照，
`record(&mut writer)` 在一轮结束后拍第二个，有差异就写一条 `workspace.changed`（free 关联、fold 替换
上一轮的 diff），没有差异什么都不写。headless 的所有 turn 路径都经 `runtime.workspace` 取 watcher；
CLI 用 `--no-workspace-diff`、配置用 `workspace_diff = false` 关掉；删掉 `runtime-workspace` 行时
`runtime.workspace` 为 `None`，不产生 workspace 事件。

投影 `workspace` 把它变成 `{files, additions, deletions}`；桌面检查器里是「工作区改动」
小节（文件数、增删行、逐文件状态），不写回日志——日志里只有事件本身。

点开某个文件看补丁走桌面的 `workspace_diff(path)` 命令：`drust-workspace::diff_path`
先 `git diff -- path`，未跟踪文件退到 `git diff --no-index NUL file`，仍为空则把整个文件
合成成“全是新增行”的补丁。首次 `git` 调用冷启动或超过 1s 超时不会让整次读取失败，
而是继续走这两条兜底（审查 B9 项：老实现在这里直接返回 None，卡片显示“没有可展示的改动”）。

### 2.30 计划任务：桌面常驻 ticker 到点开新会话

`<data>/schedules.json`（原子写、无 BOM、坏文件当空）存
`Schedule { id, prompt, every_secs, at, paused, last_fired, next_at }`。规则、持久化与触发
编排归 `drust-schedule` 的 `ScheduleService`：`runtime-schedule` 行把它装进 kernel 服务表
（可缺省，删行后 `Runtime.schedule` 为 `None`）；桌面宿主经 `ScheduleDriver` 接上服务，
自己只保留 30s ticker 与窗口级适配（会话槽、配置、`schedules-changed`/`sessions-changed`
事件）。`take_due` 先把 `last_fired` 落盘再返回，所以进程崩在
「取任务」与「跑任务」之间会丢这一次（不会重复）；停机期间错过多次只补一次（`missed` 计数）；
同一任务上一轮没跑完时不重叠启动。

到点的轮由桌面宿主用 `drust_headless::run_scheduled_turn` 跑（`DueFire` 来自调度服务）：
会话头 `origin = "schedule"`。
会话打开时先由 `FsSessionStore::open` 写 `model.selected`，紧接着写
`schedule.fired { schedule, scheduled_for, missed }`，然后才是普通的 `run.started`…；桌面另在 `<data>/schedule-fires.jsonl` 记一行
`{type:"schedule.fired", schedule, session, scheduledFor, missed, firedAt, error?}` 便于对账。
ticker 随窗口退出而停（不做后台守护进程）；headless/CLI 不启动 ticker，
`run_scheduled_turn` 只是一次性执行一轮。

### 2.31 MCP 管理面：宿主、状态与进程外重连

MCP 不再是「启动时一次性握手」：`drust-mcp` 的 `McpHost` 为每个 server 保留句柄与状态
（`Starting` / `Ready` / `Failed { reason, stderr_tail }`），`McpServerStatus` 另带
`tool_count`、`started_at`、`last_error_at`。握手与 `tools/list` 各 5s 超时，子进程 stderr
用环形缓冲保留最近 8 KiB，失败时这段尾巴随状态一起可见。工具仍在装配期一次性快照
（`register_tools` 只注册 `Ready` server 的缓存工具列表），所以 `mcp.toml` 的改动与手动
重连都是**下一轮生效**；in-turn 动态增删明确不做（记入未来）。

`mcp.toml` 顶层新增可选 `startup = "warn" | "fail"`：缺省 `warn`（连接失败的 server 记
`Failed` 后跳过，装配继续），`fail` 让装配在第一个失败处停下；其它值在解析时报
`McpError::Config` 并带上出错位置（toml 的行列）。`drust-runtime` 的 `runtime-mcp` 行读
配置、按策略建 `McpRuntime`（`Arc<McpHost>` + 解析后的 settings），连接期收集就绪
server 的工具，`apply` 时注册进共享 `ToolHost` 并把 `McpService` 放进服务表。
`runtime-mcp` 是非 critical 行：删掉它就没有 `McpService` 与 MCP 工具（不存在空宿主
兜底）；行存在但没有 `mcp.toml` 或 MCP 被关闭时得到 `server_count = 0` 的空宿主。
`runtime-tools` 只收口共享工具表，不再连接 MCP；MCP 工具在 `runtime-team`、
`runtime-ptc`（执行器的工具快照）与 `runtime-agent` 取工具快照之前进入 `ToolHost`
（`optional_requires` 声明的可选依赖边）。
`Runtime::mcp_host()` 是调用方拿 `McpService` 的地方。

管理面是进程外的：`drust mcp status` 直接读 `<data_dir>/mcp.toml`、起 host、每个 server
打印一行 `name  state  tools=N  started_at=…`（失败行追加 reason 与 stderr 尾巴，`--json`
输出同名字段），没有 `mcp.toml` 时打印 `no mcp.toml` 并退出 0；
`drust mcp restart <NAME>` 在独立进程里重新连这个 server，未配置的名字退出 1。两者都不
建会话，也不经过 `Runtime::build`。

### 2.32 PTC 执行器：模型只见 `run_code`（`--ptc`）

`ToolExecutor` 是工具执行的 seam，默认实现仍是本进程的 `NativeExecutor`。PTC 模式换的是
两层：`drust-ptc` 的 `PtcExecutor` 用 node 子进程跑模型写的程序，程序里的每次工具调用
按逐行 JSON（`{"call":"tool","id","name","arguments"}` → 宿主执行 → `{"id","ok","content"}`）
回灌给宿主；`AgentLoop` 的工具表同时换成只含 `run_code` 的注册表（`PtcExecutor::registry()`，
里面的 `RunCodeTool` 被直接调用只会报错，因为真正执行者是 executor）。`allow_all_registered`
允许程序调用所有已注册工具，但审批与沙箱仍逐次生效；`--ptc` 默认关，开着就需要本机有 node。
`runtime-ptc` 插件行提供 `PtcService`（`enabled = false` 缺省；`ptc_backend`/`ptc_runners` 可选），
`tool-run-code` 工具行是 `run_code` 的显式工具声明（默认 `enabled = false`，不改变普通工具表）。
**不内嵌 JS 运行时**：语言与进程模型是宿主的选择，不是日志格式的选择。

### 2.33 插件设置页与单插件重载

`drust_presets::inventory(data_dir, name)` 把合并后的每一行原样交给 UI：`PluginRow { id, plugin,
kind, critical, inactive, config, schema }`，工具行经工具行工厂拿 schema 并做预检，runtime 行从
`drust-plugin-schema` 的共享目录拿 schema（缺失即报错）；`PluginReport` 列出 applied/skipped/inactive/
failed。`inactive = true` 的行保留展示（runtime 行仍带 schema）但不参与装配。桌面 `plugins_get` 读它，
`plugins_set` 把改过的行写成**用户层补丁**（`<data>/plugins.toml`，同 id 用 `merge_patch` 就地合并，
未改的行不写），所以内置预设不动、下一轮对话生效；保存前 UI 会丢弃「原配置里没有的键」的布尔
默认值，避免把缺省 true 写成 false。

`Kernel` 现在为每个插件保留独立 `Scope` 与 config，`Kernel::reload(id, config)` 只 dispose 目标
插件的 effect、移掉它 provide 的服务再用新配置重新 apply；依赖方手里的旧 `Arc` 不会被替换，
新查表才拿到新实例，坏配置回滚服务表。没有 UI 按钮：插件页写文件 + 下一轮重建已经覆盖真实需求。

### 2.34 内存会话后端与 CLI 管理命令

`SessionWriter` 的存储抽成内部 `Backing { File, Memory(Arc<Mutex<Vec<u8>>>) }`（不泛型化，
因为日志格式与锁语义不该随后端分叉）：`create_in_memory` / `open_in_memory` / `read_memory`
与文件路径共用同一套解析（`parse_lines`），同一块内存的第二个 writer 报 `Locked`。
`drust-runtime` 的 `MemorySessionStore` 实现 `SessionStore`，给测试与将来的嵌入场景用；
云形态（租约、对象存储、跨设备同步）仍不做。

`delete_session` / `rename_session` 下沉到 `drust-headless::manage`：锁检查、`session.title`
事件追加、标题 trim 与按字符截 60 都在这里；CLI `drust delete` / `drust rename` 与桌面命令
共用同一实现，桌面只剩错误文本转换。

### 2.35 中止发生在工具步时，界面说「已停止」

用户在工具执行中按停止，日志会留一条未配对的 `tool.call`，fold 派生一条 `is_error = true`
的 repair 消息（`"tool result was never recorded…"`）。这一条在日志里必须保留（事实不能改写），
但渲染层把 `repair == true` 且原因是中止的卡片画成中性的「已停止」而不是红色失败；
`UiMessage` 因此带一个 `repair` 标志，判断在投影侧、不在日志侧。

### 2.36 审查修复轮（REVIEW-B1-B10）

`docs/REVIEW-B1-B10.md` 对 B1–B10 逐条复核后，把「代码写了但真实路径没接上」的地方补齐：

- **B4 总线真正可接**：`ToolCallEvent` 带 `session`；`EventBus::veto` 逐个 handler `catch_unwind`
  （panic 视为未表态，不否决整轮）；导出 `PolicyHook::deny_tools` 示例；`RuntimeConfig.event_bus`
  与 `HeadlessConfig.event_bus` 一路下传，父 agent 与它派出的子 agent 共用一条总线。
- **B3 校验进真实路径**：`Builder` 默认 `validate_config = true`，错误带 JSON Pointer，装配层再用
  `drust_presets::locate_failure_in_layers` 拼出 `(文件:行号)`；`mount_critical(row.critical)`
  决定坏行是中止还是记 `BuildReport.failed` 继续；`Runtime` 保留 `Kernel` 并暴露 `build_report()`
  与 `plugin_schemas()`（桌面插件页的第一个消费者）。`optional_requires` 改为不跳过、记
  `missing_optional`。
- **B9 工作区改动看得见**：`WorkspaceDiffCard` 消费 `workspace` 投影，`workspace_diff(path)`
  命令按需 `git diff -- <path>`（截断）；tracker 改成并发读管道 + 轮询超时，修掉「先 wait 再 read」
  在脏工作区死锁导致快照恒 None；根目录取会话 header 的 cwd（安装目录不是 git 仓库也成立）。
- **B1/B2 provider 行生效**：新增 `OpenAiFactory`；`runtime-provider` 行可以改 kind/model/base_url/key，
  解析结果覆盖 `RuntimeConfig` 的模型与实例；`check()` 交给工厂判断凭据（`<VENDOR>_API_KEY` 回退），
  有 base_url 时允许无 key（本地服务）。
- **B5/B6 状态与进度**：`McpHost` 每次状态迁移广播 `StateChange`，runtime 在装配时把它们写成
  `mcp.server` 事件（重启后再产生的留到下次装配）；`startup = fail` 不再首败即止，后续 server 记 skipped；
  子代理进度总线可替换（`set_progress_bus`），缓存命中也会改指向；`Lagged` 有独立事件
  `subagent_progress_lagged`，不再伪装成 `error`；CLI `run --stream` 把 `TurnEvent` 逐行写成 JSONL。
- **B10 定时任务可测可编辑**：ticker 的时钟与间隔可注入（10ms tick 的真实集成测试），`schedule_update`、
  `schedule_cancel`、行内编辑、`schedules-changed` / `sessions-changed` 事件、重叠防护与轮转。
- **旧日志可读**：reader 遇到未知事件类型跳过并记 `LoadedSession.skipped`，但仍校验 seq 连续与 ts 不倒退；
  写侧仍是闭集（未知类型照旧拒绝）。

偏离与取舍：`model.selected` 只记 provider kind 与模型名，base_url 属部署细节不落盘（事件注释里写明）；
事件总线按配置注入而不是做成 kernel 插件（生命周期与 RunHook 一样是每次装配一份，做成服务反而要处理失效）。

### 2.37 桌面多会话：每会话一个运行槽

引擎本来就是「一轮 = 独立 runtime + 独立 writer + 独立取消令牌」，但桌面外壳曾把这些压成
进程级单例（`running: AtomicBool` + 一个 `cancel`），于是第二个 `turn_submit` 只能报错。
现在 `apps/desktop/src/slots.rs` 把它们按会话拆开：

- `SessionSlot`：会话 id、提交时冻结的 `HeadlessConfig`、`CancelToken`、`running`（CAS 抢占）、
  标题/起点/来源。同一会话第二次提交报 `Busy`；不同会话互不影响。
- `SessionRegistry`：`slot_for` 取或建槽、`begin/end` 抢放、`rekey`（草稿键 → 真实 id）、
  `remove`（删会话前先取消）、`abort_any`、`running()`、`sweep_idle`。上限 `MAX_CONCURRENT_TURNS = 4`，
  到上限直接拒绝（`TooManyRuns`）而不是排队——排队会让「窗口里在跑什么」无法解释。
  空闲槽 30 分钟或超过 20 个会被清掉。
- 事件两条通道：提交它的 IPC 调用仍从 `Channel` 收；同时 `app.emit("turn-event", {sessionId,event})`，
  后台会话不依赖那次调用也能被看见。两条路径共用 `TurnEventEnvelope`，JSON 完全一致。
- 审批与提问按 `(session, approval_id)` / `(session, question_id)` 路由，payload 带会话 id 与标题；
  `SessionApprover` / `SessionAsker` 在提交时把会话信息包进该轮配置。
- 计划任务也走登记表：ticker 到点先占槽（`SlotKind::Schedule`），到上限记失败留痕（`skipped`），
  成功后 rekey 到真实会话。退出时 `abort_all()` 再停 ticker。

界面侧（P2）把 `turn-event` 当主路径：按会话归位状态、侧栏显示运行脉冲、检查器「运行中」列出每个
在跑的会话、审批/提问对话框标注来自哪个会话。

### 2.38 能力皆插件对齐（P1–P14）

L1 **能力插件化**：provider 候选（`drust-llm-catalog`）、工具行、审批、沙箱、提问、压缩、剪枝、
自动标题、提示词、会话、遥测、投影、MCP、团队、PTC、工作区、目标、计划任务、Agent 循环
本身都是「预设行 + kernel 插件 + 类型化服务」；新能力 = 新 crate/插件实现 + 工厂注册 + 默认候选/预设
行，不改 kernel/headless/UI 业务分支。所有行有非空 schema 且与行配置结构体对齐；删非 critical 行
要么产生明确 `MissingService`/依赖错误，要么按约定降级（工具行缺省、asker/压缩/标题/goal/team/
workspace/mcp/ptc/telemetry 缺省或关闭），不 panic、不静默假实现。

L2 **循环可扩展**：生产只保留 `AgentLoop` 一套实现，`Agent` trait + `AgentFactory`/`AgentSpec`
允许编译期/装配期经插件行替换循环；`runtime-agent` 通过服务注入全部依赖，子代理宿主与评测也经同一
工厂获取循环，不做运行时热换。

三条机制分工固定：`RunHooks` **只观察**（流式、进度、用量、遥测），`EventBus` **广播/既有 veto**
（审批之后、执行之前，否决写 `hook.denied`），类型化拦截链（`drust-agent::Interceptor`，固定点
`pre_step` / `before_request` / `tool_pre` / `tool_post`，有序、可拒绝、快照化）是唯一能改变循环
行为的扩展机制；修改/拒绝写 `interceptor.applied` / `interceptor.denied` 审计事件，直通不写事件。

明确非目标（写死在这里，免得下次再讨论）：cordis fiber、JS 插件运行时、npm 动态安装/热重载、
客户端 UI 插件运行时/插槽、第二套生产 agent loop、第二份会话状态、整行覆盖 patch、Tailwind/shadcn。

宿主边界：`drust-headless` / `drust-cli` / `apps/desktop` / `drust-eval` 只做配置、生命周期宿主与调用。
评测经预设工具行构建工具表（`drust_presets::tool_registry`）与 `AgentLoopFactory`；桌面计划任务保留
30s ticker 与窗口适配，核心规则/持久化/触发编排在 `drust-schedule`/`ScheduleService`；`drust mcp
status/restart` 是进程外管理面，直接使用 `drust-mcp` 的 `McpHost`，不装配 runtime。

### 2.39 循环内拦截链（L2）

`drust-agent::Interceptor` 是唯一能改循环行为的扩展点（不引入 cordis 式动态 waterfall）：
统一返回 `Decision<T> { Continue(T), Deny { code, message } }`，按 `after()` 声明的依赖做稳定拓扑
排序、串行执行，`Deny` 短路；错误与 panic 显式转为拒绝码 `interceptor_error` / `interceptor_panicked`。
每轮 `run`/`resume` 开头对注册表做一次不可变快照，回合中途增删下一轮生效。

- `pre_step`：压缩/裁剪之后、最终请求发出之前拿当前消息上下文，可注入/裁剪（只改本次请求，不写日志）；
- `before_request`：最终请求发出前拿 system/tools/模型参数，可修改或拒绝；
- `tool_pre`：写 `tool.call`/checkpoint 之前（也在审批、EventBus veto、goal/ask 代答之前）校验/
  规范化/改写参数或拒绝；被拒调用仍写配对失败 `tool.result`（`error_code` = 决策码），不审批、不执行，
  B7 顺序「tool.call → checkpoint → 审批 → veto → 执行」保持不变；
- `tool_post`：工具执行之后、写 `tool.result` 之前改写/脱敏正文、标记失败或改错误码，effects 原样保留；
  只覆盖执行器实际执行过的调用（审批/veto/tool_pre 直接拒掉的调用不经过它）；
- 一步结束后的观察仍走 `RunHooks`，不新增可变的 post-step 拦截。

任何修改按拦截器顺序写 `interceptor.applied`（只记 plugin_id/拦截点/变更字段名），拒绝写
`interceptor.denied`（plugin_id/拦截点/决策码/截断原因摘要，不记 API key、完整 prompt、完整敏感输出）；
直通不写事件。`runtime-interceptors` 行提供 `InterceptorService`（共享注册表，可缺省），
`AgentPlugin` 与 `TeamPlugin` 经 `optional_requires` 取它并注入主循环与子代理（子代理继承同一份
注册表）；删行时按 `RuntimeConfig.interceptors` 显式注入兜底，否则无拦截器直通。

### 2.40 Provider 与 Session 所有权归插件

`Runtime::assemble_with` 不再在 kernel 之前解析 provider 或打开会话；两者由插件工厂/插件 `apply`
拥有（`BuildEnv` 收缩为 `{ config, providers }`）：

- **Provider**：`ProviderFactory` 解析 provider 行，优先级保持「注入 `RuntimeConfig.provider` 实例 >
  provider 行字段 > `RuntimeConfig.provider_spec`」；注入实例存在时忽略行配置并 warn。`ProviderPlugin`
  在 `apply` 提供 `LlmService` 与 `ModelInfoService`（provider 标签 + 模型名，**不含** api_key/base_url），
  schema 仍取自命中候选工厂的元数据；`RuntimeConfig` 不再被宿主改写 `provider_spec`/`model`。
- **Session**：`SessionFactory` 解析 `SessionRowConfig { backend: fs|memory }`；`SessionPlugin` 在
  `apply` 中要求 `ModelInfoService`，按「`RuntimeConfig.session_store` 注入优先 > 行内 `backend` >
  默认 fs」构造 store 并打开会话，提供 `SessionService`（store API）与 `SessionHandle`
  （session_id + 一次性 writer 槽）。`Runtime::from_kernel` 从 `SessionHandle` 取 writer，
  `Runtime::take_session_writer` 仍只成功一次；MCP 状态事件仍由装配层拿到 writer 后补写。
  `runtime-session` 是结构性必需行：缺失时 `assemble_with` 在 kernel 前直接报
  `MissingService { service: "SessionService", row: "runtime-session" }`（provider 行同理报
  `LlmService`）。会话打开失败（`UnknownSession` / `InvalidSessionId` / `Session`）由
  `SessionPlugin` 以 `KernelError::Apply` 携带原始 `RuntimeError` 交回；kernel 保留同 id 的结构化
  Apply，`Runtime` 还原原始 `RuntimeError` 变体。`model.selected` 仍是新会话 header 后第一条事件。
- **模型/会话信息消费方**：`AgentPlugin`、`TeamPlugin` 在 `apply` 读取 `ModelInfoService`；
  `TeamPlugin` 还读取 `LlmService` 与 `SessionHandle`；`TelemetryPlugin` 在 `apply` 用
  `ModelInfoService + SessionHandle` 构造遥测，并提供 `SubagentHooksService`（宿主注入的
  `RuntimeConfig.subagent_hooks` 优先；`TeamPlugin` 可选读取，telemetry 行缺失时退回宿主注入值）。
- **不变量**：不改变 preset 行 id / TOML 结构、session JSONL/header 格式、事件种类和顺序；provider
  候选注册、`RuntimeConfig` 注入 seam、`Runtime::build/assemble_with`/
  `Runtime::service`/`require`/`plugin_contracts`/`take_session_writer` 保持。**批次三**把
  `Runtime` 收缩为薄 facade（只持有 kernel 与 writer，专用字段已移除），headless 已迁到
  `service`/`require`；`HostServices`/`TurnContext` 长期宿主分层见 §2.41；不引入动态加载/HMR。

### 2.41 HostServices 与 TurnContext：长期宿主 vs 每轮上下文

批次三把“可跨轮复用的宿主资源”从每轮装配体中显式分出来（ADR 见
[`docs/HOST-TURN-OWNERSHIP.md`](docs/HOST-TURN-OWNERSHIP.md)）：

- `HostServices`（长期）：provider 实例与 `ModelInfoService`、`SessionStore`、MCP 宿主、
  `ScheduleService`、拦截器注册表、提问通道、子会话 hooks；全部来自一次正常 `Runtime` 装配的
  服务表（`HostServices::from_runtime`/`Runtime::host_services()`），不是手工构造。
- `Host` 长期持有 `HostServices`；`Host::build(config)` 构建首个 `TurnContext`，之后 `Host::turn(config)`
  把宿主句柄写进 `RuntimeConfig` 的注入缝（`provider`+`model_info`、`session_store`、`mcp_service`、
  `schedule_service`、`interceptors`、`asker`、`subagent_hooks`），再走正常插件装配。
  宿主值优先于该轮配置同名字段；换 provider/MCP/调度表需重建 Host。
- `TurnContext` 是每轮/每 agent 的 `Runtime` 薄包装（`Deref`/`DerefMut`），每轮重建 kernel、writer、
  工具表、agent、team、PTC、goal、workspace、遥测；writer 仍一次性取走。并行会话各自持有 Host。
- `RuntimeConfig` 新增 `model_info`（复用 provider 时保持标签/模型）与 `mcp_service`（复用 MCP 连接、
  本轮重新注册工具快照）；`mcp = false` 时仍不复用连接。
- headless 已通过 [`SessionHost`](crates/drust-headless/src/run.rs) 接入：它把首个
  `Host::build` 的宿主持有并在后续 `run_turn`/`run_turn_streaming`/`resume_turn` 调用中复用
  `Host::turn`，未指定会话时记住首轮打开的 session id；原单轮 API 保留为临时 `SessionHost`
  包装（行为不变）。桌面宿主尚未接入（在途改动不触碰），CLI 一次性进程无复用收益；
  行合并/薄壳下沉仍在后续批次。

## 3. 事件与关联

- envelope：`seq / ts / run_id? / turn_id? / step_id? / trace_id?` + `type` + `data`。
- 关联强度由事件类型决定（`EventKind::correlation()`）：
  run.* 只带 run；turn.* 只带 run+turn；step 内事件四件套齐全；状态事件（title/todo/…）全可选。
- 未知事件类型读取即失败；`plugin.<id>.<event>` 例外，只校验 envelope。
- 当前 40 种事件（含 P14 的 `interceptor.applied` / `interceptor.denied`）；新增一种要同时补 `correlation()`、`name()`、fold 分支与（按需）投影，
  四件套缺一个就会在 `cargo test -p drust-session` 里被事件往返测试抓住。

## 4. 插件内核（drust-kernel）

四要素跟 DSH 对齐：`id` / `requires` / `schema`（JSON Schema）/ `apply(ctx, config)`；`requires` /
`optional_requires` / `provides` 用类型化 `ServiceKey` 表达服务契约（见 §4.3）。

- 服务是**类型化**的：`ctx.provide::<T>(v)` / `ctx.require::<T>()`，没有字符串服务名。
- 启动顺序由 `requires` 拓扑排序决定，环和未知依赖都在 build 期报错。
- 配置用 JSON Merge Patch 分层叠加（bundle → 用户 → 显式 patch），
  所以"产品变体"是配置补丁，不是 `cfg!` 分支。
- bundle 是 `[[plugins]]` 的层叠：同 id 后层即 patch（`config` 用 JSON Merge Patch 叠、
  `plugin` 变了直接报错），`before` / `after` 与 `requires` 一起参与拓扑排序，
  `critical = false` 的缺失插件告警后跳过。
- 服务契约（类型化）：`requires()` / `optional_requires()` / `provides()` 接收/返回 `ServiceKey`
  （`name` + `TypeId`）；内核按 `TypeId` 解析依赖与重复提供；可选依赖缺失时插件照常 apply 并把
  服务名记进 `missing_optional`（硬依赖缺失报 `UnknownRequirement`）；`Builder::validate_config(true)` 用自研
  JSON-Schema 子集（type/required/properties/additionalProperties/enum/minimum/maximum）校验配置，
  错误带 plugin id 与 JSON Pointer；构建期校验 `provides()` 与实际注册集合一致、拒绝未声明/重复/
  覆盖，构建成功后 seal；`fail_fast(false)` + `build_report()` 一次尝试全部插件并报告
  applied/missing_optional/failed，全失败才算失败。

### 4.1 presets：bundle 的唯一真实入口

`drust-presets` 只负责声明式预设：读内置 TOML 与两层用户补丁，合并同 id 行并给出
行清单；它不再自己组 kernel，也不再把工具表塞进第二层 sub-kernel：

1. **内置层**：`presets/standard.toml`（全部工具行 + 17 条能力行；四个策略行已合并为
   `runtime-policy`）与 `presets/minimal.toml`（只有 fs 工具行），
   用 `include_str!` 编译进二进制——预设不需要安装，也不会因为文件丢失而无法启动。
2. **用户预设**：`<data_dir>/presets/<name>.toml`，同 id 即 patch。
3. **用户插件**：`<data_dir>/plugins.toml`，最后一层，通常是"关掉某个我不想要的东西"。

`load(data_dir, name)` 返回 `Preset`：`rows()`（合并后的声明式行，含 inactive 行）、`tool_rows()`
（跳过 inactive）、`ids()`。行字段里 `inactive` 三态合入：未写继承下层，`true` 停用，`false` 重新启用；
`Bundle::assemble` 与 runtime 装配都跳过 inactive 行，`tool_registry` 也跳过 inactive 工具行。
工具行由 `drust_presets::build_tool_plugin(plugin, config)` 构建后直接挂到 `drust_runtime`
的主 kernel 上；`ToolHost` 由主 kernel 先挂载的 `HostPlugin` 提供，每个工具插件都通过
`requires` 依赖它；`runtime-tools` 在所有工具行之后收口共享工具表。MCP 工具由
`runtime-mcp` 注册、委派工具由 `runtime-team` 注册，三者写进同一张 `ToolHost`，
且发生在 `runtime-agent` / `runtime-team` / `runtime-ptc` 取工具快照之前。
用户层 TOML 解析失败时错误统一投影成 `PresetError::Toml { path, message }` 并**带上文件路径**；
插件配置/内核错误由 runtime 在装配后经 `locate_failure_in_layers` 映射回具体文件与行号。

**策略行合并与迁移**：asker/compaction/prune/auto-title 合并成一条 `runtime-policy` 行（一插件多服务），
行配置 `asker=false` / `compaction=false` / `prune=false` / `auto_title=false` 分别等价于旧分立行缺失；
`prune=false` 仍由 kernel 报 `UnknownRequirement`（`runtime-agent` 缺 `PruneService`）。旧行 id 在
`drust_presets::layers`/`normalize_legacy_layers` 与 `Runtime::assemble_with` 进入 kernel 前自动迁移为
`runtime-policy` 的对应开关（旧行 `inactive = true` → 开关 `false`，否则 `true`），用户 `plugins.toml`
可继续写旧 id；两个旧策略插件类型仍保留于公开 API 做直接兼容。

命名上有一处容易混：bundle 行上的 `critical` 表示"工厂缺失是否致命"，
而 `tool-shell` 的**配置**键叫 `require_approval`（默认 true）——它只声明"这个工具该不该问人"，
真正问不问由宿主传给 loop 的 `ApprovalPolicy` 决定。两个 `critical` 同义不同责，所以刻意没沿用旧名。

运行时是主要使用点：`Runtime::build` 调 `drust_presets::layers()`。非 standard 预设只继承
`CORE_RUNTIME_ROWS`（provider/tools/approval/sandbox/policy/prompt/session/telemetry/agent/projection），
不继承 standard 的可选能力行（team/goal/interceptors/workspace/ptc/mcp/schedule）；standard 自己写全
这 17 条 runtime 行。选中预设的完整层（runtime + tool 行）叠加在 core 基线上，所以 `--preset`
既能选择工具行，也能追加/停用能力行或补丁 runtime 行配置（缺省 standard；minimal 因此只装配 core
runtime + 文件工具）。所有行都挂到同一个主 kernel，按 `FactoryRegistry`
（runtime 工厂）与 `build_tool_plugin`（工具行工厂）构建，`plugin_schemas()` 因此能看到
工具行与运行时行的 schema。**预设加载先于 provider 构造**，所以 `--preset nope` 报的是
"未知预设"而不是"缺少 API Key"。见 §2.27。
评测（`drust eval`）不启动 runtime，经 `drust_presets::tool_registry(data_dir, preset)` 用同一批
工具行工厂与 `ToolHost` 构建工具表，再经 `AgentLoopFactory` 跑回放。

### 4.2 生命周期：清理是登记出来的，不是猜出来的

`Ctx` 现在带作用域（`Scope`），插件的 `apply` 可以登记反向清理：

```rust
ctx.effect(move || { /* 撤销注册的东西 */ });
```

- `Kernel::dispose()` 按**注册顺序的逆序**执行全部清理，幂等；Kernel 被 drop 时同样触发。
- `Scope` 句柄共享同一个内部状态，只有**最后一个句柄** drop 时才真正执行——
  否则 `Ctx` 的每个克隆都会提前清理。
- dispose 之后服务表清空（`Services::clear`），所以"卸载"之后 `ctx.require` 会如实报缺失。
- `Kernel::plugin_schemas()` 是 `Plugin::schema()` 的第一个消费者：按执行顺序给出
  `(id, JSON Schema)`，桌面设置页可以据此渲染表单，不用再手写一份 schema。
- 粒度说明：一次 `build` 的晚到注册共用一个内核级 Scope，所以 `dispose` 是**整内核卸载**；
  每个已应用插件另有自己的 Scope，`Kernel::reload(id, config)` 因此能只重载一行配置（依赖方持有
  的旧 `Arc` 不会被替换，重新查表才得到新实例）；不做运行时 HMR/任意插件热替换。

### 4.3 服务契约：Plugin 与 Service 的分工

- **Plugin（装配/生命周期/配置单位）**：行 id（TOML / patch / `before` / `after` 的字符串键）、工厂、
  schema、`apply` 与 effect；`Plugin` trait 本身在 kernel。
- **Service（跨插件类型化 API）**：`ctx.provide::<T>` 放入服务表的值（struct 或 trait object）；
  `ServiceKey { name, TypeId }` 只用于契约声明与依赖解析，`name` 是错误/报告/文档标签。
- **依赖解析**：`requires()` / `optional_requires()` 返回 `&'static [ServiceKey]`；内核按 `TypeId`
  找到唯一提供方并排序。**plugin id 不作为依赖匹配键**；`before` / `after` 排序提示仍按行 id。
  同一 `TypeId` 被两个插件声明提供报 `DuplicateService`；硬依赖缺失报 `UnknownRequirement`
  （`missing` 是服务名）；可选缺失记 `missing_optional` 且插件照常 `apply`。
- **一插件多服务**：`provides()` 可返回多个 key，`apply` 可多次 `ctx.provide`；不强制一行一服务。
- **服务表所有权与 seal**：每个 `TypeId` 至多一个 owner；`Ctx::provide` 检查声明、重复/覆盖与构建后
  seal；`Services` 只保留类型化通道（raw/any 已移除），`Kernel::services()` 不再公开可变表。
  apply 后实际提供的 TypeId 集合必须等于 `provides()`，否则 `ProvidesMismatch`；条件提供按自身配置
  或依赖声明子集（`TeamPlugin` 随 `subagents`；`GoalPlugin` 硬依赖 `SessionService`）。reload 内部
  使用受控的重载上下文，Q3 另议。
- **诊断**：`Kernel::plugin_contracts()` / `Runtime::plugin_contracts()` 给出 id + provides/requires/
  optional_requires 快照（含内部 `HostPlugin`）；`Runtime` 是只持有 kernel 与 writer 的薄 facade，
  `Runtime::service::<T>() -> Option<Arc<T>>` / `require::<T>()` 是宿主按类型取服务的入口（没有
  专用服务字段）。`drust-runtime::services` 集中 runtime 服务常量（含 `ModelInfoService` /
  `SessionHandle` / `SubagentHooksService`）；`ToolHost` 常量在 `drust-presets::host`，由 `HostPlugin`
  提供。
- **服务所有权**：`runtime-provider` 在工厂/apply 解析并构造 provider，提供 `LlmService` +
  `ModelInfoService`；`runtime-session` 在 apply 选择 store（注入 `session_store` > 行配置
  `backend` > fs）、打开会话并提供 `SessionService` + `SessionHandle`；`BuildEnv` 只带 `config` 与
  provider 候选表。模型/会话信息由消费方在 apply 读取服务，不再由宿主预构造或改写配置。
- **实现细节**：MSRV 1.85 下 `TypeId::of` 不是 const，因此 `ServiceKey` 以 `fn() -> TypeId` 函数
  指针保存类型身份，`ServiceKey::of::<T>(name)` 仍是 `const fn`，可在静态切片/常量中使用。
- **与 Cordis 的对齐边界**：对齐「plugin 提供/依赖 service、作用域 effect 清理、配置 schema、一插件
  多服务」的语义，用 Rust 类型系统承载；不对齐字符串服务名、动态 loader/HMR、per-agent 动态
  Context、可选 inject 自动跳过（我们用 `missing_optional` + `Option`/`ctx.get` 显式降级）。
- **已落地**：`Runtime` 薄 facade、`HostServices` / `TurnContext` 分层（§2.41）、capability
  preset / inactive 行、纯策略行合并（`runtime-policy`）。**后续方向**：session/projection/tools
  薄壳下沉评估、桌面宿主对 Host 生命周期的采用；计划见 `docs/SERVICE-CONTRACT-PLAN.md` 批次三。

## 5. 工具

- `drust-tools` 只有 trait + registry：名字、描述、JSON Schema、`parallel_safe`、`requires_approval`。
- 具体工具在 `drust-tools-builtin`，共十六个：read_file / write_file / edit_file / list_dir / shell /
  shell_persistent / working_directory / skill / memory / jobs / todo_write / present /
  `ask_user_question`（由循环代答，见 2.16）/ `web_fetch` / `exit_plan_mode` / `goal`（后两个由循环代答，见 2.23、2.24）。
  `run_code` 是 `drust-ptc` 提供的可选工具，默认不注册（见 5.1）。
  委派工具（`subagent`/`team`，或异步的 `spawn_agent`/`wait_agent`/`list_agents`/`send_message`/`interrupt_agent`）
  由 `drust-team` 注册，不算内置，见 2.20。
  - `shell_persistent`：同一个命令解释器跨多次调用保持状态（`$x`、`cd`）。哨兵行读退出码，
    超时/进程死亡后自愈重建；**挂 OS 沙箱时直接拒绝**（持久 session 无法安全套沙箱），引导改用 `shell`。
  - `edit_file {path, old, new, replace_all?}`：只替换命中字节区间，所以 CRLF 原样保留；
    0 次命中、多次命中（未给 replace_all）都明确报错并回显行号上下文，绝不猜。
  - `skill` 读 `<cwd>/.drust/skills/<name>/SKILL.md`（回退 `<cwd>/skills/...`），只读不执行；
    `memory` 读写 `<cwd>/.drust/MEMORY.md`（append-only 追加，`parallel_safe = false`）。
  - `web_fetch`：只 GET、http/https、30s、重定向 ≤5、512 KiB 截断（`truncated`），HTML 去掉
    script/style/nav/header/footer/aside 并解 8 个常见实体；错误分类
    bad_url/http_error/timeout/too_large/unsupported_scheme。网络请求不经沙箱。
  - `jobs` 是**进程级**后台命令表（`OnceLock<Mutex<BTreeMap>>`）：start 立即返回 job id，
    output 可 `wait_ms` 轮询，kill 置取消标志后由持有 child 的任务 `child.kill()`；
    输出缓冲上限 256 KiB 且保留尾部。它不是事实来源——会话日志里只有 start/kill 的 tool.result。
- 工具返回 `ToolOutcome{content, is_error, effects}`，loop 把它写成 `tool.result` 事件；
  工具层永远不写日志。需要产生**状态事件**的工具（任务清单、交付物）不自己写盘，
  而是返回 `ToolEffect{kind, data}`，由 loop 在 `tool.result` 落盘之后追加对应事件：
  `todo.written` / `deliverable.presented`。这样"工具结果"与"状态变化"顺序固定、都可重放。

### 5.1 工具从哪来：三类工具行/插件，都写进同一张 `ToolHost`

工具不再经 headless 的 `build_tools` 或第二层工具 sub-kernel 装配：主 kernel 先挂 `presets::HostPlugin`
提供共享 `ToolHost`，然后按行/插件把工具注册进同一张表，`runtime-tools` 收口成 `ToolsService`
（共享宿主句柄），`runtime-agent` / `runtime-team` / `runtime-ptc` 在各自 apply 时取快照：

1. **工具行**（`kind = "tool"`，由 `drust_presets::build_tool_plugin` 构建）：`tool-fs` /
   `tool-agent` / `tool-shell` / `tool-web` / `tool-run-code`。组可单独禁用或缺省；`tool-run-code`
   默认 `enabled = false`，普通工具表仍是十六个工具。审批与沙箱声明随工具声明走，执行门禁在 loop。
2. **MCP**（`runtime-mcp` 行，`mcp` 开关 + `<data_dir>/mcp.toml` 存在）：`drust-mcp` 拉起 stdio 服务器、
   握手、`tools/list`，每个上游工具适配成 `mcp__<server>__<tool>`（名字超 64 字符截断）。`McpPlugin`
   在连接期收集工具，apply 时注册进 `ToolHost` 并提供 `McpService`；删行就没有 MCP 能力（无空宿主
   兜底）。宿主、状态尾巴与重连见 §2.31（`drust mcp status` / `restart <NAME>` 是进程外管理面，
   直接使用 `drust-mcp` 管理 API，不装配 runtime）。
3. **委派**（`config.subagents`，`runtime-team` 行）：`drust-team` 的 `TeamPlugin` 在注册子代理工具之前
   取当前表快照，所以子代理能用全部普通工具（含工具行与 MCP 工具），却永远拿不到 `subagent` / `team`——
   嵌套深度由宿主 `with_max_depth` 兜底。
   - `subagent {prompt, system?}`：一次一个子任务，返回最终文本；
   - `team {tasks:[{prompt,system?,model?}], max_concurrency?}`：一次多个子任务，`Semaphore` 限并发
     （默认 4，上限 8），结果按请求顺序返回；每个成功子任务返回三条 effect：
     `task.state` → `task.handoff` → `task.handoff.result`（先建 task，fold 才不会记 issue）。
   子代理**继承父的 sandbox 与审批策略**；父轮次取消时，子轮次由同一条 100ms 取消轮询停掉。
   子会话是 `origin=subagent` 的真实日志，但不进侧栏（`list_sessions` 过滤），只在 `task.*` 与检查器里出现。

`runtime-ptc` 开启时模型可见表换成只含 `run_code` 的 `PtcService` 表，程序内工具调用经 `PtcExecutor`
回到 `ToolHost` 快照并逐次走审批/沙箱；默认关闭。

工具只是"能做什么"的清单；谁能用、要不要确认、并发不安全全是 loop 的判断。

## 6. 里程碑

| 阶段 | 内容 | 验收 |
|---|---|---|
| M0 ✅ | core + session + tools + llm + agent + cli(headless)、run/resume | 真实模型两轮对话落盘（loopback llama.cpp），fold 一致，事件序与关联合规，`resume` 不重写历史 |
| M1 完成 | 续跑 ✅、trace/usage ✅、compaction ✅、自动标题 ✅、审批策略 ✅、用量汇总 ✅、会话搜索 ✅、MCP ✅、子代理 ✅、bundle 装配 ✅ | 长会话自动压缩；traces 只存 hash/计数；崩溃后 `drust run --resume` 续跑；`drust usage` / `drust search` 可查 |
| M2 完成 | Tauri 桌面 + 复用 dsh-ui-reference 组件 | 桌面端能流式显示、能取消（文本流也即时停）、能回放、能改名/删除/搜索会话、能看累计用量、能审批、能看任务面板 |
| M3 完成 | 架构对齐（投影注册表 ✅、执行器 seam ✅、离线评测 ✅、提示词装配 ✅、生命周期 ✅、task.* 事件链 ✅、skill/memory/jobs 工具 ✅、团队并行 ✅、稳定系统提示 ✅、工具结果剪枝 ✅、提问事件 ✅、edit_file ✅）、Windows 沙箱 ✅ | `drust eval` 可离线回放；沙箱拒绝时工具 fail-closed |
| M4 完成 | DSH 对齐 B1–B10：多 provider、插件化收尾（预设唯一接线）、插件契约、工具调用 veto、MCP 管理面、子代理进度、fork、web_fetch、工作区 diff、计划任务 | `cargo tree -p drust-headless` 只剩 core/agent/runtime；删 preset 行可降级运行；全部测试与桌面测试全绿；打包 exe 十一场景 CDP e2e 通过 |

## 7. 数据目录

```
~/.drust/            # 或 $DRUST_HOME；桌面包里是 dist/DeepRusting/data
  sessions/*.jsonl
  traces/<run_id>.jsonl
  usage/usage.jsonl
  settings.json        # 桌面端：baseUrl/model/apiKey/sandbox/planMode/asyncAgents…
  mcp.toml             # 可选：MCP server 清单与 startup = warn|fail
  plugins.toml         # 可选：用户层 bundle 补丁
  presets/<name>.toml  # 可选：用户预设，与内置层叠
  schedules.json       # 桌面端：计划任务
  schedule-fires.jsonl # 桌面端：到点执行记录，用于对账
```
与 Python 版的 `~/.dpro` 完全独立：schema 各自演化，不互读。

## 8. 桌面（Tauri）

- `apps/desktop` 是**独立 workspace**（空 `[workspace]` 表阻止被根 workspace 吸入），
  因此 `cargo test --workspace` 不会拖进 WebView2 的工具链。
- 前端是 `apps/desktop/ui/`：**Vite 8 + React 19 + TypeScript（strict）**，`npm run build`
  （`tsc -b && vite build`）产出 `ui/dist`，`frontendDist` 指向它并在编译期嵌入。
  `ui/src/bridge/*` 有两套实现——`file://` 下走 mock，Tauri 下走 `invoke` / `Channel`——
  组件里没有 `if (window.__TAURI__)` 分支。`ui/node_modules`、`ui/dist` 不入库。
- 只暴露二十个窄语义命令，全部是"会话/设置/窗口"级别的动作，没有一个能跑任意命令：
  | 命令 | 作用 |
  |---|---|
  | `settings_get` / `settings_set` | 读生效值 / 写 `settings.json` 并重建配置 |
  | `session_list` / `session_load` | 列表（标题由 fold 或 `derive_title` 推导）/ 单会话消息 |
  | `turn_submit`（带 `Channel<TurnEvent>`） | 跑一轮，边跑边推 |
  | `turn_abort` / `turn_status` | 置取消标志 / 查是否在跑 |
  | `session_rename` | **追加一条 `session.title` 事件**（header 不可变，改名也是事实） |
  | `session_delete` | 删 `sessions/<id>.jsonl`；锁文件还在就拒绝（"正在被写入"） |
  | `usage_summary` / `session_search` | 转发 `drust_telemetry::summarize` / `drust_headless::search_sessions` |
  | `schedule_list` / `schedule_create` / `schedule_toggle` / `schedule_delete` | 计划任务：列/建/启停/删（`<data>/schedules.json`，ticker 30s） |
  | `approval_decide` | 把窗口里的允许/拒绝交回正在等待的 `TauriApprover` |
  | `question_answer` | 把「需要你回答」的文本/选项/Esc 交回 `TauriAsker`（超时由 Rust 侧兜底） |
  | `window_control`（minimize / toggle-maximize / close） | 只动本窗口，不知道任何会话 |
  | `window_is_maximized` / `window_start_drag` | 查询最大化 / 拖动窗口（无边框窗口必需） |

  绝不暴露 `read_file` / `exec` 这类通用能力，否则一次 XSS 就等于任意命令执行。
  自绘窗口控件也走命令而不是前端的 `@tauri-apps/api`：页面只调用语义动作，
  能力在 Rust 侧一眼可审。
- **窗口是无边框 + 透明的**（`decorations:false`、`transparent:true`、`theme:"Dark"`）：
  `.app` 自己画 12px 圆角 + 1px 边框，圆角外透出桌面；最大化时
  `html.window-maximized` 去掉圆角。拖动靠顶栏上的 `data-tauri-drag-region`
  加 `window_start_drag`，双击顶栏空白处切换最大化，最小化/最大化/关闭三个按钮
  是自绘的（44px 宽，关闭悬停 `#e81123`）。
- 视觉语言参考 SglyBot：单色深色底（`#0a0b0d`）+ 灰阶层（surface 1/2/3）+
  1px 低对比边框，13px Inter、侧栏 204px、顶栏 48px、底部 30px 状态栏，
  大写 10px 的分区标签。`ui/src/styles/tokens.css` 是自建的 `--dr-*`
  调色板（不再有 DSH 的 264 条 `--dsw-alias-*`），浅色主题是同一个变量的镜像。
- 图标是单线 mark（A 变体）：圆环在右上留 26° 缺口，一条斜线从左下贯穿到右上，
  `icons/mark.svg` 是同几何的应用内 20px logo，`icons/icon.*` 是磁贴版
  （1024² 底 `#0E0F12`、圆角 22%），`build-icons.py` 一条命令重建全部尺寸
  （含 7 帧 ICO：16/24/32/48/64/128/256）。顶栏的 `#i-mark` 与它是同一份几何。
- 设置弹窗可编辑：API 地址 / 模型 / 系统提示词 / API Key（只回显"已配置/未配置"，不回填明文）/
  文件与命令权限（只读·工作区可写·完全访问）/ 执行命令前是否确认 / 异步委派 / 计划模式；
  底部是计划任务面板与累计用量。
  来自环境变量的字段带徽标，保存时**根本不发送**这些字段，所以不会把 env 值写进 `settings.json`。
- 停止按钮独立于发送按钮（运行中发送按钮变停止），Esc 同样触发 `turn_abort`；
  中止后对话里插一条中性的"已停止（用户中止本轮）"，状态回到 idle。
- 侧栏：行内改名（Enter 提交 / Esc 取消）、删除确认框、250ms 防抖搜索（结果高亮 `<mark>`，
  片段用 DOM text node 拼，已转义）；设置底部显示累计用量与最近 3 天小计。
- **字体只有一套阶梯**：`ui/src/styles/fonts.css` 用 `npm run fonts` 从
  `@fontsource-variable` 里只拷 latin 子集（Inter Variable 48KB + JetBrains Mono Variable
  40KB），CJK 落到系统 **Noto Sans SC** 且排在 `Microsoft YaHei UI` **之前**——之前
  YaHei 同时赢了拉丁和中文，数字尤其不统一。`base.css` 定义 `--dr-fs-micro` 9.5 到
  `--dr-fs-display` 19 的阶梯与 `--dr-ws-caps`/`--dr-ws-tight`，`app.css` 里所有
  `font-size` 都引用变量；`body` 开 `tabular-nums`，状态栏/检查器的计数因此对齐。
- **转写区按轮分组**（`ui/src/components/transcript/{Flow,Turn,Step}.tsx`）：`Flow` 以 user 块
  切轮（首个 user 之前的块作为 preamble 原样渲染），每轮一个 `.turn`，头部是可点击的
  `.turn-head`（「正在处理」/「已中止」/「已处理 N 步」+ `N 次工具` + 时长 + 输入/输出），
  默认展开、点一下折叠（关闭态 `.turn-body` 高度 0，chevron 转 -90°）。轮内每块一个
  `<li.step>`：左侧 22px 轨道放步号，正文按类型渲染——assistant 是 思考（默认收起，带秒数）
  → 工具卡（≥2 个时先一行「工具调用 ×N」）→ markdown → usage pills；独立 tool/system/
  compaction 块同样占一步；失败的工具步把步号点标红（`data-state="warn"`）。
  **默认展开是刻意的**：e2e 靠 `#flow` 的 `innerText` 判断一轮结束。
  浮动检查器出现时，转写列靠 `.app[data-inspector-visible='true'] .scroll{padding-right:316px}`
  + `.flow{width:auto;box-sizing:border-box}` 让出沟槽——只加 padding 不够，因为 `.flow` 是
  content-box + `width:100%`，会绕开 padding 继续压到卡片下面（踩过的真坑）。
- **输入区只放任务与目标**：composer 上方只有 `#taskPanel` 一块，消费 `todos` 与 `goal` 两个投影
  （待办三态 + 完成数；目标正文 + 状态/轮次），两样都空就整块 `hidden`。交付物与子代理不进这里——
  输入区保持是一个输入框，而不是仪表盘。
  composer 的 `<textarea>` 显式去掉 `:focus-visible` 的 2px 环（`.composer-input:focus{box-shadow:none}`），
  焦点反馈交给外层 `.composer:focus-within` 的边框；否则键入时输入框会多出一圈白框（真出现过）。
- **右侧浮动检查器**（`#inspector`）：`position:absolute` 的 300px 卡片，`top` 在顶栏之下、
  `right:12px`，`max-height` 预留 140px 给 composer，带 14px 模糊与 `--dr-shadow-pop`，所以
  **不占布局宽度**、不压窄对话（`#main` 仍是满宽）。顶栏 `#inspectorToggle` 与 Ctrl+J 折叠/展开，
  状态记在 `localStorage["dr.inspector"]`。可见性由内容决定：
  `open && (hasEnv || hasSession || hasJobs || hasSubagents)`，空会话时整块不出现。
  五节都是可折叠小节（`<button.inspector-heading>` + chevron + 右侧值 + 计数徽章，
  `data-open=false` 时 `.inspector-part{display:none}`，chevron 转 -90°）：环境（标题右侧就是 cwd，
  点击复制；正文模型/接口/数据目录/执行模式/界面）、会话（状态/id/消息/工具/上下文/待办）、
  子智能体（`projections.tasks` 每个 `task.state` 一行，点一行用 `session_load` 打开子会话）、
  工作区改动（`projections.workspace`：文件数 + 逐文件状态/增删行 + 合计）、
  后台任务（运行中带 spinner + 最近四条完成记录，失败标红）。全部数值来自内存 blocks/projections，
  不发额外 IPC。
- `frontendDist` 是**编译期嵌入**的：改完 `ui/src/**` 要先 `npm run build`，再 `cargo build`，
  否则窗口还是旧页面。
- `settings_get` 回报**生效值**而不是文件值：文件 → `DRUST_*` 环境变量 → 默认值，
  标了 `baseUrlFromEnv` / `modelFromEnv` 的字段由前端加「（环境变量）」后缀。
  只报文件值会让窗口显示 `deepseek-chat` 而实际跑的是 `DRUST_MODEL`，这是真出现过的 bug。
- 端到端验证只有一条可信路径：CDP。`e2e.mjs` 给应用设
  `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222`，
  用 `Runtime.evaluate` 填输入框并点发送，用 `Page.captureScreenshot` 留证，
  最后打印每一步的 title/model/status/token 与 JS 侧全部 error。
  合成键鼠（`SendKeys` / `SetCursorPos`）打不进 WebView2，别再试了。
- 截图留在 `apps/desktop/shots/`：e2e 十一场景（normal/approval/abort/rename/search/
  settings/usage/tasks/team/question）全部由 release 二进制采集；审批被拒、任务面板与子代理树也在其中。
- **草稿会话不是会话**：新建会话在前端只是个 `draft-<ms>` 占位对象（`bridge.js` 的
  `draftSession`），真正的 `session-<uuid>` 要等第一轮提交时由 Rust 侧建出来。
  所以 `send()` 必须把 draft 当作"没有会话"，给 `turn_submit` 传 `sessionId: null`，
  再 `session/adopt` 回来的 id。直接把 draft id 传下去会被 `SessionId::parse` 拒绝，
  现象是空会话列表下**第一轮就报** `invalid session id "draft-…"` ——这是真出现过的 bug。
- 分发形态：`dist/DeepRusting/` 里是 `drust-desktop.exe` + `DeepRusting.cmd`
  （把 `DRUST_HOME` 指到同目录 `data\`，整个文件夹可搬）+ `data/settings.json`。
  双击 cmd 而不是 exe，否则数据会写进 `%USERPROFILE%\.drust`。

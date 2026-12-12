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
本轮团队相关也已收口：`subagent` 继承父的 sandbox 与审批策略、父轮取消 100ms 内
停掉子轮、新增 `team {tasks[], max_concurrency?}` 并行派工（Semaphore，默认 4、上限 8，
每个子任务写 `task.state` → `task.handoff` → `task.handoff.result`），子会话是真实日志但
`list_sessions` 不再把它们列进侧栏；桌面端检查器与任务面板都有「子代理」一节，点一行
用 `session_load` 打开那个子会话（`e2e-team.png` / `e2e-team-child.png`）。

## 对齐 DSH 最新版（拍板后按序做）

详见 [`docs/ALIGNMENT-LATEST.md`](docs/ALIGNMENT-LATEST.md)。结论是「主干已对齐，只有一条架构欠账 + 五个功能缺口」。

### A1 `edit_file`：精确编辑 · 待做（P0）
现在只有 `write_file` 整文件覆盖。编码 agent 改一行要重写整篇，费 token 也容易改坏。
先做 `str_replace` 语义：`{path, old, new, replace_all?}`，`old` 必须唯一（0 次报 not found、多次报 ambiguous 并回显命中上下文），
成功后返回改动行与附近 3 行。够用后再考虑 Codex 式 patch。

### A2 `ask_user_question`：让 agent 问人 · 待做（P0）
DSH/Codex 都有；我们只有审批弹框，需求含糊时 agent 只能猜。
要加 `question.requested` / `question.answered` 事件（`fold` 出 pending questions）、桌面弹框、超时 fail-closed；
子代理不能直接问人，必须由父轮转问（与 DSH 一致）。

### A3 system prompt 去易变内容 · 待做（P0，性能）
`run.rs::default_system` 把 cwd 与「现在是 …」拼进系统提示，**每轮都变**，prefix cache 每轮全 miss。
改成：系统提示只留 persona / 工具约定 / AGENTS.md；cwd、时间、待办摘要作为每轮 user 消息前的 context 块注入。

### A4 工具结果剪枝 · 待做（P0，性能）
DSH 的 `tool-result-pruner`：阈值 8192 字符，head 4096 / tail 1024，只在压缩触发后、选区间前跑，原文留日志。
纯本地字符串操作，约 100 行，省 token 不丢事实。

### A5 运行时插件化 · 待做（P0，架构）
`drust-kernel` 的插件契约 / bundle / effect 都已就绪，但生产路径只有 presets 用它；
llm / session / tools / hooks / approval / sandbox / prompt / projections 全在 `run.rs::build_agent` 手写。
做法：新增 `drust-runtime` 装配层，把上面每样能力做成一个插件行（`LlmFactory`/`SessionStore`/`ToolHost`/
`HookSink`/`Approver`/`SandboxFactory`/`PromptAssembler`/projection 注册），headless 与桌面共用；
`presets/standard.toml` 变成真正的产品定义。硬边界不变（agent 不依赖 kernel）。

### A6 持久 shell · 待做（P1）
每次 `pwsh -Command` 都是新进程，`cd`/环境变量/venv 不保留。改成每会话一个长驻 pwsh + 哨兵行协议，
超时/取消重开；失败回退现有 one-shot。Windows 编码场景刚需。

### A7 子代理异步 + 控制 · 待做（P1）
现在 `subagent`/`team` 是同步 fork-join，父轮要等子代理跑完。DSH 是 spawn 立即返回名字，
父轮继续，用 `wait_agent`/`list_agents`/`send_message`/`interrupt_agent` 交互；这也是 N10 实时进度的前置。

### A8 权限预设 + 桌面默认沙箱 · 待做（P1，安全）
DSH 默认 `read-only`，我们桌面与 CLI 都默认 `danger-full-access`。
桌面设置里加「只读 / 可写 / 完全」三个预设（映射到已有 sandbox + approval 两旋钮），默认改为 `workspace-write`；
危险模式要显式选。

### 明确不抄（详见 docs/ALIGNMENT-LATEST.md 第 3 节）
cordis 隐式 fiber 树 · 整行覆盖 patch · 65 事件/surfaceOp · Typert/API gateway · profile/.env/HMR ·
SQLite/投影缓存/FTS · workflow · PTC `run_code` · Office 工具 · exec-host · 跨会话 query/control 工具。

## 运行时

### N1 成本永远是 0 · 待做
`usage.jsonl` 的 `cost_usd` 来自 provider 回报；本地 vLLM / llama.cpp 不报成本，
自建假 provider 也不报，于是「累计用量」永远显示 `$0.0000`。
要么按价目表算（provider + model → 每百万 token 单价），要么在 UI 上诚实标注
「未配置计价」。别用假数字填。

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
### N9 子代理的账不计入父会话 · 待做
`SubagentHost` 上的子 `AgentLoop` 没有接 telemetry hooks，所以子会话不写
`traces/` 与 `usage/usage.jsonl`，父会话的 `usage` 也不含子代理消耗的 token。
团队跑得越多，用量账本越少算。要么给子 loop 也装 hooks、把 run 记进同一本账
（需要 `usage.jsonl` 能区分 parent/child），要么在 `team` 的 tool.result 里附上
每个子任务的 usage 并让 UI 标出「不含子代理」——不能继续沉默地少算。

### N10 team 没有逐任务进度流 · 待做
父轮在 `team` 工具里并行跑子任务，UI 要等 tool.result 落盘后才会一次看到全部
子代理行；运行中的子代理不显示各自进度（只有父轮整体 running）。要做就得从
子 loop 的 hooks 里把 `text_delta` / `tool_call_started` 转发到父轮的 TurnEvent，
并给检查器行加实时状态；这会改 `TurnEvent` 的 schema，先拍板再做。

## 已定的技术债（不是待办，是纪律）

- `agent-core` 不许依赖 tauri / axum / clap；`ui/` 不许出现 Tailwind 类名。
- 日志是唯一事实：任何 UI 状态都必须是日志的纯函数投影，不许"另存一份"。
- 流式事件不是事实：进程崩了只留那条 `assistant.message`，重放不会再产生 delta。
- 合成键鼠打不进 WebView2，端到端只走 CDP（`apps/desktop/e2e.mjs`）。
- 取消是轮询出来的：provider 不出事件时也要能停（`CANCEL_POLL` = 100ms），
  但**已到达的文本要落盘**，空回复不写消息。

# AGENT.md — 在这个仓库里工作的规则

这份文件写给所有在本仓库改代码的 agent（人同样适用）。它只回答四件事：**这是什么、边界在哪、怎么验证、怎么提交**。
动手前按顺序读：本文件 → [ARCHITECTURE.md](ARCHITECTURE.md)（挑与你改动相关的小节）→ [TODOS.md](TODOS.md)（确认不是已否决的方案）→ [docs/ARCHITECTURE-DIRECTION.md](docs/ARCHITECTURE-DIRECTION.md)（当前产品方向与模块工作单；按 F → M → B → X 执行）。

## 1. 这是什么

DeepRusting Harness：用 Rust 写的、日志优先（log-first）的编码 agent。

- 一个会话 = 一个只追加的 JSONL 文件；这份日志是唯一事实。
- 界面、回放、续跑、评测、搜索都是日志的投影，不是第二份状态。
- 三种外壳共用一套内核：`drust` CLI（headless）、Tauri 桌面端、库（`drust-headless`）。
- 语义范本是同名的 Python 实现 deeppyro；工程结构范本是 DeepSeek Harness（一切能力皆插件、产品变体是配置补丁）。

## 2. 三条不变量（违反即回滚）

1. **日志是唯一事实**。先落盘（fsync）再走下一步；不重写历史、不改已写事件；续跑/回放只读日志。
2. **状态是纯函数投影**。`fold(header, events) -> SessionView` 不读时钟、不做 IO；同一份日志必须得到同一份视图。
3. **证据与事实分离**。正文只进会话日志；trace 里只有 hash、计数、时延；usage 账本只记 token 与成本。

这三条在代码里是硬约束，不是口号：日志写入只有 `SessionWriter` 一个入口；`fold` 里没有 `now()`；工具不写日志。

## 3. 仓库地图

```
drust-core          消息 / ID / 时间（无 IO、无 tokio）
drust-session       JSONL 读写、事件 schema、fold 投影、fork
drust-kernel        类型化 DI、插件 bundle 层叠、配置校验
drust-llm*          provider seam、三种 wire（openai / deepseek / anthropic）与候选注册 crate drust-llm-catalog
drust-tools*        工具 seam 与内置工具（fs / shell / 计划 / 目标 / web …）
drust-agent         turn 循环：预算、上下文计划、压缩、审批、veto、拦截链、起标题、目标
drust-runtime       运行时装配：把预设行装成 provider/tools/approval/sandbox/team/agent/goal/schedule/ptc/… 服务
drust-presets       bundle 预设（内置 TOML + 两层用户补丁 → 声明式行 + 工具行工厂；不自建 kernel）
drust-plugin-schema runtime 插件行配置 schema 的集中目录（插件与插件清单共用）
drust-headless      跑一轮 / 流式 / 续跑 / fork / 评测的公共入口
drust-cli           drust 可执行文件
apps/desktop        Tauri v2 桌面端（Rust 侧窄命令 + React 前端）
```

其余 crate：`drust-projection`（界面投影注册表）、`drust-prompt`（系统提示装配）、`drust-telemetry`（trace/usage/价目表）、
`drust-sandbox{,-windows}`（沙箱 seam 与实现）、`drust-mcp`（MCP 客户端与管理面）、`drust-team`（子代理与团队）、
`drust-workspace`（git 快照）、`drust-schedule`（计划任务的规则/持久化/触发编排，`runtime-schedule` 行提供服务）、
`drust-eval`（录制与离线回放）。

非 Rust 目录：`presets/`（内嵌 TOML）、`packaging/`（分发说明与启动脚本）、`scripts/`（打包）、`docs/`（仍然有效的设计文档）、`apps/desktop/shots/`（e2e 截图）。

依赖方向（编译器会替你把关，改结构时别绕开）：

```
core ← session ← kernel / llm / tools ← agent ← runtime / presets ← headless ← cli / desktop
```

## 4. 环境与常用命令

| 目的 | 命令 |
|---|---|
| 全量门禁 | `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --offline -- -D warnings`、`cargo test --workspace --offline` |
| 单个 crate | `cargo test -p drust-agent --offline`（先 `-p` 再参数） |
| 跑 CLI | `cargo run -p drust-cli -- --base-url http://127.0.0.1:8000/v1 --model <id> run "…"` |
| 桌面构建 | `cd apps/desktop && cargo build --offline`（独立 workspace，不在根 workspace 里） |
| 桌面测试 | `cd apps/desktop && cargo test --offline` |
| 前端 | `cd apps/desktop/ui && npm run build`（产物 `ui/dist`，Tauri 在编译期嵌入） |
| 打包 | `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1 -Version 0.1.0 -Offline` |
| 端到端 | 见 `apps/desktop/e2e.mjs` 与 README「桌面端」一节；必须用 CDP |

环境事实（会浪费你半小时的那种）：

- cargo 的普通输出在 **stderr**；PowerShell 里 `cargo … 2>&1 | …` 会把退出码变成 1。判断成败看输出内容，或 `cmd /c "cargo … > log 2>&1"` 后看 `%ERRORLEVEL%`。
- 多个 cargo 并发会抢 **target 锁**，出现 `Blocking waiting for file lock`；等或重试，不要因此判定代码坏了。
- 本机 cargo 的 HTTP/2 下载器会卡死：用 `--offline`；桌面首次构建先跑 `apps/desktop/prefetch-crates.ps1`。
- 仓库里**没有 git 子模块**；`apps/desktop` 是独立 workspace（空 `[workspace]` 表），不要把它并进根 workspace。

## 5. 设计边界（不可协商）

**B1 分层**：`drust-agent` 不得依赖 tauri / axum / clap；`drust-kernel` 不得依赖 agent / tools；`drust-core` 不依赖 tokio / reqwest。
验证方式：`cargo tree -p <crate> --depth 1`。

**B2 日志只追加**：任何写会话都必须走 `SessionWriter`（单写者 + 锁 + validate + fsync）。不补写历史、不修改已写行；新状态用新事件表达。

**B3 投影纯函数**：`fold` 与 `drust-projection` 不读时钟、不做 IO、不看环境变量。标题、待办、goal、workspace diff 都从事件推导。

**B4 流式事件不是事实**：`LlmEvent` / `TurnEvent` 只是传输；唯一能作为事实的是落盘事件。改流式不要顺手写日志，改日志不要指望流式重放。

**B5 新事件四件套**：`EventKind` 变体 + `name()` 字符串 + `correlation()` + `fold` 语义（真投影或显式 no-op），再加一条往返测试。事件载荷用 `#[serde(deny_unknown_fields)]`，可选字段带 `#[serde(default, skip_serializing_if)]`。

**B6 工具不写日志**：工具返回 `ToolOutcome` / `ToolEffect`，由 loop 统一写 `tool.result`、`todo.written`、`deliverable.presented`、`task.state`。

**B7 审批与 veto**：顺序是「写 tool.call → checkpoint → 审批（Allow/Deny/Ask）→ EventBus veto → 执行」。被拒的调用仍要写 `tool.result`（配对不变量），`error_code` 用 `approval_rejected` / `hook_denied`。

**B8 沙箱 fail-closed**：没有等价隔离设施的平台上，`PathGuardSandbox::run()` 一律拒绝；不许假装执行过。默认权限是 workspace-write，放宽必须显式。

**B9 能力走预设**：新增工具/provider/telemetry/投影的接线点只有预设文件（`presets/*.toml` + `<data-dir>/plugins.toml` 补丁）。不要在 runtime 装配/桌面里写 if 分支给某个能力开后门。行支持 `inactive = true` 停用、后层 `inactive = false` 重新启用（`BundleEntry.inactive: Option<bool>`）；非 standard 预设只继承 `CORE_RUNTIME_ROWS`（provider/tools/approval/sandbox/policy/prompt/session/telemetry/agent/projection），standard 自己写全 17 条 runtime 行，可选能力需在 selected 预设/用户层声明或停用。

**上下文策略行**：asker/compaction/prune/auto-title 合并为 `runtime-policy`（`PolicyPlugin`，一插件四服务）；行配置布尔开关 `asker`/`compaction`/`prune`/`auto_title`（缺省 true）单独停用能力。旧行 id（`runtime-asker` 等）由 `drust_presets::layers`/`normalize_legacy_layers` 与 `Runtime::assemble_with` 自动迁移成 `runtime-policy` 的开关（旧行 `inactive=true` → `false`，否则 `true`）；不要在新预设写旧行 id。

**B10 桌面是客户端**：UI 不做业务规则；Rust 侧只暴露窄语义命令（见 `apps/desktop/src/commands.rs`）。页面代码里不得出现 `if (window.__TAURI__)`，桥接差异只在 `ui/src/bridge/`。

**B11 不要引入**：cordis fiber / JS 插件运行时 / 整行覆盖 patch / Tailwind / shadcn / 运行时动态换 agent 循环 / 第二份会话状态。
生产默认只保留一套 agent 循环实现（`AgentLoop`）；`Agent` trait + `AgentFactory` 只允许在编译期/装配期由插件行选择另一实现，不做运行中热换。

**B12 隐私**：日志与 trace 不记 API key；`model.selected` 只记 kind 与 model；提交前扫 `C:\Users\`、用户名、`sk-`、`ghp_`、`AKIA`。

**B13 计价不猜**：成本来自 `drust-telemetry` 的价目表（`PriceTable` 内置表 + `--price-in/--price-out` 覆盖）。
表里没有的模型写 `priced = false`、`cost_usd = 0`，由汇总给出 `unpriced_runs`，界面写「未计价」——
不要按别的模型猜单价。子代理的账带 `parent_session_id`，不重复计进父会话。

**B14 瞬时数据不进日志**：流式 delta、子代理进度（`AgentProgress`）、工具执行中的实时耗时都只走
通道/广播；日志里只留开始/结束事实。子代理进度容量 128，落后就报 lagged，不阻塞子代理。

**B15 宿主决定调度**：定时任务只在桌面端有宿主（30 s ticker + `schedules.json`），headless/CLI
跑完即退，不假装有守护进程。触发时开新会话（`origin = schedule`）并写首事件 `schedule.fired`；
先持久化再触发，停机期间错过多次只补一次。

**B16 fork 只读源**：分叉点必须是完整 turn 的边界（`seq` 指向该轮最后一条事件）；新会话复制 header
与 `events[..=at]`（保留原 seq/ts、`fork_at` 指明来源），源会话只追加一条 `session.forked`，
绝不删源、不改源。

**B17 MCP 是装配期快照**：`mcp.toml` 在 build 时连接并注册工具，改配置下一轮生效；进程内不增删工具。
启动失败按 `startup = warn|fail` 处理，stderr 只留 8 KiB 尾部进 status，不写日志。

**B18 计划模式是循环的门**：plan 模式下 `write_file` / `edit_file` / `shell` / `shell_persistent` / `jobs`
与 memory 的写操作在 loop 里直接被拒（`error_code = plan_mode_read_only`），不靠提示词自觉；
模型只能调 `exit_plan_mode`（effect 写 `plan.mode = execute`）开门。目标同理：`goal` 工具由循环代答
（`resolve_goal`），不会真的执行。

**B19 PTC 不内嵌 JS**：`--ptc` 只把工具表换成 `run_code`、执行器换成 `PtcExecutor`（node 子进程，逐行
JSON 回灌宿主注册表），审批与沙箱仍逐次生效；不把 JS 运行时嵌进进程，也不让 `run_code` 绕过 `Registry`、
`ApprovalPolicy` 或 `Sandbox`。默认关。

**B20 插件页只写用户层**：设置里的插件编辑只写 `<data>/plugins.toml`（同 id `merge_patch`，未改的行不写），
内置 `presets/*.toml` 不在运行时被改；保存后下一轮重建 runtime 才生效。不要为了「立刻生效」在装配期
热替换工具表——`Kernel::reload` 只替换目标插件的服务，依赖方手里的旧 `Arc` 不会被改写。

**B21 存储后端不影响日志语义**：`SessionWriter` 的 `Backing` 只有文件与内存两种，两者共用同一套行解析与
锁语义；`MemorySessionStore` 用于测试与嵌入，不是「云后端」。加真后端前先定租约、同步与冲突合并，
不要在 writer 里塞分支。

**B22 多会话不是多引擎**：窗口里每个会话各有一个 `SessionSlot`（自己的取消令牌、提交时冻结的配置、
独立的 writer），但引擎仍是「一轮一份 runtime」；不要把状态再收回进程级单例。同一会话严格串行（CAS），
不同会话可并行，上限 4 且到上限直接拒绝不排队。审批/提问按 `(session, id)` 路由，落盘的仍是各自会话的
JSONL——多会话不引入任何新日志格式。

**B23 事件主路径是全局 `turn-event`**：桌面把每条 turn 事件同时写进提交它的 `Channel` 和全局事件
（payload `{sessionId, event}`），两条路径共用 `TurnEventEnvelope`，JSON 必须一致。UI 只消费全局事件，
否则后台会话不可见、同一条事件会被写两次。

**B24 三种扩展机制分清**：`RunHooks` 只观察（流式/进度/用量/遥测，不改行为）；`EventBus` 是广播与
既有 veto 通道（审批之后、执行之前，否决写 `hook.denied`）；循环内拦截链（`drust_agent::Interceptor`，
固定点 `pre_step`/`before_request`/`tool_pre`/`tool_post`）是唯一能改循环行为的机制：按依赖稳定排序、
串行、`Decision::Deny` 短路、错误/panic 显式转拒绝、每轮开头不可变快照。修改/拒绝必须落
`interceptor.applied`/`interceptor.denied`（只记字段名/决策码/原因摘要，不记值、prompt 或完整敏感
输出），直通不写事件；`tool_pre` 在写 `tool.call`/checkpoint 之前且先于审批与 veto（B7 顺序不变），
`tool_post` 只覆盖执行器实际执行过的调用；子代理继承父会话同一份注册表。

**B25 服务契约按类型，不按行 id**：预设行 id 只用于配置 / `plugins.toml` / `before` / `after`
（字符串）；插件间能力依赖只用 `ServiceKey { name, TypeId }`：提供方在 `Plugin::provides` 声明，
消费方在 `requires`/`optional_requires` 引用同一 `ServiceKey` 常量（runtime 服务在
`drust-runtime::services`，`ToolHost` 在 `drust-presets`），内核按 `TypeId` 解析并提供排序。
plugin id 不再作为依赖匹配键；同一 `TypeId` 被两个插件声明提供报 `DuplicateService`；硬依赖缺失报
`UnknownRequirement`（带服务名）；可选缺失仍记 `missing_optional` 且插件照常 apply/自行降级。
构建期强制契约：`ctx.provide` 只接受 `provides()` 声明过的服务，重复/覆盖 owner 被拒绝；apply 后实际
注册集合必须与声明一致（`ProvidesMismatch`）；构建成功后服务表 seal，晚到写入报 `ServiceTableSealed`。
raw/any 通道退出核心服务表，`Kernel::services()` 不再公开；`Services` 只保留类型化通道。
构建失败统一规则：工厂构造/apply/契约校验失败都使用 `critical` / `fail_fast` 并进入 `BuildReport`
（`failed: [{id, stage, error}]`、`inactive`）；非关键失败 `fail_fast(false)` 可继续且回滚半成品，
关键行或 `fail_fast(true)` 中止。新增行级失败阶段必须复用 `FailureStage`，不要另造绕过报告的路径。
一个插件可提供多个服务；`HostPlugin` 提供 `ToolHost`，工具行与 `runtime-tools`/`runtime-mcp` 依赖它。
`Kernel::plugin_contracts()`/`Runtime::plugin_contracts()` 是只读诊断，`Runtime::service::<T>()` 是
宿主按类型取服务的入口，`Runtime::require::<T>(service, row)` 对必需服务报 `MissingService`；
`Runtime` 只持有 kernel 与 writer（专用服务字段已移除）。`runtime-provider` 拥有 provider 解析与构造，提供
`LlmService`+`ModelInfoService`；`runtime-session` 在 `apply` 选 store（`RuntimeConfig.session_store`
注入 > 行 `backend = fs|memory` > fs）、打开会话并提供 `SessionService`+`SessionHandle`；模型/会话消费方
在 `apply` 读取服务而不是宿主预填 `RuntimeConfig`。`BuildEnv` 只带 `config` 与 provider 候选表。
会话打开失败通过 `KernelError::Apply` 携带原始 `RuntimeError`（runtime 还原 `UnknownSession`/
`InvalidSessionId`/`Session`）；缺 provider/session 行由结构预检保留 `MissingService` 语义。
长期宿主资源与每轮状态分在 `HostServices` / `TurnContext`（`crates/drust-runtime/src/host.rs`）；
宿主用 `Host::build`/`Host::turn` 复用 provider+`ModelInfoService`、session store、MCP、调度、拦截器、
asker、subagent hooks，轮级能力每轮重建。`RuntimeConfig.model_info` 与 `mcp_service` 是复用注入缝；
headless 通过 `SessionHost` 持有并跨轮复用 Host（单轮 API 是临时包装）；桌面宿主尚未接入
（在途改动暂不触碰）。需要长期复用/换资源时重建 Host/`SessionHost`。
禁止字符串服务注入、按 plugin id 依赖或复刻动态 loader/HMR。
## 6. 代码规范

**语言**：注释、文档、提交说明用中文；标识符、协议名、crate 名、事件名保持英文（`fold`、`turn`、`tool.call` 不译）。

**注释规则**（本仓库的硬要求）：

- 每个 `.rs` 文件顶部有 `//!`：3–6 行，写清「这个文件负责什么 / 不负责什么 / 关键不变量」。
- 公共项（struct/enum/trait/fn/字段）有 `///` 一句话中文说明；有错误、panic 或副作用时补 `# Errors` / `# Panics` / `# Invariants`。
- 私有逻辑用 `//` 解释**为什么**，不解释**做了什么**；复杂分支、魔法常量、跨调用约定前必须有一行。
- 不写 `// 返回结果`、`// 循环` 这类噪声；不逐行翻译代码。
- 注释不得承诺代码没做的事；不确定就写高层事实，别编细节。
- 文档注释里不要放 ``` 代码块（会被当 doctest 跑）；用行内 `code`。
- 测试文件：文件头 `//!` + 每组测试一行意图；不要逐行注释断言。
- UI（TS/TSX/CSS）：文件头 `/** … */`；导出组件/hook 写中文 JSDoc；CSS 按分节加注释。

**代码**：

- 错误用 `thiserror`；生产路径没有 `unwrap` / `expect`，panic 必须在 `# Panics` 里写明。
- 时间一律毫秒 `i64`（`now_ms`）；日期只用 UTC，本地化在展示层做。
- ID 类型都不是 `Copy`；从 `&Event` 取 `turn_id` 用 `.clone()` 或 `.cloned().flatten()`。
- 单文件 > 800 行、单函数 > 60 行，考虑拆分。
- 并发工具批次的顺序必须确定（BTreeMap / 稳定排序），测试不许依赖偶然顺序。

## 7. 常见改动清单

**加一个工具**：`drust-tools-builtin/src/<name>.rs` 实现 `Tool`（name/description/schema/requires_approval/call）→ 若不是新组，挂到 `drust-presets/src/tools.rs` 的对应工具行（`tool-fs`/`tool-shell`/`tool-agent`/`tool-web` 等）→ 需要副作用就返回 `with_effect` → 预设行可单独禁用该组 → 测试（成功 + 参数错 + 沙箱/审批路径）。工具行在主 kernel 的共享 `ToolHost` 上注册，不经 `builtin_registry` 回退。

**加一个事件**：`event.rs` 载荷 + 变体 + `name()` + `correlation()` → `fold` 分支（投影或显式 no-op）→ `SessionState` 字段 → `drust-projection` 需要就给投影 → 往返测试。

**加一个投影**：`drust-projection/src/builtin.rs` 实现 `Projection` → `register` 里注册 → `keys()` 断言与 `lib.rs` 文档同步 → 桌面 `ui/src/lib/projections.ts` 解析 → 测试。

**加一个 CLI 参数**：`drust-cli/src/main.rs` 全局或子命令 → 写进 `HeadlessConfig` → `config.rs` 的 `from_env`/`Debug` 同步 → `--help` 可发现性测试。

**加一个桌面命令**：`commands.rs` 窄语义命令 + `lib.rs` 的 `generate_handler!` + `ui/src/bridge/{tauri,mock}.ts` 两套实现 + e2e 场景。

**加一个 provider**：新 crate 实现 `LlmProvider` + `ProviderFactory`（kind/元数据/`config_schema`）→ 在 `drust-llm-catalog` 注册候选（新 provider = 新 crate + 候选注册 + 可选预设行，不改 runtime/headless）→ `--provider` 或预设行 kind → `model.selected` 只记 kind/model → 离线 wire 测试（SSE 分片、tool_calls、usage）。

**加一个 runtime 服务/插件**：`drust-runtime/src/factory.rs` 注册 `RuntimeFactory`（行配置 `deny_unknown_fields`；`BuildEnv` 只有 `config` 与 `providers`，需要 provider/模型/会话信息时在 `apply` 读 `LlmService`/`ModelInfoService`/`SessionService`/`SessionHandle` 服务，不要往 `BuildEnv` 加预构造字段）→ 在 `drust-plugin-schema` 登记该行 schema 并让插件 `schema()` 返回它 → 在 `drust-runtime::services` 定义该服务的 `ServiceKey` 常量（或复用已有的）→ 插件 `provides()` 返回它，`apply` 里用 `ctx.provide::<T>` 注册真实值 → 消费者在 `requires`/`optional_requires` 引用该 `ServiceKey`（不要写 `runtime-*` plugin id / 字符串名）→ 预设文件加 `kind = "runtime"` 行 → 补契约测试（`runtime/tests/contracts.rs`）与降级行为测试（删掉非 critical 行仍能跑/明确报缺）。runtime 行缺 schema 会在装配期被 `MissingSchema` 拒绝；`Runtime::plugin_contracts()` 会显示该行的契约。装配期失败需要保留结构化错误时用 `KernelError::Apply` 携带原始错误（同 id 的 Apply 会被 kernel 保留），`Runtime` 按 `RuntimeError` 还原。

**改循环行为**：实现 `drust_agent::Interceptor` 注册进 `InterceptorRegistry`（`RuntimeConfig::with_interceptors` 或 `runtime-interceptors` 行提供的服务）；不要用 `RunHooks`/`EventBus` 改状态，也不要往循环里加 if 分支。

**加一个 crate**：根 `Cargo.toml` 的 `members` 自动包含 `crates/*`；`Cargo.toml` 用 workspace 依赖；不要引入重复功能。

## 8. 测试规范

- 单元测试就近放 `#[cfg(test)]`；跨模块行为放 `crates/<crate>/tests/`。
- 不联网：HTTP 用 `tokio::net::TcpListener` 起假 provider（见 `drust-headless/tests/run.rs`），桌面 e2e 用 `apps/desktop/fake-provider.mjs`。
- 断言日志，不只断言返回值：事件顺序、seq 连续、`fold` 后的消息、`view.issues` 为空。
- 取消、审批、沙箱、压缩、续跑、fork 这些路径都要有「拒绝/失败」的测试，不只是 happy path。
- 桌面改动：`cd apps/desktop && cargo test --offline` + `npm run build`；UI 行为用 e2e 的 CDP 场景验证（合成键鼠打不进 WebView2，别试）。

## 9. 提交、发布与隐私

- 一任务一提交；信息格式 `type(scope): 一句话`（`feat(runtime): …`、`fix(desktop): …`、`docs(agent): …`）。
- 提交前必须：`fmt` / `clippy -D warnings` / `test --workspace` 全绿；改了桌面再加 `cargo build --offline` 与 `npm run build`。
- 推送必须走代理（直连常 `Recv failure`）：

  ```powershell
  git -c http.proxy=http://127.0.0.1:7890 -c https.proxy=http://127.0.0.1:7890 `
      -c http.version=HTTP/1.1 -c http.postBuffer=524288000 push origin main
  ```

- 发布：`scripts/package.ps1` 产出 `dist/DeepRusting/` 与 zip；`target/`、`dist/`、`node_modules/`、`ui/dist/`、会话数据一律不入库。
- 提交者身份固定为本仓库 local config（`AckerM-github` + noreply 邮箱），不要改全局 git 配置。

## 10. 禁止清单

- 不许改已落盘的历史事件、不许在 `fold` 里补写状态。
- 不许把流式事件当事实、不许让 UI 自己算业务状态（算在投影里）。
- 不许在 agent/kernel 层依赖桌面或 CLI 的 crate。
- 不许在 `fold` / 投影 / 工具里读时钟（需要时间就写进事件）。
- 不许把 API key、绝对用户路径、完整 prompt 写进 trace 或日志。
- 不许为了过测试放宽断言、跳过测试或引入 `#[ignore]`。
- 不许提交 `target/`、`dist/`、`*.log`、`.desktop-data/`、真实会话数据。

## 11. 已知陷阱

- **无边框窗口**：`tauri.conf.json` 的 `decorations:false` + `transparent:true`；拖动/最大化/关闭走自绘按钮与 `window_control`。改窗口配置要同时看 `capabilities/default.json`。
- **前端嵌入**：改 `apps/desktop/ui/src/**` 后必须 `npm run build` 再编 Rust，否则窗口还是旧页面。
- **图标**：Windows 构建必须有 `apps/desktop/icons/icon.ico`（tauri-build 生成资源）。
- **CDP**：设 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222`，端口占用会拿不到 page target；跑完记得杀进程。
- **UTF-8/BOM**：`settings.json` 必须无 BOM；PowerShell 5.1 读无 BOM 中文脚本会乱码，脚本里用 `Get-ChildItem` 取文件而不是内联中文。
- **桌面沙箱**：Tauri 进程内 `windows` crate 的 Job Object 与受限 token 要按 `drust-sandbox-windows` 的既有顺序创建，别在 UI 线程做阻塞调用。

- **release 与 dist 是两份文件**：`cargo build --release` 只更新 `target/release`；分发用 `scripts/package.ps1`（复制 exe、重打 zip）。改完 UI 必须先 `npm run build` 再编 Rust。
- **e2e 场景是十一个**：`normal/approval/abort/rename/search/settings/usage/tasks/team/question/workspace`；`delete` 要显式加。改 UI 选择器时同步改 `apps/desktop/e2e.mjs`，否则端到端会静默漏测。

## 12. 文档维护

- 行为变了就同时改：`README.md`（用法）、`ARCHITECTURE.md`（设计）、`TODOS.md`（未做/已否决）；三份都在仓库根。
- `docs/` 只放仍然有效的设计材料；完成的工作单、一次性的对齐快照不要留，结论并进 `ARCHITECTURE.md`。
- 新增 crate / 工具 / 事件 / 投影时，更新本文件的「仓库地图」与相关清单。
- 文档用中文；代码里的专有名词保留英文原文。常用四份：`README.md`（用法）、`ARCHITECTURE.md`（设计）、`TODOS.md`（未做/已否决）、`AGENT.md`（本文件）；对齐 DSH 的取舍只写在 `docs/DSH-ALIGNMENT.md`。

---

最后一条：**不确定就停下来问，不要猜**。猜错的代码比没写的代码贵。

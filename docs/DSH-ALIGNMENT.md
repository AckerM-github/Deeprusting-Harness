# 与 DeepSeek Harness（DSH）的对齐：判断、取舍与落地

这份文档记录「为什么我们的架构长这样」中来自 DSH 的部分。它不是对齐进度表（进度在 [TODOS.md](../TODOS.md)），
而是**取舍结论**：哪些抄了、哪些刻意不抄、每条的触发条件是什么。

判断标准只有四条：

1. 用户可见收益；
2. 是否与「Rust 原生 + 单进程桌面」冲突；
3. 是否在为「多前端 / 多租户 / 运行时热装插件」付账（我们暂时不需要）；
4. 以后再加会不会返工。

## 1. 一句话结论

主干已对齐：日志即事实、`fold` 纯函数、投影注册表、执行器 seam、沙箱三档、审批 fail-closed、
`ToolEffect`、子代理继承沙箱/审批、jobs、skill/memory、usage/trace、离线评测、运行时插件化
（批次三后 17 条 active runtime 行 + 工具行，全部带 schema）、类型化服务契约（`ServiceKey`/`TypeId`）、
Agent 循环编译期可替换、循环内类型化拦截链。

四项领先：预算（步数/token/时长/成本）、幂等键 + 崩溃续跑、usage 账本与 `drust usage`、模型侧 `team` 工具。

## 2. 抄了的部分（以及落在哪）

| 机制 | 落点 | 说明 |
|---|---|---|
| 日志即事实、单一写入口 | `drust-session::writer` | 单写者 + 锁 + validate + fsync；不重写历史 |
| `fold` 纯函数投影 | `drust-session::fold` | 不读时钟、不做 IO；同一日志同一视图 |
| 投影注册表 | `drust-projection` | 10 个内置投影，UI 拿整值快照 |
| 插件契约 + bundle 层叠 | `drust-kernel` | `id/requires/optional_requires/provides/schema/apply`；TOML merge_patch 分层 |
| 类型化服务契约 | `drust-kernel::service` + `drust-runtime::services` | 依赖按 `ServiceKey { name, TypeId }` 解析；行 id 只做配置/排序提示；plugin 不再按 id 依赖 |
| 显式生命周期 | `drust-kernel::ctx::Scope` | 登记式 `effect` + 逆序 `dispose`，比 fiber 树可测 |
| 运行时装配即插件 | `drust-runtime` + `drust-presets` + `drust-plugin-schema` | 预设文件是唯一接线处；17 条 active runtime 行（四个上下文策略合并为 `runtime-policy`），工具行与能力行同挂主 kernel，所有行有 schema |
| provider/session 所有权 | `runtime-provider` / `runtime-session` + `ModelInfoService`/`SessionHandle` | provider 解析构造由插件工厂拥有，session store/open 由插件 apply 拥有；`BuildEnv` 只剩 config+providers；会话后端 `fs|memory` 行配置 + `session_store` 注入 |
| provider 候选插件化 | `drust-llm-catalog` + `drust-llm-*` | runtime 不再硬编码厂商列表；新 provider = 新 crate + 候选注册 + 行 |
| 循环本身是插件 | `drust-agent::agent` + `runtime-agent` | 生产唯一 `AgentLoop` 实现；`Agent` trait / `AgentFactory` 支持装配期替换 |
| 循环内拦截链 | `drust-agent::interceptor` + `runtime-interceptors` | 固定点 pre_step/before_request/tool_pre/tool_post；有序、可拒绝、快照化、审计事件 |
| 执行器 seam | `drust-agent::executor` | 分批/并行/超时/截断在 executor，loop 只是状态机 |
| 工具效应 | `drust-tools::ToolEffect` | 工具不写日志，由 loop 写 `todo.written` 等 |
| 审批 fail-closed | `drust-agent::approval` | 无 UI 时拒绝；超时 `unavailable` |
| 工具结果剪枝 | `drust-agent::prune_tool_results` | 8192 / 4096 / 1024，只改请求不改日志 |
| 稳定系统提示 | `drust-prompt` | 易变内容（cwd/时间/待办）作为每轮 runtime context，保住 prefix cache |
| 子代理与团队 | `drust-team` | 同进程、独立会话、深度上限、继承沙箱/审批、进度广播 |
| 工作区 diff | `drust-workspace` | 每轮前后 git 快照 → `workspace.changed` |
| MCP 管理面 | `drust-mcp` + `drust mcp status/restart` | host 常驻、状态可查、下一轮生效 |

## 3. 刻意不抄的部分（写清原因，免得下次再讨论）

- **cordis 的隐式 fiber 树**：Rust 里显式 `Scope` + `Drop` 更可控、更好测。
- **Cordis 的字符串服务名 inject / 动态服务容器**：我们用类型化 `ServiceKey` + 编译期服务表；
  可读名字只用于诊断/报告，不参与依赖匹配。
- **整行覆盖的 patch 语义**：merge_patch 能局部改配置，是优势不是妥协。
- **65+ 种事件 + `surfaceOp` 区间替换**：事件是事实层，够用就好；我们 40 种覆盖全部现值投影。
- **Typert 双端 RPC / API gateway / remoteAccess**：单进程桌面用 Tauri `Channel` 已是最短路径；
  将来做 Web 端时另立 HTTP 层，不要现在背双端 RPC。
- **profile / .env 分层 / HMR / 插件市场**：为「一个安装跑很多配置」付的账；我们一个用户一个桌面。
- **SQLite 持久化 / 投影缓存 / FTS5**：先测量再优化，第二后端出现前不抽象。
- **PTC `run_code`（内嵌 JS 运行时）/ workflow / Office / exec-host**：要么重复，要么形态不符。
- **跨会话查询/控制工具**：人用 CLI `drust search` 即可；给模型开跨会话读是隐私面。
- **team 任务板（CAS + DAG）**：单用户桌面，编排收益小于复杂度。

## 4. 两轮对齐的落地记录

### 4.1 A1–A8（功能与装配，已完成）

| 项 | 落点 | 验收 |
|---|---|---|
| A1 `edit_file` | `drust-tools-builtin/src/fs.rs` | 唯一匹配；0/多次命中报错并回显行号；CRLF 原样 |
| A2 `ask_user_question` | `question.requested/answered` + `questions` 投影 + 桌面弹框 | `drust-agent/tests/question.rs`、e2e `question` |
| A3 稳定系统提示 | `drust_prompt::render_runtime_context` | 系统提示逐字节稳定 |
| A4 工具结果剪枝 | `drust_agent::prune_tool_results` | 压缩触发后、选区间前运行 |
| A5 运行时插件化 | `drust-runtime` + `drust-presets` | `tests/assemble.rs` |
| A6 持久 shell | `drust-tools-builtin/src/persistent_shell.rs` | 哨兵行、超时重建、沙箱下拒绝 |
| A7 异步委派 | `drust-team/src/runtime.rs` | `tests/async_team.rs`、e2e `tools=19` |
| A8 权限默认 | 桌面默认 `workspace-write` | e2e 全场景 |

### 4.2 B1–B10（对齐工作单，已完成）

工作单原文已删除（任务全部关闭），结论保留在这里：

| 任务 | 落点 |
|---|---|
| B1 多 provider 注册表 | `drust-llm-deepseek`、`drust-llm-anthropic`、`ProviderRegistry`、`--provider` |
| B2 插件化收尾 | 预设文件是唯一接线处；headless 只剩 turn driver |
| B3 插件契约 | 可选依赖、能力声明、自研 JSON-Schema 子集校验、`build_report()` |
| B4 事件总线 | 工具调用 veto（审批之后、执行之前），`hook.denied` |
| B5 MCP 管理面 | `McpHost` 常驻、`startup=warn|fail`、`drust mcp status/restart` |
| B6 子代理进度 | `AgentProgress` 广播 + `TurnEvent::SubagentProgress` + `list_agents progress=` |
| B7 fork | `fork_at` + `session.forked` + `drust fork` |
| B8 `web_fetch` | 只 GET、30s、重定向 ≤5、512 KiB 截断、HTML 去噪 |
| B9 工作区 diff | `drust-workspace` + `workspace.changed` + 桌面卡片 |
| B10 计划任务 | 桌面 ticker + `origin=schedule` + `schedule.fired` |

+### 4.3 审查修复（REVIEW-B1-B10）

B1–B10 提交后做了一轮独立复核（`docs/REVIEW-B1-B10.md`），结论是「代码与测试在，但若干验收点在真实路径上没接上」。已补齐的部分与落点：

| 缺口 | 修法 | 证据 |
|---|---|---|
| 事件总线无人接线 | `RuntimeConfig.event_bus` → 父 agent 与子 agent；`PolicyHook` 示例；veto 在审批后执行前 | `drust-agent/tests/resume.rs`、`drust-headless/tests/run.rs` |
| 配置校验默认关 | `Builder` 默认 `validate_config(true)`，错误带 JSON Pointer + 预设文件行号；`mount_critical` 按行决定中止/跳过 | `drust-kernel/tests/contract.rs`、`drust-presets/tests/inventory.rs` |
| 桌面看不到 diff | `WorkspaceDiffCard` + `workspace_diff(path)`；tracker 并发读管道修死锁；根取会话 cwd | `apps/desktop` 22 tests、e2e |
| 三家 provider 实为两家 | `OpenAiFactory` 注册；`runtime-provider` 行可改模型/地址/凭据 | `drust-llm-openai/src/factory.rs`、`drust-runtime/tests/layers.rs` |
| `mcp.server` 无生产者 | `McpHost` 状态迁移广播 → runtime 装配期写事件 | `drust-mcp/tests/mcp_server_events.rs` |
| 子代理进度第二轮丢 | 缓存命中时 `set_progress_bus(bus)`；`Lagged` 独立事件；`run --stream` | `drust-team/tests/progress_bus.rs`、`drust-cli/tests/cli.rs` |
| 定时任务不可注入 | `Clock` + `start_with(interval)`；`schedule_update/cancel`；事件同步 | `apps/desktop` 17 tests |

### 4.4 插件对齐工作单（P1–P14 已完成）

一次性工作单已按 AGENT.md §12 删除，结论并进 `ARCHITECTURE.md` §2.18 / §2.38 / §4.1 / §5.1：

| 任务 | 落点 | 验收要点 |
|---|---|---|
| P1 runtime-agent 插件 | `runtime-agent` 行 + `AgentService`；headless 删 `build_agent` | `runtime/tests/layers.rs` 装配与降级测试 |
| P2 Agent trait | `drust-agent::agent`（`Agent`/`AgentFactory`/`AgentSpec`）；team/eval 经工厂 | 第二实现替换测试 `runtime/tests/agent.rs` |
| P3 策略拆分 | approval/sandbox/asker/compaction/prune/auto-title 六行/服务 | `runtime/tests/services.rs`、删行降级测试 |
| P4 工具合流主 kernel | 工具行注册进 `ToolHost`；preset 不再自建 kernel；移除 `builtin_registry` 回退 | `runtime/tests/layers.rs`、`presets` 声明式测试 |
| P5 provider 插件化 | `drust-llm-catalog` 候选注册 + 工厂元数据/schema | `runtime/tests/providers.rs` |
| P6 team 服务 | `TeamService` + `runtime-team`；移除进程级缓存 | 多 runtime 隔离与委派测试 |
| P7 PTC 插件化 | `PtcService`/`runtime-ptc`/`CodeRunner` 后端/`tool-run-code` 行；默认关 | `runtime/tests/ptc.rs` |
| P8 workspace 服务 | `WorkspaceService` + `runtime-workspace` | `runtime/tests/workspace.rs` |
| P9 goal 服务 | `GoalService` + `runtime-goal`；headless 不内建 goal 循环 | `runtime/tests/layers.rs` goal 测试 |
| P10 schedule 服务 | `drust-schedule` + `ScheduleService`/`runtime-schedule`；桌面仅 ticker/宿主适配 | `drust-schedule/tests`、桌面 schedule 测试 |
| P11 MCP host 化 | `McpService` + `runtime-mcp` 拥有连接与工具注册；无空兜底 | `runtime/tests/layers.rs` MCP 测试、B17 测试 |
| P12 schema/配置收口 | `drust-plugin-schema` 集中 schema；`MissingSchema`；inventory 列全部行 | `runtime/tests/schema.rs`、`presets/tests/inventory.rs` |
| P13 宿主瘦身/文档 | eval 经预设工具行；清理 legacy 装配与文档 | 本文件 + `ARCHITECTURE.md` + `AGENT.md` |
| P14 循环内拦截链 | `drust-agent::interceptor` + `InterceptorService`/`runtime-interceptors` | `drust-agent/tests/interceptors.rs`、`runtime/tests/interceptors.rs`、`interceptor.*` 事件 |

### 4.5 服务契约批次一（ServiceKey，已实施）

按 `docs/SERVICE-CONTRACT-PLAN.md` 完成第一批（后续 provider/session 所有权、HostServices/TurnContext、
capability preset 仍待设计）：

- kernel：`ServiceKey { name, TypeId }`（MSRV 1.85 用 `fn() -> TypeId` 常量构造）、
  `Plugin` 的 `provides`/`requires`/`optional_requires` 改为 `&'static [ServiceKey]`，
  `DuplicateService`、`UnknownRequirement` 服务名文本、`PluginContract`/`plugin_contracts()`；
- runtime/presets：20 条 runtime 行与 5 个工具行迁移到 `drust-runtime::services` 常量；
  `HostPlugin` 提供 `ToolHost`，工具行/runtime-tools/runtime-mcp 依赖它；
- 宿主：`Runtime::plugin_contracts()` 与 `Runtime::service::<T>() -> Option<Arc<T>>`；
  （批次三继续收缩：`Runtime` 现为只持有 kernel 与 writer 的薄 facade，宿主改用
  `service::<T>()` / `require::<T>()`，专用服务字段已移除）；
- 验证：`drust-kernel/tests/contract.rs`、`drust-runtime/tests/contracts.rs`、既有 runtime 删行/降级测试；
  根 workspace fmt/clippy/test 全绿。

与 DSH 的边界：对齐「plugin 提供 service、消费方依赖 service、一插件多服务、作用域 effect 清理」；
不照搬字符串名、动态 loader/HMR、per-agent 动态 Context 与可选 inject 自动跳过。

### 4.6 批次二 provider/session 所有权（已实施）

按 `docs/PROVIDER-SESSION-OWNERSHIP.md` 完成（后续 HostServices/TurnContext 已由批次三 ADR 落地：
见 `docs/HOST-TURN-OWNERSHIP.md`；行合并仍待设计）：

- `ProviderFactory` 解析并构造 provider（注入实例 > 行配置 > provider_spec 保持不变），
  `ProviderPlugin` 提供 `LlmService` + `ModelInfoService`（provider 标签 + 模型名，不含密钥/端点）；
- `SessionFactory`/`SessionPlugin` 在 `apply` 选择 store（注入 `RuntimeConfig.session_store` > 行
  `backend = fs|memory` > fs）、打开会话并提供 `SessionService` + `SessionHandle`；`Runtime` 从
  `SessionHandle` 取 writer，`take_session_writer` 仍一次性；
- `BuildEnv` 收缩为 `{ config, providers }`；`AgentPlugin`/`TeamPlugin`/`TelemetryPlugin` 在 apply
  读取 `ModelInfoService`/`SessionHandle`/`LlmService`；`TelemetryPlugin` 提供 `SubagentHooksService`
  （宿主 `subagent_hooks` 优先）；
- 缺 provider/session 行的结构预检保留 `MissingService` 错误；session 打开失败经
  `KernelError::Apply` 携带原始 `RuntimeError`，runtime 还原 `UnknownSession`/`InvalidSessionId`/`Session`；
- 验证：`runtime/tests/session_ownership.rs`、`runtime/tests/contracts.rs`、既有 runtime/headless/CLI/桌面测试。

### 4.7 批次三（进行中）：Runtime 薄 facade、HostServices/TurnContext、能力预设与 inactive 行（已实施）

- `Runtime` 只持有 kernel 与 writer；宿主用 `service::<T>()` / `require::<T>()`；headless 与测试已迁移。
- 新增长期 `HostServices` / `TurnContext` / `Host`（`runtime/src/host.rs`）：provider+`ModelInfoService`、
  session store、MCP、调度、拦截器、asker、子会话 hooks 可跨轮复用；轮级 kernel/writer/agent/team/
  PTC/goal/workspace/遥测每轮重建；`Host::turn` 通过 `RuntimeConfig.model_info`/`mcp_service` 等注入缝复用。
  headless 已用 `SessionHost` 接入（单轮 API 包装）；桌面尚未接入（在途改动不触碰）。
- `BundleEntry.inactive: Option<bool>` 三态合入：`inactive = true` 跳过装配，`inactive = false`
  在后层重新启用；kernel bundle 装配、runtime 装配与 `tool_registry` 都跳过 inactive 行。
- 非 standard 预设只继承 `CORE_RUNTIME_ROWS`（provider/tools/approval/sandbox/policy/prompt/session/
  telemetry/agent/projection），standard 自己写全 17 条 runtime 行（含可选能力）；selected 预设的
  runtime 行叠加在 core 基线上，可追加/停用能力或补丁配置；
  `inventory` 展示 `PluginRow.inactive` 与 `PluginReport.inactive`，停用行不参与 applied/error。
- 上下文策略行合并为 `runtime-policy`（一插件四服务：Asker/Compaction/Prune/AutoTitle），行配置开关可
  单独停用；旧 `runtime-asker`/`runtime-compaction`/`runtime-prune`/`runtime-auto-title` 行由
  `normalize_legacy_layers` 迁移为对应开关（旧 `inactive=true` → `false`），保留
  `prune=false` 时的 `UnknownRequirement` 语义。
- 测试：`runtime/tests/capability_presets.rs`、`drust-kernel` bundle 单测、`drust-presets` preset/inventory 测试。

## 5. 仍然开放的差距

不再维护「DSH 有什么我们缺什么」的全量清单——它会立刻过时。判断新差距时用这四条验收标准：

1. **插件化**：`Runtime::build(config)` 是唯一装配入口；删任意一个插件行不改代码仍能降级运行。
2. **契约**：第三方注册 hook 能 veto 一次工具调用，日志出现 `hook.denied`。
3. **能力**：换模型只改预设；新增 MCP server 不重启进程（下一轮生效）。
4. **观测**：桌面能看到每个插件行的状态（active/failed/停用），`Kernel::plugin_schemas()` 有消费者。

尚未做的架构项（按需再做，不要提前）：

- 单行配置重载已有 `Kernel::reload`；不做运行时 HMR/任意插件热替换（整内核 `dispose` 仍是整体卸载）；
- 服务契约后续批次：session/projection/tools 薄壳下沉评估，以及桌面/CLI 宿主对 `Host` 生命周期的实际接入；
- 第二存储后端（云形态）与跨设备同步；
- 父会话团队服务在桌面外的跨轮复用（`RuntimeConfig.team_service` 注入口已有，宿主尚未默认持有）；
- 动态插件运行时、npm 安装/热重载、客户端 UI 插件运行时：明确非目标。

## 6. 证据位置

- 装配入口：`crates/drust-runtime/src/plugin.rs`；`crates/drust-headless/src/run.rs` 只剩入口职责
- 插件契约：`crates/drust-kernel/src/plugin.rs`；生命周期：`crates/drust-kernel/src/ctx.rs`；bundle：`crates/drust-kernel/src/bundle.rs`
- 服务契约：`crates/drust-kernel/src/service.rs`、`crates/drust-runtime/src/services.rs`、`crates/drust-presets/src/host.rs`
- provider/session 所有权：`crates/drust-runtime/src/{factory.rs,plugin.rs,session.rs,telemetry.rs}`；测试 `crates/drust-runtime/tests/session_ownership.rs`
- 能力预设/inactive：`crates/drust-kernel/src/bundle.rs`、`crates/drust-presets/src/{preset.rs,inventory.rs}`；测试 `crates/drust-runtime/tests/capability_presets.rs` 与 presets/kernel 测试
- HostServices/TurnContext：`crates/drust-runtime/src/host.rs`、`docs/HOST-TURN-OWNERSHIP.md`；测试 `crates/drust-runtime/tests/host_services.rs`
- 策略行合并：`crates/drust-runtime/src/{plugin.rs,factory.rs}`、`drust-presets/src/preset.rs`、`presets/standard.toml`；测试 `crates/drust-runtime/tests/policy_rows.rs`、`drust-presets/tests/{preset.rs,inventory.rs}`
- 工具：`crates/drust-tools-builtin/src/lib.rs`（16 个）；执行器：`crates/drust-agent/src/executor.rs`
- 事件：`crates/drust-session/src/event.rs`（40 种）；投影：`crates/drust-projection/src/builtin.rs`（10 个）
- 提示词：`crates/drust-prompt/src/lib.rs` + `crates/drust-runtime/src/prompt.rs`
- 会话：`crates/drust-session/src/{writer,reader,fold,fork}.rs`

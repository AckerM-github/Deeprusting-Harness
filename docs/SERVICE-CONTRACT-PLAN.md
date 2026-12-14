# 服务契约（Service Contract）类型化收口计划

> 状态：待实施（下一次任务，尚未动代码）。记录 2026-12-15 关于「DeepRusting 对比 DSH 的 plugin/service 架构」的讨论结论与实施计划。P1–P14 插件对齐工作单已完成并删除；本文是独立后继任务，不回退已有成果。

## 0. 三条原则与本任务的落点

1. **一切皆插件（能力层）**：能力由预设行 + kernel 插件 + 类型化服务装配；新增能力走新 crate/插件实现 + 工厂注册 + 预设行，不改 kernel/headless/UI 业务分支；删非 critical 行有约定降级或明确错误。
2. **Rust 原生**：不照搬 DSH/Cordis 的 JS 动态插件运行时（不引入动态加载、npm 热装、fiber 树、HMR、客户端 UI 插件运行时、运行时动态 waterfall）。利用 Rust 类型系统做编译期/装配期契约：服务身份用类型（`TypeId`），可读名字只用于诊断、文档、schema 与配置；不把字符串当作运行时 DI 的唯一依据。
3. **AI 原生**：保持日志唯一事实、`fold` 纯函数、证据与事实分离；工具/插件/服务契约必须可机读（schema、provides/requires 诊断、`build_report`、`plugin_schemas`），让模型与插件页能看到「谁提供什么、谁依赖什么、为什么降级」；不藏第二份状态。

本任务只正式化 **Plugin / Service 的边界与依赖契约**，不改预设行 id、schema、会话日志、事件、拦截链和现有降级行为。

## 1. 讨论结论：我们和 DSH 的差距

对照当前安装的 DSH（`@deepseek-ai/dsh 0.3.0-rc.1`、Cordis 4.2.0）文档：

- DSH/Cordis 中 **Plugin 是加载/生命周期/配置单位**（导出 `apply(ctx, config)`，或直接默认导出一个 `Service` 类；有 `Config`、`inject`、Fiber 生命周期、loader YAML patch）；
- **Service 是挂在 Context 上的具名 API**（如 `ctx.tools`、`ctx.systemPrompt`、`ctx.sessionProjections`、`ctx.slots`），插件按服务名 `inject` / `ctx.inject` 依赖和取用；
- 一个 plugin 可注册多个 service/事件/工具/slot/projection；Service 类本身可以作为 plugin 导出；支持动态 loader/HMR、嵌套 Context（如 per-agent `agent.ctx`）、可选 inject 不激活。

DeepRusting 当前（P1–P14 之后）：

- `Plugin` trait（`id/requires/optional_requires/provides/schema/apply`）+ 预设行 + `RuntimeFactory` 是装配单位；
- Service 是 kernel 类型化服务表（`Ctx::provide::<T>` / `Ctx::require::<T>`），按 `TypeId` 存储；
- 依赖声明目前主要按 **plugin id**（如 `runtime-provider`、`runtime-tools`），`provides()` 只有 `PtcPlugin` 使用；服务消费按 Rust 类型；
- 20 条 runtime 行几乎一行一个服务，tool 行是只注册工具、不提供服务的 Plugin。

存在的实质差距：**plugin 与 service 的边界还没有正式化**——依赖图用 plugin id，服务表用类型，`provides()` 基本休眠，`ServiceKey`/类型契约没有进入 kernel 依赖解析。DSH 的字符串 inject 是 JS 动态环境的选择；我们应当抄其「plugin 提供 service、消费方依赖 service」的语义，而不是其字符串键与动态运行时。

## 2. 已拍板的设计决策

1. **类型化 ServiceKey**：服务身份 = `TypeId`；`name: &'static str` 只用于错误、`missing_optional`、schema/插件页与文档。不采用「纯字符串服务名依赖」方案。
2. **Plugin 与 Service 分层**：
   - Plugin：行 id（字符串，TOML patch key/排序提示）、工厂、配置 schema、`apply` 生命周期与 effect；
   - Service：kernel 服务表中的类型化 API（struct / trait object），由插件 `provides()` 声明；消费方按类型 `ctx.require::<T>()` 取用，依赖声明同源为 `ServiceKey`。
3. **依赖只按类型化 ServiceKey 解析**：不再让 production 插件按 `runtime-*` plugin id 声明 `requires`/`optional_requires`。`before`/`after` 排序提示仍按行 id（TOML 面向用户）；工具行先于 `runtime-tools` 的注册顺序提示保留为行 id order hint。
4. **保留兼容边界但不保留字符串 DI**：预设行 id、`plugins.toml` 补丁、schema 不变；kernel 旧测试/自定义插件按需迁移到 ServiceKey。是否保留旧的字符串依赖方法作为过渡，实施时优先选择直接迁移（避免两套语义）；如确需兼容，字符串只作为 legacy 入口，不再用于 runtime 生产插件。
5. **错误显式化**：同一服务名/类型被多个插件提供 → 明确错误（`DuplicateService`）；缺失硬依赖 → `UnknownRequirement`（错误文本包含服务名和需求方插件 id）；缺失可选依赖仍记录 `missing_optional` 且插件照常 `apply`（保持现有降级语义，不采用 DSH 的可选 inject 不激活）。
6. **条件提供**：`TeamPlugin`（`subagents=false` 时不提供 `TeamService`）、`GoalPlugin`（缺 `SessionService` 时不提供 `GoalService`）等插件可按实例配置返回空 `provides()`；不要做一个会误报的“声明即必须提供”的强校验，若要校验需先解决条件提供语义。
7. **非目标**：动态 loader/npm 安装/HMR、cordis fiber、per-agent Context 服务覆盖、UI 插件运行时、动态 waterfall。`RunHooks`、`EventBus`、`RuntimeConfig` 的宿主注入 seam（`provider_registry`/`agent_factory`/`event_bus`/`observer`/`team_service`/`schedule_service`/`interceptors` 等）暂不改成插件行，作为下一独立话题。

## 3. 服务契约目录（目标态）

| 插件/行 | `provides()` ServiceKey | `requires()`（ServiceKey） | `optional_requires()`（ServiceKey） |
|---|---|---|---|
| `HostPlugin`（内部 `preset-host`） | `ToolHost` | — | — |
| `tool-fs` / `tool-agent` / `tool-shell` / `tool-web` / `tool-run-code` | — | `ToolHost` | — |
| `runtime-provider` | `LlmService` | — | — |
| `runtime-tools` | `ToolsService` | `ToolHost` | — |
| `runtime-approval` | `ApprovalService` | — | — |
| `runtime-sandbox` | `SandboxService` | — | — |
| `runtime-asker` | `AskerService` | — | — |
| `runtime-compaction` | `CompactionService` | — | — |
| `runtime-prune` | `PruneService` | — | — |
| `runtime-auto-title` | `AutoTitleService` | — | — |
| `runtime-team` | `TeamService` | `LlmService`、`ToolsService`、`ApprovalService`、`SandboxService` | `McpService`、`InterceptorService` |
| `runtime-goal` | `GoalService` | — | `SessionService` |
| `runtime-interceptors` | `InterceptorService` | — | — |
| `runtime-prompt` | `PromptService` | — | — |
| `runtime-session` | `SessionService` | — | — |
| `runtime-workspace` | `WorkspaceService` | — | — |
| `runtime-telemetry` | `TelemetryService` | — | — |
| `runtime-ptc` | `PtcService` | `ToolsService` | `TeamService`、`McpService` |
| `runtime-agent` | `AgentService` | `LlmService`、`ToolsService`、`PromptService`、`ApprovalService`、`SandboxService`、`PruneService` | `TelemetryService`、`AskerService`、`CompactionService`、`AutoTitleService`、`TeamService`、`PtcService`、`McpService`、`InterceptorService` |
| `runtime-projection` | `ProjectionService` | — | — |
| `runtime-mcp` | `McpService` | `ToolHost` | — |
| `runtime-schedule` | `ScheduleService` | — | — |

说明：

- `runtime-agent` **不**硬依赖 `SessionService`：保留删除 `runtime-session` 行时报 `RuntimeError::MissingService { service: "SessionService", row: "runtime-session" }` 的现有契约；`GoalPlugin` 对 `SessionService` 保持可选。
- 删除 `runtime-provider` 行仍由 runtime 入口预检报 `MissingService { service: "LlmService", row: "runtime-provider" }`。
- `ToolHost` 是内部 `HostPlugin` 提供的服务，工具行和 `runtime-tools`/`runtime-mcp` 依赖它；工具行先于 `runtime-tools` 的 order hint 保留（注册顺序，不是服务依赖）。
- 所有服务名使用 Rust 类型名；常量集中在 `drust-runtime::services`（`ToolHost` 常量放 `drust-presets::host`，两端共用），常量为 `ServiceKey`，不是裸 `&str`。

## 4. 实施步骤

### 阶段 1：kernel 支持类型化 ServiceKey 依赖解析

改动：

- `crates/drust-kernel/src/service.rs`（新增）或 `plugin.rs` 内定义：
  ```rust
  #[derive(Clone, Copy, Debug)]
  pub struct ServiceKey {
      pub name: &'static str,
      pub type_id: TypeId, // 或 fn() -> TypeId，实施前验证当前 stable 的 const 能力
  }
  ```
  `ServiceKey::of::<T>("TypeName")`；必要时用 `const fn`/函数指针保证 `&'static [ServiceKey]` 静态切片可用。
- `crates/drust-kernel/src/plugin.rs`：`provides()` / `requires()` / `optional_requires()` 返回 `&'static [ServiceKey]`；更新文档语义：**plugin id 是行/配置身份，ServiceKey 是能力依赖契约**。
- `crates/drust-kernel/src/kernel.rs`：
  - provider 索引按 `TypeId` 建表；硬/可选依赖、拓扑边统一从 `ServiceKey` 解析到 provider 插件；
  - 重复提供同一 `TypeId` → `DuplicateService`；
  - 缺失硬依赖 → `UnknownRequirement { plugin, missing: name }`（错误文案说明 unknown plugin or service，字段保持兼容）；
  - 可选缺失记 `missing_optional`，插件照常 apply；
  - 排序提示 `before`/`after` 仍按 plugin id；
  - 增加只读诊断 `Kernel::plugin_contracts()`（id / provides / requires / optional_requires），供 runtime、插件页与测试使用。
- `crates/drust-kernel/src/error.rs`：新增 `DuplicateService`；更新 `UnknownRequirement` 文案；必要时新增契约冲突错误。
- 测试（`crates/drust-kernel/tests/contract.rs` 或 kernel 单测）：
  - 合成服务类型 A/B：硬依赖按 ServiceKey 排序并成功装配；
  - 缺失硬依赖报 `UnknownRequirement`（带可读服务名）；
  - 可选依赖按 ServiceKey 排序、缺失记 `missing_optional` 且消费者仍 apply；
  - 同一服务被两个插件 provide → `DuplicateService`；
  - 环、自依赖、旧测试全部迁移并保持覆盖；
  - 若实现条件提供/校验，补相应测试。
- 提交：`refactor(kernel): 以类型化服务契约解析插件依赖`；根门禁全绿。

### 阶段 2：runtime / presets 迁移到 ServiceKey

改动：

- `crates/drust-runtime/src/services.rs`（新增并在 `lib.rs` 导出）：20 个 runtime 服务 `ServiceKey` 常量；`ToolHost` key 可从 `drust_presets` 引用。
- `crates/drust-presets/src/host.rs`：`HostPlugin::provides()` 返回 `ToolHost` ServiceKey，导出常量。
- `crates/drust-presets/src/tools.rs`：工具行 `FsTools`/`AgentTools`/`ShellTools`/`WebTools`/`RunCodeTools` 的 `requires()` 返回 `ToolHost` key；`NoopPlugin` 无依赖。
- `crates/drust-runtime/src/plugin.rs`：按 §3 表为所有 `*Plugin` 加 `provides()`，将 `requires`/`optional_requires` 从 plugin id 迁移为 ServiceKey（`ProviderPlugin`、`ToolsPlugin`、`ApprovalPlugin`、`SandboxPlugin`、`AskerPlugin`、`CompactionPlugin`、`PrunePlugin`、`AutoTitlePlugin`、`PromptPlugin`、`SessionPlugin`、`WorkspacePlugin`、`TelemetryPlugin`、`ProjectionPlugin`、`McpPlugin`、`TeamPlugin`、`GoalPlugin`、`PtcPlugin`、`SchedulePlugin`、`InterceptorPlugin`、`AgentPlugin`）。
- `crates/drust-runtime/src/factory.rs`：工厂注册/配置结构体不变；补契约覆盖测试（`Runtime::plugin_contracts()`，或直接构造插件测 `provides`）。
- `crates/drust-runtime/src/runtime.rs`：`from_kernel` 的 `MissingService { service, row }` 常量保持/对齐；`Runtime::plugin_contracts()` 转出诊断；`layers_for_runtime`、HostPlugin 挂载、工具行 order hint 不变。
- 测试：
  - 新 `crates/drust-runtime/tests/contracts.rs`（或并入 `schema.rs`）：standard 的 20 条 runtime 行 `provides` 与 §3 表逐一一致且无重复；工具行/runtime-tools/runtime-mcp 依赖 `ToolHost`；`Runtime::plugin_contracts()` 可读；
  - 更新 `layers.rs` 中删除必需能力行的断言：`missing` 从 `runtime-approval`/`runtime-sandbox`/`runtime-prune` 变为服务名（如 `ApprovalService`），需求方插件 id 仍正确；
  - 保留 `removing_the_session_row_reports_missing_session_service`、provider 缺行预检、非 critical 行降级、schema/inventory/plugin_schemas、拦截链与工具行删行测试；
  - `crates/drust-presets/tests/{preset,inventory}.rs` 同步（如有依赖文本断言）；`HostPlugin` provides 测试；
  - headless/cli/team/ptc/schedule 既有测试全过。
- 文档：
  - `ARCHITECTURE.md`：§2.18/§2.28 正式定义 **Plugin（行/配置/生命周期单位）与 Service（类型化跨插件 API）**、ServiceKey/TypeId 依赖解析、诊断与 `DuplicateService`、工具行/ToolHost 关系、条件提供；§2.38 更新与 DSH 的对齐边界（仍无动态运行时）；§4 插件内核同步；
  - `AGENT.md`：服务契约边界（B 系列/§7）：加 runtime 服务时声明 `provides` ServiceKey、消费者按 ServiceKey/类型依赖、行 id 仍是 TOML key 与排序提示、schema 进 `drust-plugin-schema`；
  - `docs/DSH-ALIGNMENT.md`：plugin/service 映射与差异表（DSH 字符串 inject/动态 loader vs 我们类型化 ServiceKey/编译期装配；非目标仍不变）；在 §4.4 追加本次后继任务结论；
  - `TODOS.md`：移除此待做项（完成后）。
- 提交：`refactor(runtime): 正式化类型化服务契约与依赖声明`；根 workspace fmt/clippy/test 全绿。若未改桌面源码，不额外要求桌面测试；否则按 AGENT 门禁补跑。

## 5. 完成判定

- [ ] 阶段 1、2 各自单独提交且通过根门禁（fmt/clippy/test --workspace --offline）。
- [ ] `Plugin` 的依赖方法接收/返回 `ServiceKey`；kernel 按 `TypeId` 解析；重复提供与缺失有明确错误。
- [ ] 所有 runtime 插件按 §3 表声明 `provides`；生产 runtime/工具行不再按 `runtime-*` plugin id 声明依赖（order hint 除外）。
- [ ] 行 id、预设 TOML、schema、事件、日志/fold/证据不变量、B7 审批顺序、B19 PTC 默认关、拦截链审计、降级语义无回归。
- [ ] 文档同步完成；`Kernel::plugin_contracts()`/诊断可用于插件页或后续 DSH 对齐。
- [ ] 未引入动态加载/HMR/JS 插件运行时/UI 插件运行时/第二套 agent loop。

## 6. 实施前需先验证/决定的小项

1. 当前 stable 工具链（1.99）下 `TypeId::of` 是否可 const 用于 `&'static [ServiceKey]`；不可则用函数指针字段或每插件返回 `Vec<ServiceKey>`，不改变契约语义。
2. 是否在 kernel 保留旧的字符串 `requires` 过渡 API：建议**直接迁移**，若保留必须只作 legacy 且生产插件不使用。
3. 条件提供（`runtime-team` 关闭时无 `TeamService`、`runtime-goal` 缺 session 时无 `GoalService`）在 `provides()` 中如何表达：优先让插件实例按配置返回空 provides，不做强制 post-apply 校验；若做校验先补条件提供测试。
4. 文档/错误文案里服务名以 Rust 类型名为准（如 `ApprovalService`），行 id 仍保留 `runtime-approval` 形式，避免两者混用造成诊断歧义。

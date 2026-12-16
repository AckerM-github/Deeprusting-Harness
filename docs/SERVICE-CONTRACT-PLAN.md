# 服务契约与去中心化组合计划（Service Contract & Composition）

> 状态：待实施（下一次任务，尚未动代码）。记录 2026-12-15 关于「DeepRusting 对比 DSH 的 plugin/service 架构」「为什么我们的 runtime 行多」「去中心化组合是否贴合 Rust」的讨论结论与实施计划；2026-12-16 补充「对齐 Cordis 语义中适合 Rust 的部分」的映射。P1–P14 插件对齐工作单已完成并删除；本文是独立后继任务，不回退已有成果。

## 0. 三条原则与本计划的落点

1. **一切皆插件（能力层）**：能力由预设行 + kernel 插件 + 类型化服务装配；新增能力走新 crate/插件实现 + 工厂注册 + 预设行，不改 kernel/headless/UI 业务分支；删非 critical 行有约定降级或明确错误。
2. **Rust 原生**：不照搬 DSH/Cordis 的 JS 动态插件运行时（不引入动态加载、npm 热装、fiber 树、HMR、per-agent 动态 Context 覆盖、客户端 UI 插件运行时、运行时动态 waterfall）。利用 Rust 类型系统做编译期/装配期契约：服务身份用类型（`TypeId`），可读名字只用于诊断、文档、schema 与配置；不把字符串当作运行时 DI 的唯一依据。
3. **AI 原生**：保持日志唯一事实、`fold` 纯函数、证据与事实分离；工具/插件/服务契约必须可机读（schema、provides/requires 诊断、`build_report`、`plugin_schemas`），让模型与插件页能看到「谁提供什么、谁依赖什么、为什么降级」；不藏第二份状态。

关键边界（本轮讨论新增）：

- **去中心化组合 ≠ 去掉组合根**。Rust 原生版去中心化 = **薄而显式的编译期组合根 + 类型化依赖 + 显式所有权分层**；不是 Cordis 式运行时动态容器、字符串服务注入、per-agent `ctx` 覆盖或 HMR。
- 本计划**只正式化 Plugin / Service 契约并收敛中心装配点**；预设行 id、schema、会话日志、事件、拦截链和现有降级行为不改。行数瘦身、运行时行合并不在首批实施范围。

## 1. 讨论结论：我们和 DSH 的差距

### 1.1 DSH 的实际形态

对照当前安装的 DSH（`@deepseek-ai/dsh 0.3.0-rc.1`、Cordis 4.2.0）文档与运行中的 `cordis_inspect` `Config.listConfigs`：

- **Plugin 是加载/生命周期/配置单位**：导出 `apply(ctx, config)`，或直接默认导出一个 `Service` 类；有 `Config`、`inject`、Fiber 生命周期、loader YAML patch。
- **Service 是挂在 Context 上的具名 API**：如 `ctx.tools`、`ctx.systemPrompt`、`ctx.sessionProjections`、`ctx.slots`；插件按服务名 `inject` / `ctx.inject` 依赖和取用。
- 一个 plugin 可注册多个 service/事件/工具/slot/projection；Service 类本身可以作为 plugin 导出；支持动态 loader/HMR、长期 Context、per-agent `agent.ctx`、可选 inject 不激活。
- 当前 profile 的配置目录 `Config.listConfigs` 返回 **total = 242 条 loader 条目**，包含 Host、Client、UI、`include` 树与 agent preset（`preset-standard` / `preset-ptc` / `preset-minimal` 等）；状态有 `schema` / `inactive` / `absent` / `tree`，并非全部都在运行。

所以 DSH 不是“插件行少”，而是：**没有单个 runtime 对象；插件长期挂在 Context 里，由 profile / bundle patch / agent preset 分层选择激活，插件行可以不存在或未激活，插件包可以同时提供多个服务。**

### 1.2 DeepRusting 当前（P1–P14 之后）

- `Plugin` trait（`id/requires/optional_requires/provides/schema/apply`）+ 预设行 + `RuntimeFactory` 是装配单位；Service 是 kernel 类型化服务表（`Ctx::provide::<T>` / `Ctx::require::<T>`）。
- 依赖声明目前主要按 **plugin id**（如 `runtime-provider`、`runtime-tools`）；`provides()` 只有 `PtcPlugin` 使用；服务消费按 Rust 类型。
- `standard.toml` 25 行（5 工具 + 20 runtime），每轮 turn 新建一个 `Runtime`，把全部能力行装一次；`--preset` 只换工具行，能力层固定来自 standard。
- [Runtime](D:/Code/deeprusting/crates/drust-runtime/src/runtime.rs) 是一个大结构，列出 `agent/provider/tools/approval/sandbox/asker/compaction/prune/auto_title/session/telemetry/projection/mcp/team/ptc/workspace/goal/schedule/...`，`from_kernel` 逐个手工取出并映射 `MissingService`。
- `assemble_with` 在 kernel 之前就解析 provider、构造 `FsSessionStore`、打开 writer、确定 `session_id`（`BuildEnv`）；`runtime-provider` / `runtime-session` 行并不真正拥有自己的构造生命周期；`runtime-session` 是薄壳，后端不由行选择。
- 基本“一行一个服务”；kernel 技术上允许一个插件 `ctx.provide` 多个类型，但当前设计没有利用。

### 1.3 差距总结

1. **plugin / service 边界没有正式化**：依赖图用 plugin id，服务表用类型，`provides()` 基本休眠。DSH 的字符串 inject 是 JS 动态环境的选择；我们应抄其「plugin 提供 service、消费方依赖 service」的语义，而不是其字符串键与动态运行时。
2. **组合仍然中心化**：插件写在代码里是独立的，但“看见谁、怎么消费、何时生命周期结束”仍由中央 `Runtime` 决定。新增宿主消费的能力通常要改 `Runtime` 字段、`from_kernel`、`MissingService` 行映射、headless/桌面调用点。
3. **激活模型刚性**：standard 能力层固定、无通用 inactive/disabled 行；可选能力即使默认关闭（PTC 等）也以行形式常驻列表；对比 DSH 的 preset/profile/未激活状态，我们的 20 条 runtime 行看起来更“重”。

## 2. 已拍板的设计决策

### 2.1 服务契约

1. **类型化 ServiceKey**：服务身份 = `TypeId`；`name: &'static str` 只用于错误、`missing_optional`、schema/插件页与文档。不采用「纯字符串服务名依赖」方案。
2. **Plugin 与 Service 分层**：
   - Plugin：行 id（字符串，TOML patch key/排序提示）、工厂、配置 schema、`apply` 生命周期与 effect；
   - Service：kernel 服务表中的类型化 API（struct / trait object），由插件 `provides()` 声明；消费方按类型 `ctx.require::<T>()` 取用，依赖声明同源为 `ServiceKey`。
3. **依赖只按类型化 ServiceKey 解析**：不再让 production 插件按 `runtime-*` plugin id 声明 `requires`/`optional_requires`。`before`/`after` 排序提示仍按行 id（TOML 面向用户）；工具行先于 `runtime-tools` 的注册顺序提示保留为行 id order hint。
4. **保留兼容边界但不保留字符串 DI**：预设行 id、`plugins.toml` 补丁、schema 不变；kernel 旧测试/自定义插件迁移到 ServiceKey。是否保留旧的字符串依赖方法作为过渡：优先**直接迁移**（避免两套语义）；如确需兼容，字符串只作为 legacy 入口，不再用于 runtime 生产插件。
5. **错误显式化**：同一服务名/类型被多个插件提供 → 明确错误（`DuplicateService`）；缺失硬依赖 → `UnknownRequirement`（错误文本包含服务名和需求方插件 id）；缺失可选依赖仍记录 `missing_optional` 且插件照常 `apply`（保持现有降级语义，不采用 DSH 的可选 inject 不激活）。
6. **条件提供**：`TeamPlugin`（`subagents=false` 时不提供 `TeamService`）、`GoalPlugin`（缺 `SessionService` 时不提供 `GoalService`）等插件可按实例配置返回空 `provides()`；不要做一个会误报的“声明即必须提供”的强校验，若要校验需先解决条件提供语义。
7. **一插件可多服务**：ServiceKey 类型化后，保留“一个插件能 provide 多个服务”的能力；这为以后合并策略行留出空间，不要为了类型化强制“一行一服务”。

### 2.2 去中心化组合（Rust 原生边界）

8. **组合根保留但收缩**：编译期有一个薄的 composition root / `RuntimeBuilder`，负责读配置和 preset、选择实现、显式接线；不追求“没有中心”，而是去掉大而全的 `Runtime` 字段与手工服务抽取，让宿主通过类型化服务句柄/按需访问器取能力。
9. **能力实现去中心化**：能力实现留在各自 crate/插件，依赖用 trait/ServiceKey/构造函数注入；可选能力用 `Option<Arc<dyn Trait>>`（或等价类型化服务句柄），避免生产核心路径到处 `Any`/字符串查表。`Arc<dyn Trait>` 仅用于真正可替换的实现边界。
10. **provider / session 所有权归还插件**：由 `runtime-provider` 构造 `LlmService`、由 `runtime-session` 打开存储/writer 并提供 `SessionService`；宿主不再在 kernel 装配前预构造它们（见阶段 3）。这是让插件真正“独立拥有能力”的关键一步。
11. **用所有权分层代替长期可变 Context**：长期资源进入 `HostServices`（provider/session/approval/sandbox/mcp/schedule/telemetry 等），每轮/每 agent 的组装体是 `TurnContext`（tools/agent/team/ptc/goal/interceptors 等），以 `Arc`/trait 句柄显式传入；清理靠 `Scope`/`Drop`。不同 agent 差异用显式 `AgentProfile`/配置结构传播，不做 per-agent 动态注入覆盖。
12. **可选能力/预设保持静态**：capability preset、inactive/disabled 行如果要做，用类型化 builder / 编译期 feature / 配置构造为 `None` 或跳过注册来实现；不引入运行时安装/卸载/HMR。
13. **首批不做行数瘦身**：保留当前 20 条 runtime 行，先完成 ServiceKey 契约；未来再评估合并纯策略行（asker/compaction/prune/auto-title）与下沉薄壳服务（session/projection/tools）。合并必须保留删行降级/报错语义，且消费者只依赖服务契约不依赖行 id。

### 2.3 非目标

- 动态 loader/npm 安装/HMR、cordis fiber、per-agent 动态 Context 服务覆盖、UI 插件运行时、动态 waterfall；
- 字符串服务注入、运行时插件启停/热替换、跨轮长期可变 context 树；
- `RunHooks`、`EventBus`、`RuntimeConfig` 的宿主注入 seam（`provider_registry`/`agent_factory`/`event_bus`/`observer`/`team_service`/`schedule_service`/`interceptors` 等）暂不改成插件行，作为下一独立话题；
- 不把 `kernel` / session envelope/fold / core 类型 / agent loop 骨架 / host 适配器本身做成插件。

### 2.4 Cordis 语义的 Rust 原生对齐（2026-12-16 决定）

原则：**对齐 Cordis 中适合 Rust 的语义与边界，不逐项复刻其动态运行时。** 保留我们已有的编译期注册、类型化服务表和固定拦截链；需要借鉴的是「插件提供/依赖服务」「effect 随作用域清理」「插件可以同时提供多个服务」「配置/schema 是插件契约」这些语义。

| Cordis 语义 | Rust 原生做法（本项目） | 对齐范围 |
|---|---|---|
| Context 服务容器 | `Kernel` / `Ctx` 类型化服务表；长期宿主服务放 `HostServices`，每轮组合放 `TurnContext` | 对齐容器与作用域概念；服务身份用 `TypeId`/`ServiceKey`，不用字符串 |
| Plugin（`apply(ctx, config)` 或 Service 类） | `Plugin` trait + `RuntimeFactory` + 预设行；插件模块通过工厂注册 | 对齐插件=生命周期/配置/注册单位；编译期注册，不做动态 import |
| Service（`ctx.tools` 等具名 API） | 类型化 service 值/trait object，`ctx.provide::<T>`/`ctx.require::<T>`；`ServiceKey { name, TypeId }` | 对齐；`name` 只用于诊断/报告，解析按类型 |
| `inject: ['tools']` | `Plugin::requires` / `optional_requires` 返回 `&'static [ServiceKey]`；构造函数显式接收依赖 | 对齐按服务依赖（不再按 plugin id）；硬依赖缺失即明确错误 |
| `ctx.effect` / Fiber 清理 | 每插件 `Scope` + `Ctx::effect` 登记 disposer；值所有权/`Drop`；内核 dispose 逆序执行 | 对齐作用域清理语义；由所有权/RAII 承载，不做动态 fiber 图 |
| 插件可提供多个 service/工具 | `Plugin::apply` 可 `ctx.provide` 多个类型并注册工具（`McpPlugin`/`TeamPlugin` 已是例）；ServiceKey 支持多个 `provides` | 对齐；后续合并策略行时使用，不强制“一行一服务” |
| `Config` schema / loader patch | 行配置 struct + schema（当前 `drust-plugin-schema` 手写目录 + 一致性测试）；预设 TOML 多层 merge patch | 对齐契约边界；schema 由类型派生（如引入 `schemars`）列为后续 Rust 化候选，阶段 1–2 不改 |
| `ctx.plugin()` 动态挂载/卸载、loader/HMR | `FactoryRegistry` + 预设行 + `Kernel::reload(id, config)`（单行配置重载）；重建 kernel 切换能力 | 不对齐动态加载/卸载/HMR；保留编译期/装配期边界 |
| 可选 inject（缺失时不激活/等待） | 保留当前 `optional_requires` 语义：缺失记 `missing_optional`，插件照常 apply，自行用 `Option`/`ctx.get` 降级 | 部分对齐：用 Rust `Option`/类型化句柄表达可选；不引入 Cordis 隐式 skip/激活状态机 |
| Context 继承 / per-agent `agent.ctx` | 显式 `HostServices` / `TurnContext` / `AgentProfile`，以 `Arc`/trait 句柄传入；per-agent Scope | 不对齐动态 ctx 覆盖；用所有权分层和显式配置 |
| Events / waterfall | session `EventKind` 闭集 + 类型化 `EventBus` veto + 固定点 `Interceptor` 链 + `RunHooks` 观察 | 对齐「事件/拦截/观察」能力划分；不做动态字符串事件注册/waterfall |
| Service 类本身可作为 plugin | 一个插件可实现并注册一个或多个服务；`Service` 是类型化 API 值，不强制与 Plugin 合并成一个类型 | 语义对齐即可；保持 Rust 的 Plugin（安装/生命周期）与 Service（API 值）分离 |

与 Rust 生态现有语义的关系：

- 采用 Rust 原生机制：`TypeId`/泛型/`Arc<dyn Trait>`/`Option`/`Drop`/`Scope`，不引入全局可变单例；服务依赖用构造函数/类型化句柄显式传递。
- 参考但不引入：`shaku` 等 DI 容器的构造函数注入/作用域思想（本仓库 kernel 已覆盖依赖图、配置 schema、生命周期，直接替换代价大）；`tower` 的 `Service/Layer` 只适合执行器/中间件语义，不适合替代插件容器；`petgraph` 只作为未来依赖图实现选项。
- 不作为方案：`linkme`/`inventory` 之类链接期自动注册（工厂表已显式且可测试）；`schemars` 可作为后续从配置结构体派生 schema 的候选（需先确认现有 JSON Schema 校验器和 UI 可消费），不在阶段 1–2。

## 3. 服务契约目录（首批迁移目标态）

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
- 删除 `runtime-provider` 行仍由 runtime 入口预检报 `MissingService { service: "LlmService", row: "runtime-provider" }`（阶段 3 把 provider 所有权归插件后需重新评估这个预检位置）。
- `ToolHost` 是内部 `HostPlugin` 提供的服务，工具行和 `runtime-tools`/`runtime-mcp` 依赖它；工具行先于 `runtime-tools` 的 order hint 保留（注册顺序，不是服务依赖）。
- 所有服务名使用 Rust 类型名；常量集中在 `drust-runtime::services`（`ToolHost` 常量放 `drust-presets::host`，两端共用），常量为 `ServiceKey`，不是裸 `&str`。

## 4. 实施步骤

本计划分两层：**阶段 1–2 是本次 ServiceKey 收口（近期实施，两个提交）**；**阶段 3–4 是去中心化组合方向（先设计，再分任务实施，不与阶段 1–2 混在一个提交）**。

### 阶段 1（近期）：kernel 支持类型化 ServiceKey 依赖解析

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

### 阶段 2（近期）：runtime / presets 迁移到 ServiceKey，并加类型化服务访问入口

改动：

- `crates/drust-runtime/src/services.rs`（新增并在 `lib.rs` 导出）：20 个 runtime 服务 `ServiceKey` 常量；`ToolHost` key 可从 `drust_presets` 引用。
- `crates/drust-presets/src/host.rs`：`HostPlugin::provides()` 返回 `ToolHost` ServiceKey，导出常量。
- `crates/drust-presets/src/tools.rs`：工具行 `FsTools`/`AgentTools`/`ShellTools`/`WebTools`/`RunCodeTools` 的 `requires()` 返回 `ToolHost` key；`NoopPlugin` 无依赖。
- `crates/drust-runtime/src/plugin.rs`：按 §3 表为所有 `*Plugin` 加 `provides()`，将 `requires`/`optional_requires` 从 plugin id 迁移为 ServiceKey（`ProviderPlugin`、`ToolsPlugin`、`ApprovalPlugin`、`SandboxPlugin`、`AskerPlugin`、`CompactionPlugin`、`PrunePlugin`、`AutoTitlePlugin`、`PromptPlugin`、`SessionPlugin`、`WorkspacePlugin`、`TelemetryPlugin`、`ProjectionPlugin`、`McpPlugin`、`TeamPlugin`、`GoalPlugin`、`PtcPlugin`、`SchedulePlugin`、`InterceptorPlugin`、`AgentPlugin`）。
- `crates/drust-runtime/src/factory.rs`：工厂注册/配置结构体不变；补契约覆盖测试（`Runtime::plugin_contracts()`，或直接构造插件测 `provides`）。
- `crates/drust-runtime/src/runtime.rs`：`from_kernel` 的 `MissingService { service, row }` 常量保持/对齐；转出 `Runtime::plugin_contracts()`；新增只读类型化访问器 `Runtime::service::<T>() -> Option<&T>` / `service_handle::<T>()`（名称实施时定），供新宿主调用方逐步不再依赖 `Runtime` 的专用字段；现有公共字段保留兼容；`layers_for_runtime`、HostPlugin 挂载、工具行 order hint 不变。**不在本阶段删除现有字段或改 provider/session 构造时序。**
- 测试：
  - 新 `crates/drust-runtime/tests/contracts.rs`（或并入 `schema.rs`）：standard 的 20 条 runtime 行 `provides` 与 §3 表逐一一致且无重复；工具行/runtime-tools/runtime-mcp 依赖 `ToolHost`；`Runtime::plugin_contracts()` 与 `service::<T>()` 可读；
  - 更新 `layers.rs` 中删除必需能力行的断言：`missing` 从 `runtime-approval`/`runtime-sandbox`/`runtime-prune` 变为服务名（如 `ApprovalService`），需求方插件 id 仍正确；
  - 保留 `removing_the_session_row_reports_missing_session_service`、provider 缺行预检、非 critical 行降级、schema/inventory/plugin_schemas、拦截链与工具行删行测试；
  - `crates/drust-presets/tests/{preset,inventory}.rs` 同步（如有依赖文本断言）；`HostPlugin` provides 测试；
  - headless/cli/team/ptc/schedule 既有测试全过。
- 文档：
  - `ARCHITECTURE.md`：§2.18/§2.28 正式定义 **Plugin（行/配置/生命周期单位）与 Service（类型化跨插件 API）**、ServiceKey/TypeId 依赖解析、诊断与 `DuplicateService`、工具行/ToolHost 关系、条件提供；§2.38 更新与 DSH 的对齐边界（仍无动态运行时）；§4 插件内核同步；
  - `AGENT.md`：服务契约边界（B 系列/§7）：加 runtime 服务时声明 `provides` ServiceKey、消费者按 ServiceKey/类型依赖、行 id 仍是 TOML key 与排序提示、schema 进 `drust-plugin-schema`；
  - `docs/DSH-ALIGNMENT.md`：plugin/service 映射与差异表（DSH 字符串 inject/动态 loader vs 我们类型化 ServiceKey/编译期装配；非目标仍不变）；在 §4.4 追加本次后继任务结论；
  - `TODOS.md`：更新/移除相应待做项。
- 提交：`refactor(runtime): 正式化类型化服务契约与依赖声明`；根 workspace fmt/clippy/test 全绿。若未改桌面源码，不额外要求桌面测试；否则按 AGENT 门禁补跑。

### 阶段 3（方向，先单独设计再实施）：provider / session 所有权归插件

目标：让 `runtime-provider` / `runtime-session` 真正拥有自己的构造生命周期，去掉 `assemble_with` 在 kernel 前的预构造。

待设计问题：

- **provider**：`ProviderPlugin` 从自己的行配置/注入 registry 解析并构造 `LlmService`，同时提供模型元信息（kind/model/provider label）供 session/telemetry/team 消费；`RuntimeConfig` 注入优先的规则保留；入口缺 provider 行时的 `MissingService` 预检移到哪一层。
- **session**：`SessionPlugin` 打开 store/writer 并提供 `SessionService`（含 session_id/writer 访问）；`SessionStore` 后端（fs/memory）是否作为行配置或注入 provider；`model.selected` 与 session header 的写入顺序（当前在打开会话时先写 `model.selected`）；失败回滚与目录创建时机；headless/desktop 如何从 runtime 取得 writer。
- **`BuildEnv` 收缩**：逐步移除 provider/session 预构造字段，让插件依赖通过 ServiceKey 与服务表注入；保留测试替换接缝。
- 兼容与验收：保持现有 `MissingService` 错误语义、session header 字段、`model.selected` 只记 kind/model、现有 headless/桌面/会话测试；单独提交（可能拆 provider / session 两个提交）。
- 文档：更新 ARCHITECTURE 的装配顺序、session/provider 所有权和失败语义。

### 阶段 4（方向，需 ADR/设计评审）：HostServices / TurnContext 与能力组合

目标：把“每轮重建一个 20 能力的大 Runtime”逐步拆成“长期宿主服务 + 每轮/每 agent 的组装体”，并把组合根收缩为薄的类型化接线；这是 Rust 原生版去中心化组合，不是 DSH 的运行时容器。

可选方向（按收益/成本排序，未经批准不做）：

1. **`HostServices` 与 `TurnContext` 分层**：provider/session/approval/sandbox/mcp/schedule/telemetry 等长期资源由宿主持有；tools/agent/team/ptc/goal/interceptors 等按轮或按 agent 组装，以 `Arc`/trait 句柄显式传入；避免每轮重建全部能力。
2. **`Runtime` 收缩为薄 facade**：逐步用 `service::<T>()`/类型化句柄替代大结构字段；宿主迁移后删除或弃用旧字段；新增不涉及宿主 I/O 的能力不需要改 `runtime.rs`。
3. **capability preset / inactive 行**：类似 DSH 的 `preset-*`，让 preset 不仅选择工具行，也能选择能力组合；行可存在但未激活时保留 schema/配置。实现优先用类型化 builder / 编译期 feature / 明确 `Option` 服务，不引入动态 loader。
4. **行合并/下沉（在 ServiceKey 之后）**：合并纯策略行（asker/compaction/prune/auto-title）为一个/少数插件（可 provide 多个服务）；评估 session/projection/tools 薄壳下沉；保留删行降级/报错语义与旧行 id 迁移方案。
5. **禁止项**：per-agent 动态 Context 注入覆盖、运行时插件启停/HMR、字符串服务注入、把 kernel/session/fold/agent loop 骨架插件化；这些不作为“去中心化”的代价。

## 5. 完成判定

**阶段 1–2（近期必须完成）**

- [ ] 阶段 1、2 各自单独提交且通过根门禁（fmt/clippy/test --workspace --offline）。
- [ ] `Plugin` 的依赖方法接收/返回 `ServiceKey`；kernel 按 `TypeId` 解析；重复提供与缺失有明确错误。
- [ ] 所有 runtime 插件按 §3 表声明 `provides`；生产 runtime/工具行不再按 `runtime-*` plugin id 声明依赖（order hint 除外）。
- [ ] `Runtime::plugin_contracts()`（及类型化访问器）可用；现有 `Runtime` 公共字段保持兼容。
- [ ] 行 id、预设 TOML、schema、事件、日志/fold/证据不变量、B7 审批顺序、B19 PTC 默认关、拦截链审计、降级语义无回归。
- [ ] 文档同步完成；未引入动态加载/HMR/JS 插件运行时/UI 插件运行时/第二套 agent loop。

**阶段 3–4（方向性，另行立项验收）**

- [ ] 阶段 3 有独立设计记录并经确认后才实施；provider/session 最终由插件拥有，错误语义/session header/模型元信息有测试。
- [ ] 阶段 4 有 ADR；不破坏 Rust 原生边界；不引入动态容器/字符串 DI/HMR；能力组合、inactive/preset、行合并任一改动均有独立测试与迁移计划。

## 6. 实施前需先验证/决定的小项

1. 当前 stable 工具链（1.99）下 `TypeId::of` 是否可 const 用于 `&'static [ServiceKey]`；不可则用函数指针字段或每插件返回 `Vec<ServiceKey>`，不改变契约语义。
2. 是否在 kernel 保留旧的字符串 `requires` 过渡 API：建议**直接迁移**，若保留必须只作 legacy 且生产插件不使用。
3. 条件提供（`runtime-team` 关闭时无 `TeamService`、`runtime-goal` 缺 session 时无 `GoalService`）在 `provides()` 中如何表达：优先让插件实例按配置返回空 provides，不做强制 post-apply 校验；若做校验先补条件提供测试。
4. 文档/错误文案里服务名以 Rust 类型名为准（如 `ApprovalService`），行 id 仍保留 `runtime-approval` 形式，避免两者混用造成诊断歧义。
5. 阶段 2 的 `Runtime::service::<T>()` 访问器返回 `&T` 还是 `Arc<T>`/trait 句柄：需避免锁跨 await、保持现有字段语义；实现前定 API 形态。
6. 阶段 3 的 provider/session 构造顺序、`model.selected` 写入和 injected seam 的优先级需先写设计测试，避免破坏现有装配/回滚语义。
7. 阶段 4 的 Host/Turn 分层会改变每轮重建策略，需先评估配置热重载、Scope 清理、取消令牌与并行会话隔离；未定前不实施。

## 7. 相关但不在本计划实施范围的改进候选

以下来自同一轮「三原则」复盘的观察，已记录但**不作为本计划阶段 1–2 的范围**，另行排期：

- **AgentLoop 协议硬编码**：`goal` 代答、`asks_user`、plan-mode 只读门禁、`effect_event` 字符串映射在 [runner.rs](../crates/drust-agent/src/runner.rs) 中；可考虑类型化 `Tool` 元数据/协议 handler 服务，但不要塞进通用拦截链。
- **`ToolEffect` 字符串化与校验**：`ToolEffect { kind: String, data: Value }` 的未知/坏载荷目前仅 `tracing::warn`，日志无事实；可类型化 effect 并显式失败/诊断。
- **拦截器审计可见性**：`interceptor.applied` / `interceptor.denied` 已落盘但当前无投影/stream/UI 消费者；建议补投影/流事件/检查器展示。
- **能力 provenance**：`SessionHeader` 只记录 preset/model，实际插件行、`missing_optional`、`BuildReport` 未进会话证据；可考虑脱敏后的能力清单摘要（不落 api_key/base_url 明文）用于重放/评测/排障。
- **类型化插件错误与 eval 装配一致性**：`ApplySource(String)` 丢失结构化错误链；`drust-eval` 直接用 `AgentLoopFactory` 拼 `AgentSpec`，不等价于完整 runtime 策略组合；另行评估共享最小装配。
- **会话存储后端行配置**：与阶段 3 一起设计（fs/memory 后端、行配置/注入、writer 时序）。

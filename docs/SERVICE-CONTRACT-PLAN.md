# 服务契约与组合收口实施计划

> 状态：**批次一、批次二已实施**（2026-12-16）；**批次三已实施 Runtime 层、HostServices/TurnContext、
> capability preset/inactive 行与纯策略行合并**；session/projection/tools 薄壳下沉与桌面 Host 接入
> 仍待后续。实施记录见 §10 / §11 / §12。
> 基线：P1–P14 插件对齐工作单已完成并删除后的主干；本文是独立后继任务，不回退已有成果。
> 2026-12-15 / 2026-12-16 讨论沉淀：DSH plugin/service 对比、runtime 行数、去中心化组合、Cordis 语义的 Rust 原生对齐、Rust 开源参考项目。

## 0. 审理清单（已确认并实施）

批次一实施时确认的决策：

- [x] **采用类型化 `ServiceKey { name, TypeId }`**：服务身份按类型解析；`name` 只用于错误、`missing_optional`、schema/插件页/文档。不做纯字符串服务 DI。
- [x] **第一批只做 T1–T4**（kernel 服务契约 + runtime/presets 迁移 + `Runtime` 只读服务访问器 + 文档）。**不做** provider/session 所有权迁移、HostServices/TurnContext 拆分、capability preset、runtime 行合并。
- [x] **生产插件依赖全部迁到 ServiceKey**；不保留字符串 `requires/optional_requires` 作为生产依赖（旧 kernel 测试/自定义插件同步迁移）。
- [x] **`ToolHost` 作为服务契约**：内部 `HostPlugin` 提供 `ToolHost`；工具行、`runtime-tools`、`runtime-mcp` 依赖它。
- [x] **兼容边界**：第一阶段保留现有 `Runtime` 公共字段与 `RuntimeError::MissingService { service, row }` 行为，只新增 `Runtime::service::<T>()` / `plugin_contracts()` 等只读入口；不在本批删除字段或改 provider/session 构造顺序。
- [x] **后续阶段（§5 批次二/三）先单独写设计/ADR，再实施**；不在本批一起做。
- [x] 批次一完成后更新 `ARCHITECTURE.md`、`AGENT.md`、`docs/DSH-ALIGNMENT.md`、`TODOS.md`，本文件保留为已实施记录。

## 1. 原则与边界

1. **一切皆插件（能力层）**：能力由预设行 + kernel 插件 + 类型化服务装配；新增能力走新 crate/插件实现 + 工厂注册 + 预设行，不改 kernel/headless/UI 业务分支；删非 critical 行有约定降级或明确错误。
2. **Rust 原生**：对齐 Cordis 中适合 Rust 的语义，用 Rust 机制承载；不引入动态 loader/HMR/npm 安装、cordis fiber、per-agent 动态 Context 覆盖、UI 插件运行时、运行时动态 waterfall、字符串服务注入。
   - **去中心化组合 ≠ 去掉组合根**：保留薄而显式的编译期 composition root；把"大 `Runtime` + 手工服务抽取"收缩为"薄组合根 + 类型化依赖 + 显式所有权分层"。
3. **AI 原生**：日志唯一事实、`fold` 纯函数、证据与事实分离；契约/诊断必须机读可查（schema、`provides/requires`、`build_report`、`plugin_schemas`、`plugin_contracts`），让模型与插件页能看到"谁提供什么、谁依赖什么、为什么降级"；不藏第二份状态。

**明确不做的**：动态插件启停/热替换/HMR、字符串 DI、per-agent 动态 ctx 覆盖、把 kernel/session/fold/core/agent loop 骨架/宿主适配器插件化。

## 2. 现状与差距

> 下面记录的是批次一实施前的现状（保留为决策依据）；依赖已迁移为 ServiceKey，最新落点见 §10。

### 2.1 我们当前（P1–P14 之后）

- `Plugin` trait（`id/requires/optional_requires/provides/schema/apply`）+ 预设行 + `RuntimeFactory` 是装配单位；Service 是 kernel 类型化服务表（`Ctx::provide::<T>`/`require::<T>`，按 `TypeId` 存储）。
- （批次一当时）`standard.toml` 25 行（5 工具 + 20 runtime）；批次三后为 22 行（5 工具 + 17 runtime，四个策略行合并为 `runtime-policy`）。每轮 turn 新建一个 `Runtime` 全量装配；`--preset` 现在也能补丁/停用能力行，能力基线来自 standard。
- 依赖主要按 plugin id（`runtime-provider` / `runtime-tools` 等）；`provides()` 只有 `PtcPlugin` 使用。
- `Runtime` 是一个大结构（[runtime.rs](../crates/drust-runtime/src/runtime.rs)），`from_kernel` 逐个 `.ok_or(MissingService)` 抽取 20 个服务；新增宿主消费能力通常要改 `Runtime` 字段、`from_kernel`、错误行映射、headless/桌面调用点。
- [assemble_with](../crates/drust-runtime/src/runtime.rs) 在 kernel 之前解析 provider、构造 `FsSessionStore`、打开 writer、确定 `session_id`；`runtime-provider`/`runtime-session` 行不拥有自己的构造生命周期，`runtime-session` 是薄壳。
- 基本"一行一服务"（kernel 技术上允许一个插件 provide 多个类型，但当前设计未利用）。

### 2.2 差距（两个层次）

1. **plugin/service 契约未正式化**：依赖图是 plugin id，服务表是类型，`provides()` 休眠；`Kernel::plugin_contracts()` 这类诊断不存在。DSH/Cordis 的核心语义是"plugin 提供 service、消费方依赖 service"，我们可以对齐这个语义，但用 `ServiceKey/TypeId` 而非字符串。
2. **组合仍然中心化**：插件代码独立，但"谁被看见、怎么消费、何时结束"由 `Runtime` 大结构决定；没有 DSH 那种"长期 Context + 插件自主注册 + profile/agent preset 分层激活"的灵活度。这是后续阶段要处理的问题，不是第一批 ServiceKey 的范围。

### 2.3 DSH/Cordis 对照（摘要）

- DSH 的 plugin 是加载/生命周期/配置单位（`apply(ctx, config)` 或 Service 类默认导出）；Service 是 Context 上的具名 API（`ctx.tools`、`ctx.systemPrompt`、`ctx.sessionProjections`、`ctx.slots` 等），按名字 `inject`；一个 plugin 可提供多个服务/工具/事件/UI。
- DSH 有长期 Cordis Context/Fiber、loader/profile/bundle patch、agent preset、可选插件 `inactive/absent` 状态；当前运行中的 `Config.listConfigs` 有 242 条配置条目（含 Host/Client/UI/`include`/preset，非全部_active）。**DSH 没有一个单一大 `Runtime` 对象**。
- 不逐项照搬的原因见 §4 对齐表；可参考项目见 §8。

## 3. 目标设计

### 3.1 Plugin 与 Service 的定义

- **Plugin**：预设行 id（字符串，TOML patch key / `before`/`after` 排序提示）、工厂、配置 schema、`apply` 生命周期与 effect。依赖声明同时使用类型化 `ServiceKey`。
- **Service**：kernel 服务表中的类型化 API（struct / trait object），由插件 `provides()` 声明；消费方按类型 `ctx.require::<T>()` 取用。
- **ServiceKey**：`name: &'static str`（诊断/文档/报告） + `type_id: TypeId`（真正的解析/去重身份）。实现时验证当前 stable 下 `TypeId::of` 的 const 能力；不可则用 `fn() -> TypeId` 字段/每插件返回 `Vec<ServiceKey>`，不改变契约语义。
- **一个插件可提供多个服务**：保留并利用；不为"一行一服务"做强制。
- **行 id 保持字符串**：用于 TOML、patch、排序提示、插件页；**服务依赖只按 `ServiceKey` 解析**。

### 3.2 目标服务契约表（第一批迁移）

| 插件/行 | `provides()` ServiceKey | `requires()`（ServiceKey） | `optional_requires()`（ServiceKey） |
|---|---|---|---|
| `HostPlugin`（内部 `preset-host`） | `ToolHost` | — | — |
| `tool-fs` / `tool-agent` / `tool-shell` / `tool-web` / `tool-run-code` | — | `ToolHost` | — |
| `runtime-provider` | `LlmService`、`ModelInfoService` | — | — |
| `runtime-tools` | `ToolsService` | `ToolHost` | — |
| `runtime-approval` | `ApprovalService` | — | — |
| `runtime-sandbox` | `SandboxService` | — | — |
| `runtime-policy` | `AskerService`、`CompactionService`、`PruneService`、`AutoTitleService` | — | —（行配置 `asker`/`compaction`/`prune`/`auto_title` 开关；旧四个行 id 由迁移层映射） |
| `runtime-team` | `TeamService` | `LlmService`、`ModelInfoService`、`SessionHandle`、`ToolsService`、`ApprovalService`、`SandboxService` | `McpService`、`InterceptorService`、`SubagentHooksService` |
| `runtime-goal` | `GoalService` | — | `SessionService` |
| `runtime-interceptors` | `InterceptorService` | — | — |
| `runtime-prompt` | `PromptService` | — | — |
| `runtime-session` | `SessionService`、`SessionHandle` | `ModelInfoService` | — |
| `runtime-workspace` | `WorkspaceService` | — | — |
| `runtime-telemetry` | `TelemetryService`、`SubagentHooksService` | `ModelInfoService`、`SessionHandle` | — |
| `runtime-ptc` | `PtcService` | `ToolsService` | `TeamService`、`McpService` |
| `runtime-agent` | `AgentService` | `LlmService`、`ModelInfoService`、`ToolsService`、`PromptService`、`ApprovalService`、`SandboxService`、`PruneService` | `TelemetryService`、`AskerService`、`CompactionService`、`AutoTitleService`、`TeamService`、`PtcService`、`McpService`、`InterceptorService` |
| `runtime-projection` | `ProjectionService` | — | — |
| `runtime-mcp` | `McpService` | `ToolHost` | — |
| `runtime-schedule` | `ScheduleService` | — | — |

约定：

- `runtime-agent` **不**硬依赖 `SessionService`：保留删 `runtime-session` 行报 `MissingService { service: "SessionService", row: "runtime-session" }`；`GoalPlugin` 对 `SessionService` 可选。
- 删 `runtime-provider` 行仍由 runtime 入口预检报 `MissingService { service: "LlmService", row: "runtime-provider" }`（阶段 C 改 provider 所有权时重新设计该预检位置）。
- `ToolHost` 是内部 `HostPlugin` 提供的服务；工具行先于 `runtime-tools` 的现有 order hint 保留（是注册顺序，不是服务依赖）。
- 所有服务常量集中：runtime 服务在 `drust-runtime::services`，`ToolHost` 在 `drust-presets::host`；常量为 `ServiceKey`，不是裸 `&str`。
- **条件提供**：`TeamPlugin`（`subagents=false` 时不提供 `TeamService`）、`GoalPlugin`（缺 `SessionService` 时不提供 `GoalService`）可按实例配置返回空 `provides()`；不做会误报的"声明即必须提供"强校验（若要校验先补条件提供语义）。
- 错误与报告：重复提供同一 `TypeId` → `DuplicateService`；缺失硬依赖 → `UnknownRequirement { plugin, missing: name }`；可选缺失仍记 `missing_optional` 且插件照常 apply（保持现有降级语义，不采用 Cordis 的可选 inject 不激活）。

### 3.3 Cordis 语义 → Rust 原生映射

| Cordis 语义 | 本项目做法 | 对齐程度 |
|---|---|---|
| Context 服务容器 | `Kernel`/`Ctx` 类型化服务表；长期资源 `HostServices`，每轮 `TurnContext`（后续阶段） | 对齐容器与作用域概念；身份按类型 |
| Plugin（`apply(ctx, config)` / Service 类） | `Plugin` trait + `RuntimeFactory` + 预设行 | 对齐；编译期注册，无动态 import |
| Service（`ctx.tools` 等） | 类型化 service 值/trait object；`ServiceKey` | 对齐；名字只作诊断 |
| `inject: ['tools']` | `Plugin::requires/optional_requires` 返回 `&'static [ServiceKey]` | 对齐按服务依赖；生产不按 plugin id |
| `ctx.effect` / Fiber 清理 | 每插件 `Scope` + `Ctx::effect`；`Drop`；内核逆序 dispose | 对齐作用域清理；用所有权/RAII，不做动态 fiber 图 |
| 一插件多服务/工具 | `apply` 可多次 `ctx.provide` + 注册工具；`provides` 可多个 key | 对齐 |
| `Config` schema / loader patch | 行配置 struct + schema（当前 `drust-plugin-schema`）+ TOML 多层 merge patch | 对齐契约边界；schema 由类型派生（如 `schemars`）列为后续候选，不在第一批 |
| `ctx.plugin()` 动态挂载/卸载、loader/HMR | `FactoryRegistry` + 预设行 + `Kernel::reload(id, config)` | **不对齐**动态加载/卸载/HMR |
| 可选 inject（缺失时不激活/等待） | 保持 `optional_requires`：缺失记 `missing_optional`，插件照常 apply + `Option`/`ctx.get` 降级 | 部分对齐（用 Rust Option 表达可选，不引入隐式激活状态机） |
| Context 继承 / per-agent `agent.ctx` | 显式 `HostServices/TurnContext/AgentProfile`，`Arc`/trait 句柄 | **不对齐**动态 ctx 覆盖；后续阶段用所有权分层 |
| Events / waterfall | session `EventKind` 闭集 + 类型化 `EventBus` veto + 固定点 `Interceptor` + `RunHooks` | 对齐能力划分；不做动态字符串事件/waterfall |
| Service 类本身可作为 plugin | 一个插件实现并注册一个或多个服务；Service 是类型化 API 值 | 语义对齐即可；Plugin/Service 保持 Rust 分离 |

### 3.4 去中心化组合的目标形态（后续阶段方向，不是第一批）

```text
薄组合根（编译期 RuntimeBuilder / composition root）
  ├── HostServices（长期持有，显式所有权）
  │     provider / session store / approval / sandbox / mcp / schedule / telemetry ...
  └── TurnContext（每轮或每 agent 组装/借用）
        tools / agent loop / team / ptc / goal / interceptors ...
```

- 能力实现独立 crate/插件；依赖用 trait/ServiceKey/构造函数显式注入；可选能力为 `Option`/类型化句柄。
- provider/session 归还插件（阶段 C）；`HostServices`/`TurnContext` 分层（阶段 D）；`Runtime` 最终收缩为薄 facade，新增不涉及宿主 I/O 的能力不需要改 `runtime.rs`。
- **不做** per-agent 动态 Context 覆盖、运行时插件启停/HMR、字符串服务注入。

## 4. Rust 开源参考（语义参考，不直接替换 kernel）

| 项目 | 价值 | 注意 |
|---|---|---|
| [`cordis-rs`](https://github.com/dshbox/cordis-rs)（[README](https://static.crates.io/readmes/cordis-rs/cordis-rs-0.6.2.html)） | 直接移植 DSH 使用的 Cordis 4.x：Context/Service/Inject/Fiber/effect/events/scopes、模块划分（context/events/fiber/effect/registry/service/value） | pre-1.0，README 声明不用于生产；服务/配置/事件用 `Arc<dyn Any>` + checked downcast、字符串服务名；含 loader/HMR 配套 crate |
| [`rutis`](https://github.com/arcships/rutis)（[README](https://static.crates.io/readmes/rutis/rutis-0.25.2.html)） | "Cordis core paradigms in idiomatic Rust"：类型化依赖（`Plugin::Deps`）、类型键服务注册表、依赖驱动 reload、纯 Rust 无 unsafe | 仍 0.x、活跃变化；带动态热更新/reload/fiber 生命周期，超出我们编译期边界 |
| [`shaku`](https://github.com/AzureMarker/shaku) | 编译期 DI 的成熟参考（模块/组件/作用域、derive） | 无插件行、配置 schema、拓扑/生命周期编排 |
| [`rudi`](https://github.com/ZihanType/rudi) | DI 宏与容器易用性参考 | 默认 `inventory` 链接期自动注册；更新停在 2024 左右 |
| [`Bevy`](https://github.com/bevyengine/bevy) | 大型 Rust 项目：`Plugin` trait + `App::add_plugins` + 类型化 `Resource`/系统注入 + `build/ready/finish/cleanup` 生命周期 | ECS 模型；无 Cordis 式按服务名 inject/动态热卸载 |
| [`Tauri v2`](https://github.com/tauri-apps/tauri) | 桌面宿主插件（`setup/on_event/on_drop`）+ 类型化 managed state（`.manage`/`State<T>`）+ 声明式 capability | 插件编译期组装；不解决服务依赖图/日志事实 |
| [`tower`](https://github.com/tower-rs/tower) | `Service`/`Layer` 中间件组合，适合执行器/拦截器层参考 | 不是插件容器/DI 图 |

结论：**没有开源项目可以直接照搬我们的「日志唯一事实 + 编译期插件化 + 类型化服务 + AI 原生」组合**；保留自己的 kernel，借鉴 `cordis-rs`/`rutis` 的服务契约/作用域清理语义，`Bevy`/`Tauri` 的插件生命周期与宿主状态模型，`shaku` 的编译期 DI 组织方式。**不作为依赖引入**，避免引入动态 reload/Any 容器/链接期注册等与边界冲突的机制。

## 5. 明确要做的事

### 批次一（本次实施，审完即开工；2 个提交）

#### T1 kernel：ServiceKey 与服务表契约

- 新增/定义 `ServiceKey` 类型与 `TypeId` 身份；`Plugin` trait 的 `provides/requires/optional_requires` 返回 `&'static [ServiceKey]`，同步文档注释。
- 错误类型：`DuplicateService`；更新 `UnknownRequirement` 文案与文档（字段保持 `{ plugin, missing }`）。
- 测试/设计：先确认 `TypeId::of` 的 const 能力；若不支持则调整实现形式（函数指针或 `Vec<ServiceKey>`），保持契约语义。

#### T2 kernel：按 ServiceKey 解析依赖 + 诊断

- provider 索引按 `TypeId`；硬/可选依赖与拓扑边统一从此解析；排序提示 `before`/`after` 仍按 plugin id。
- 可选缺失记录 `missing_optional` 且照常 apply；硬依赖缺失报 `UnknownRequirement`。
- `Kernel::plugin_contracts()`（id / provides / requires / optional_requires 只读诊断）。
- 测试：合成服务类型 A/B 的硬/可选依赖排序、缺失、重复提供、环/自依赖、旧测试迁移；不保留字符串生产依赖。
- **提交 1**：`refactor(kernel): 以类型化服务契约解析插件依赖`。
- 门禁：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --offline -- -D warnings`、`cargo test --workspace --offline`。

#### T3 runtime / presets：按 §3 表迁移依赖与 provides

- `crates/drust-runtime/src/services.rs`（导出 20 个 runtime 服务 `ServiceKey` 常量）；`ToolHost` key 来自 `drust-presets`。
- `crates/drust-presets/src/host.rs`：`HostPlugin::provides()` → `ToolHost`；`crates/drust-presets/src/tools.rs`：工具行 `requires()` → `ToolHost`。
- `crates/drust-runtime/src/plugin.rs`：20 个 `*Plugin` 补 `provides()`；`requires`/`optional_requires` 从 plugin id 全量迁移为 ServiceKey（按 §3.2 表）。
- 契约测试：standard 的 20 条 runtime 行 provides 与期望表一致且无重复；工具行/runtime-tools/runtime-mcp 依赖 ToolHost；条件提供行为（team/goal）符合当前降级语义；更新删除必需行/删非 critical 行/session/provider 预检测试的断言文本。

#### T4 runtime 薄访问器 + 文档

- `Runtime` 保留现有公共字段兼容；新增 `Runtime::plugin_contracts()` 与类型化只读访问器 `Runtime::service::<T>()`（API 形态实施时定；避免锁跨 await，保持现有字段语义）。
- **不改** provider/session 构造时序、不删字段、不改 `layers_for_runtime`/HostPlugin 挂载/order hint。
- 文档：`ARCHITECTURE.md`（§2.18/§2.28/§2.38/§4 正式定义 Plugin/Service、ServiceKey、诊断、条件提供、与 DSH 边界）、`AGENT.md`（B 系列/§7 服务契约边界）、`docs/DSH-ALIGNMENT.md`（plugin/service 映射与差异、§4.4 追加结论）、`TODOS.md` 更新。
- **提交 2**：`refactor(runtime): 正式化类型化服务契约与依赖声明`。
- 门禁同提交 1；若未改桌面源码不额外要求桌面测试，否则按 AGENT 门禁补跑。

**批次一完成标准**：见 §6。

### 批次二/三（后续方向，先设计评审，不在本次提交）

#### 阶段 C（批次二，已实施）：provider / session 所有权归插件

- 设计草案与决策见 [`PROVIDER-SESSION-OWNERSHIP.md`](PROVIDER-SESSION-OWNERSHIP.md)（2026-12-16 已确认并实施，记录见 §11）。
- `runtime-provider` 行在 `apply` 中解析/构造 `LlmService` 与模型元信息；`runtime-session` 行打开 store/writer 并提供 `SessionService`（含 session_id/writer 访问）；`BuildEnv` 收缩；headless/桌面从 runtime 取 writer。
- 必须先设计并测试：`model.selected` 与 session header 的写入顺序；`RuntimeConfig` 注入 seam 优先级；缺 provider 行预检位置；`FsSessionStore`/`MemorySessionStore` 后端选择与行配置；失败回滚；现有 `MissingService`/session/桌面/headless 测试保持。
- 可能拆 provider、session 两个提交；单独设计文档（ADR）后再动代码。

#### 阶段 D（批次三）：HostServices / TurnContext 与能力组合

- 先写 ADR：`HostServices`（长期持有）与 `TurnContext`（每轮/每 agent）的所有权边界、配置热重载、Scope 清理、取消令牌、并行会话隔离。
- 后续可选（按收益/成本排序）：
  1. `Runtime` 收缩为薄 facade，宿主从专用字段迁到 `service::<T>()`/trait 句柄；
  2. capability preset/inactive 行（保持静态：builder/feature/`Option`），让 preset 可选择能力组合，而不只是工具行；
  3. 行合并/下沉（ServiceKey 后允许一插件多服务）：合并纯策略行（asker/compaction/prune/auto-title）、评估 session/projection/tools 薄壳下沉；保留删行降级/报错语义与旧行 id 迁移方案。
- 禁止：per-agent 动态 ctx 覆盖、运行时插件启停/HMR、字符串服务注入、把 kernel/session/fold/agent loop 骨架插件化。

## 6. 验收标准

**批次一（必须）**

- [x] 提交 1、2 各自单独通过根门禁（fmt/clippy/test --workspace --offline）。
- [x] `Plugin` 依赖方法为类型化 `ServiceKey`；kernel 按 `TypeId` 解析；重复提供/缺失有明确错误；排序提示仍按行 id。
- [x] 所有 runtime 插件按 §3.2 表声明 `provides`；生产 runtime/工具行不再按 `runtime-*` plugin id 声明依赖（order hint 除外）。
- [x] `Kernel::plugin_contracts()`、`Runtime::plugin_contracts()`/`Runtime::service::<T>()` 可用；现有 `Runtime` 公共字段与字段行为不变。
- [x] 行 id、预设 TOML、schema、事件、日志/fold/证据不变量、B7 审批顺序、B19 PTC 默认关、拦截链审计、非 critical 行降级、`MissingService` session/provider 语义无回归。
- [x] 文档同步完成；未引入动态加载/HMR/字符串 DI/第二套 agent loop。

**后续批次（另行验收）**

- [ ] 阶段 C/D 均有独立设计记录并获确认后才实施；每项有对应测试与迁移/回滚说明。

## 7. 风险与回滚

- **kernel 依赖签名变更**是源码级 breaking：所有 `Plugin` 实现（runtime/presets/kernel tests）必须同一提交内迁移；无外部发布 API 承诺，但需更新 docs。
- **错误文本/字段变化**会影响现有测试断言：逐项更新并保留 `UnknownRequirement` 字段兼容与 `MissingService { service, row }` 行为。
- **条件提供**若误做强制校验会破坏 `runtime-team` 关闭/goal 降级；第一批不做强校验。
- **事件/日志/JSONL 格式不变**；`fold`/证据不变量不变；`plugin_contracts` 只是诊断，不落日志。
- 回滚：两个提交独立；如批次二发现问题可 revert 提交 2 而不回退 kernel 契约测试（或整体 revert 两个提交）。

## 8. 实施前细节确认（不阻塞方向）

1. `TypeId::of` 的 const 能力（Rust 1.99）：不支持则用函数指针/`Vec<ServiceKey>`，保持契约语义。
2. `Runtime::service::<T>()` 返回 `Option<&T>`、`Option<Arc<T>>` 还是 trait 句柄；需避免锁跨 await，保持现有字段行为。
3. 是否保留 legacy 字符串 `requires` 过渡 API：默认**不保留**；若保留仅作 legacy 且生产插件不使用。
4. 服务名/错误文案以 Rust 类型名为准（`ApprovalService`），行 id 保留 `runtime-approval`；二者不混用。
5. 条件提供在 `provides()` 中的表达细节：优先按实例配置返回空，不做 post-apply 校验。
6. 批次二设计需先确认 `model.selected`/session header 时序与注入 seam 优先级。

## 9. 相关但不在本计划范围的改进候选

来自同一轮三原则复盘的观察，另行排期（不要混入批次一）：

- **AgentLoop 协议硬编码**：`goal` 代答、`asks_user`、plan-mode 只读门禁、`effect_event` 字符串映射在 [runner.rs](../crates/drust-agent/src/runner.rs)；考虑类型化 `Tool` 元数据/协议 handler 服务，不塞通用拦截链。
- **`ToolEffect` 类型化/校验**：[tool.rs](../crates/drust-tools/src/tool.rs) 的字符串 kind + 未匹配仅 `tracing::warn`，日志可能缺事实；考虑类型化 effect、严格校验/明确失败。
- **拦截器审计可见性**：`interceptor.applied`/`interceptor.denied` 已落盘但当前无投影/stream/UI 消费者。
- **能力 provenance**：`SessionHeader` 只记 preset/model，实际插件行/`missing_optional`/`BuildReport` 未进会话证据；可考虑脱敏后的能力清单摘要（不落 api_key/base_url）用于重放/评测/排障。
- **类型化插件错误与 eval 装配一致性**：`ApplySource(String)` 丢失结构化错误链；`drust-eval` 直接用 `AgentLoopFactory` 拼 `AgentSpec`，不等价于完整 runtime 策略组合；另行评估。

## 10. 实施记录（2026-12-16）

批次一已完成，最终实现与计划的差异/落点：

- **提交拆分**：`refactor(kernel): 以类型化服务契约解析插件依赖` 包含 T1–T3 与必要的全仓 `Plugin`
  签名迁移（类型签名变更是 workspace 级 breaking，无法单独提交 kernel 而保持门禁全绿），并在同提交
  加上 `Runtime::plugin_contracts()` 以支撑契约测试；第二个提交 `refactor(runtime): 正式化类型化服务契约与依赖声明`
  包含 `Runtime::service::<T>()` 与全部文档。
- **MSRV 1.85**：`TypeId::of` 在 MSRV 下不是 const（clippy 报稳定版本 1.91）；按计划改用
  `ServiceKey { name, type_id: fn() -> TypeId }`，`ServiceKey::of::<T>(name)` 仍是 `const fn`，
  静态切片/常量可继续使用；接口语义与计划一致。
- **解析实现**：只按 `ServiceKey` 的 `TypeId` 解析，不再支持按 plugin id 的依赖回退；
  `before`/`after` 仍按行 id。同一插件重复声明同一 key 忽略，不同插件重复提供同一 `TypeId` 报
  `DuplicateService { service, providers }`。
- **诊断 API**：`Kernel::plugin_contracts()` / `Runtime::plugin_contracts()` 返回 `PluginContract`
  快照（`Runtime` 版本包含内部 `HostPlugin`）；`Runtime::service::<T>()` 返回 `Option<Arc<T>>`
  （与 `Kernel::get` 同形），`Runtime` 既有专用字段全部保留兼容。
- **验证**：`crates/drust-kernel/tests/contract.rs`、`crates/drust-runtime/tests/contracts.rs`、
  既有 runtime 删行/降级与 headless/CLI/桌面测试；根 workspace fmt/clippy/test 全绿。
- **后续**：批次二/三保持本文 §5 方向，需单独设计评审后再实施；未在本批改动 provider/session
  构造时序、Runtime 专用字段、runtime 行数或任何事件/日志格式。

## 11. 批次二实施记录（2026-12-16）

批次二按 ADR 最完整方案实施（D1/D2 确认、D3–D8 取完整实现）：

- **新服务契约**：`ModelInfoService`（provider 标签 + 模型名，不含密钥/端点）、`SessionHandle`
  （session_id + 一次性 writer 槽）、`SubagentHooksService`（子会话 hooks 工厂）；`runtime::services`
  常量与 `Plugin::provides`/`requires`/`optional_requires` 同步。
- **Provider**：`ProviderFactory` 解析并构造 provider（注入实例 > 行配置 > `provider_spec` 不变），
  `ProviderPlugin` 提供 `LlmService` + `ModelInfoService`；`Runtime::assemble_with` 不再解析 provider
  或改写 `RuntimeConfig.provider_spec/model`；`AgentPlugin`/`TeamPlugin`/`TelemetryPlugin`/`SessionPlugin`
  在 apply 时读取 `ModelInfoService`（agent/team 还读取 `LlmService`/`SessionHandle`）。
- **Session**：`SessionFactory` 解析 `SessionRowConfig { backend: fs|memory }`；`SessionPlugin::apply`
  按 `RuntimeConfig.session_store` 注入 > 行 `backend` > fs 选择 store 并打开会话，提供
  `SessionService` + `SessionHandle`；`Runtime::from_kernel` 从 handle 取 writer，
  `take_session_writer` 仍一次性；`runtime-session`/`runtime-provider` 行缺失仍由结构预检按
  `MissingService { service, row }` 报错。
- **错误传播**：Session 打开失败经 `KernelError::Apply` 携带原始 `RuntimeError`（同 id 的 Apply 由
  kernel 保留），`Runtime` 还原 `UnknownSession`/`InvalidSessionId`/`Session` 变体；`KernelError::Apply`
  的其他失败路径保持既有形状。删除了不再可达的 `RuntimeError::MissingSessionId`。
- **BuildEnv**：收缩为 `{ config, providers }`；`TeamPlugin`/`TelemetryPlugin` 的 hooks 通过服务读取，
  `RuntimeConfig.subagent_hooks` 仍为宿主优先级；`TelemetryPlugin` 提供 `SubagentHooksService`。
- **测试**：新增 `crates/drust-runtime/tests/session_ownership.rs`（memory 后端、注入 store 优先、
  provider 模型信息、缺少/非法 resume 的 RuntimeError 保持、未知后端、一次性 writer、宿主 hooks 优先）；
  更新 `runtime/tests/contracts.rs` 与 `assemble.rs`；根 workspace、headless/CLI 与桌面测试通过。
- **未做/后续**：批次三 HostServices/TurnContext 分层、`Runtime` 收缩、capability preset/inactive 行、
  纯策略行合并；本批未改 runtime 行 id/数量、预设 TOML、session JSONL/事件格式，未引入动态加载/HMR。

## 12. 批次三实施记录（进行中）

### 12.1 Runtime 薄 facade（已实施）

- `Runtime` 现在只持有 `kernel` 与 `writer`；移除了 agent/provider/tools/approval/sandbox/asker/
  compaction/prune/auto_title/system/turn_context/session/telemetry/projection/mcp/team/ptc/
  workspace/goal/schedule 等专用字段。
- 宿主入口：`Runtime::service::<T>() -> Option<Arc<T>>`、`Runtime::require::<T>(service, row)`、
  `Runtime::hooks()`、`Runtime::mcp_host()`、`Runtime::take_session_writer()`、`Runtime::build_report()`、
  `Runtime::plugin_schemas()`、`Runtime::plugin_contracts()`；从 kernel 服务表按类型取用。
- headless 运行路径（run/resume/scheduled/goal/workspace）与全部 runtime 测试已迁移到服务访问；
  必需服务检查保留在 `from_kernel`，缺服务仍报 `MissingService { service, row }`。
- 提交：`refactor(runtime): 将 Runtime 收缩为薄 facade`；文档同步见 `ARCHITECTURE.md` §2.18/§2.40/§4.3、
  `AGENT.md` B25、`docs/DSH-ALIGNMENT.md`。
- 后续：HostServices/TurnContext 长期分层、纯策略行合并/薄壳下沉仍待实施（capability preset/inactive 行
  已在 §12.2 完成）。

### 12.2 capability preset / inactive 行（已实施）

- `BundleEntry.inactive: Option<bool>`（`#[serde(default)]`）三态合入：未写继承，`Some(true)` 停用，
  `Some(false)` 后层重新启用；`Bundle::merged`、`Bundle::assemble`、`Runtime::assemble_with`、
  `Preset::tool_rows`/`tool_registry` 都跳过 inactive 行；inactive critical 行也不要求工厂。
- 非 standard 预设的完整层（runtime + tool 行 + 用户层）叠加在 **core runtime 基线**上：
  预设可补丁 runtime 行配置、追加行，或用 `inactive = true` 停用基线能力；工具行仍由选中预设决定。
  standard 自己写全 17 条 runtime 行（含可选能力）；minimal 只继承 core 10 条 runtime 行 +
  文件工具，不再把 standard 的 team/goal/interceptors/workspace/ptc/mcp/schedule 一起装出来。
  因此 `--preset` 不再只能换工具行。
- `PluginRow.inactive` 与 `PluginReport.inactive` 暴露给清单；inactive 行保留展示（runtime 行仍可带
  schema）但不进入 applied/skipped/error；`save_plugin_patch` 写回时保留 inactive/before/after。
- 测试：`drust-kernel` bundle 单测（三态合入、跳过 inactive critical 行）、`drust-presets` 的
  `preset.rs`/`inventory.rs` 测试、`runtime/tests/capability_presets.rs`（停用/重新启用、必需行缺失语义、
  minimal 预设停用 team + 把 session 切到 memory、工具仍为文件工具）。
- 提交：`feat(presets): 支持能力预设与 inactive 行`（代码/测试）与文档同步。
- 限制/后续：内置 minimal 已改为 core runtime 基线；桌面插件页尚未加 inactive
  开关（`apps/desktop` 有在途改动，后端字段已就绪）；HostServices/TurnContext 运行时分层已在 §12.3
  实施，行合并仍待实施。

### 12.3 HostServices / TurnContext（已实施，运行时层）

- ADR：`docs/HOST-TURN-OWNERSHIP.md`。新增 `crates/drust-runtime/src/host.rs`：
  `HostServices`（长期句柄）、`Host`（长期持有并 `turn` 构建下一轮）、`TurnContext`（`Runtime` 的
  薄包装，`Deref`/`DerefMut`），`Runtime::host_services()`；根导出三个类型。
- 长期句柄：provider + `ModelInfoService`、`SessionStore`、MCP 宿主、`ScheduleService`、拦截器注册表、
  提问通道、子会话 hooks；全部经 `HostServices::from_runtime` 从正常装配的服务表提取。
- 每轮重建：kernel、writer、工具表、agent、team、PTC、goal、workspace、遥测；`take_session_writer`
  仍一次性。并行会话各自持有 Host。
- 注入缝：`RuntimeConfig.model_info`（与注入 provider 配套，保持 provider kind/模型元信息）与
  `RuntimeConfig.mcp_service`（`McpPlugin::from_service` 复用连接、重建本轮工具快照；`mcp = false`
  不复用）；其余复用 `provider`/`session_store`/`schedule_service`/`interceptors`/`asker`/
  `subagent_hooks`。`HostServices::apply` 优先于目标配置同名普通字段。
- 测试：`runtime/tests/host_services.rs`（provider/model 元信息/内存 store 跨轮复用、旧/新会话读回、
  schedule/interceptor/asker/hooks 注入、MCP 注入、Runtime 访问器）；`cargo clippy`/`cargo test` 全绿。
- 未做/边界：headless 已用 `SessionHost` 接入（单轮 API 保留包装）；桌面宿主生命周期接入需要改
  在途的 apps/desktop（未触碰），CLI 一次性进程无复用收益；不做 HMR/动态 loader/per-agent Context。
- 提交：`feat(runtime): 增加 HostServices 与 TurnContext 分层`（代码/测试/ADR）与文档同步。

### 12.4 纯策略行合并（已实施）

- 四个上下文策略行（asker/compaction/prune/auto-title）合并为一条 `runtime-policy` 行，新增
  `PolicyPlugin`（一插件四服务）与 `PolicyRowConfig { asker?, compaction?, prune?, auto_title? }`
  （缺省全部启用）；行配置开关为 false 时不 provide 对应服务，`provides()` 返回实际启用集合；
  `prune=false` 仍由 kernel 报 `UnknownRequirement { plugin: "runtime-agent", missing: "PruneService" }`。
- 旧行 id 迁移：`drust-presets::normalize_legacy_layers`（`layers()`/`layers_with_paths()` 自动调用，
  也导出给直接 `assemble_with` 的调用方）在合并前把 `runtime-asker`/`runtime-compaction`/
  `runtime-prune`/`runtime-auto-title` 层转换为 `runtime-policy` 的配置开关：旧行 `inactive = true` →
  开关 `false`，否则 `true`；同层与已有 `runtime-policy` 合并并保持首个位置。`inventory` 因此展示
  迁移后的行；`Runtime::assemble_with` 对直接传入的原始层也调用同一迁移（幂等）。
- 旧公开插件类型（`AskerPlugin`/`CompactionPlugin`/`PrunePlugin`/`AutoTitlePlugin`）与旧 schema
  登记保留做直接兼容；standard 不再写它们。`drust-plugin-schema` 新增 `runtime-policy` schema，旧
  schema 标记为迁移/兼容；standard 行数 25→22（17 active runtime 行）。
- 测试：`runtime/tests/policy_rows.rs`（四服务与开关、`prune=false` 的 `UnknownRequirement`、旧用户层
  迁移）、`presets/tests/preset.rs`（旧行层归一化）、`presets/tests/inventory.rs`（旧行在清单迁移）、
  既有 layers/contracts/schema/services 测试更新；全门禁与桌面测试通过。
- session/projection/tools 薄壳下沉评估结论：暂不合并。`runtime-session` 拥有 session store/open/writer
  生命周期与模型元信息依赖；`runtime-projection` 是无状态纯视图服务；`runtime-tools` 是工具行收口点。
  三者删行降级/依赖边界清晰，合并会混淆生命周期与失败语义，收益低于成本；保留独立行，后续如有
  实际使用痛点再做迁移。桌面/CLI 仍未持有 Host。

### 12.5 minimal core runtime 基线（补丁）

- 问题：非 standard 预设原先继承 standard 的全部 runtime 行，因此 `minimal` 仍装配 17 条 runtime
  行（team/goal/workspace/telemetry/ptc/mcp/schedule 等），只有工具行不同。
- 修正：`Runtime::build` 对非 standard 预设只继承 `CORE_RUNTIME_ROWS` 的 10 条基线
  （provider/tools/approval/sandbox/policy/prompt/session/telemetry/agent/projection）；standard
  仍写全 17 条（含可选能力）；selected 预设/用户层可追加、补丁或停用。`minimal` 现在装配
  10 条 core runtime + 1 条 tool-fs（共 11 条行），可选能力服务均为 None。
- 测试：`runtime/tests/capability_presets.rs::minimal_preset_only_inherits_the_core_runtime_rows`；
  `presets/minimal.toml` 注释同步。保持 Rust 原生/编译期装配，不引入动态加载。

# Provider / Session 所有权归插件设计（批次二 ADR，已实施）

> 状态：**已确认并实施**（2026-12-16；D1/D2 接受推荐，D3–D8 按最完整方案实现）。属于
> `docs/SERVICE-CONTRACT-PLAN.md` 批次二（阶段 C）；实施记录见 §5。
> 目标：让 `runtime-provider` 与 `runtime-session` 真正拥有自己的构造与生命周期，把
> `Runtime::assemble_with` 从「kernel 前预构造 provider/session」改为「插件在 apply 中构造并提供服务」。

## 0. 现状（为什么需要这一批）

`crates/drust-runtime/src/runtime.rs` 的 `assemble_with` 目前按以下顺序工作：

1. 解析 `RuntimeConfig.provider_candidates()`；
2. 在 kernel 之前调用 `provider_from_row` / `resolve_provider` 解析 provider，得到 `provider_label`、
   `effective.provider_spec`、`effective.model`；
3. 在 kernel 之前构造 `FsSessionStore::from_config(provider_label, model)`，`session.open(...)` 得到
   `SessionWriter` 与 `session_id`；
4. 把 `provider` / `session` / `session_id` / `subagent_hooks` 放进 `BuildEnv`，再构建所有插件；
5. kernel 装配完成后，`Runtime::from_kernel` 接收 `SessionWriter`（供 MCP 事件等使用），调用方通过
   `Runtime::take_session_writer()` 取走；`Runtime::session` 是预构造的 `SessionService`。

因此：
- `runtime-provider` 行实际上不解析/创建 provider，`ProviderFactory` 只安装 `env.provider`；
- `runtime-session` 行只是把预构造的 `SessionService` 放回服务表；文件/内存后端、header 与
  `model.selected` 写入都由宿主在插件前完成；
- `TeamPlugin`、`TelemetryPlugin`、`AgentPlugin` 在 factory 阶段依赖 `RuntimeConfig` 里已被宿主
  填好的 `model` / `session_id` / `subagent_hooks`；`BuildEnv` 因此携带了大量预构造对象；
- 新增「provider/session 之外的构造能力」仍要理解并复制 `assemble_with` 的顺序。

`docs/SERVICE-CONTRACT-PLAN.md` 阶段 C 的目标是把这些所有权归还插件；本文件是该阶段的设计与
决策记录。

## 1. 目标与非目标

**目标**

- `runtime-provider`：工厂解析并构造 provider，`apply` 提供 `LlmService` 与模型元信息服务；宿主不再
  在 kernel 前解析 provider。
- `runtime-session`：工厂准备会话配置，`apply` 打开 store/writer 并提供 `SessionService` 与
  `SessionHandle`（session_id + writer 入口）；宿主不再在 kernel 前打开会话。
- `BuildEnv` 收缩为工厂真正需要的输入（至少 `config` + `providers`；不再携带 provider/session/
  session_id/subagent_hooks 预构造对象）。
- 保留现有 `Runtime::build` / `assemble_with`、`Runtime` 公共字段、`Runtime::take_session_writer`、
  `Runtime::service` / `plugin_contracts` 与 `MissingService { service, row }` 的对外行为。
- 保留事件顺序与日志事实：`model.selected` 仍是新会话打开后的第一条事件（header 之后）；
  `session` header 的 cwd/preset/origin 不变；`mcp.server` 等事件仍按现有顺序落盘。
- 保持 Rust 原生与 AI 原生：类型化 `ServiceKey`、无字符串注入、无动态 loader/HMR；服务可机读诊断。

**非目标**

- 不改 runtime 行 id、预设 TOML、`tool-*` 行、session JSONL schema/事件种类。
- 不引入长期宿主 kernel / 每 agent 动态 Context / HMR；这些属于批次三。
- 不强制合并 runtime 行或重排 preset；只调整 provider/session 的所有权与装配流程。
- 不改 `RuntimeConfig` 中已有的 provider 注入、审批、工具、telemetry、team 等语义（除新增
  provider/session 相关服务/注入 seam）。

## 2. 推荐方案（已采纳）

### 2.1 新增服务契约

| 服务 | 提供方 | 内容 | 消费者 |
|---|---|---|---|
| `ModelInfoService`（新） | `runtime-provider` | `provider_label: String`、`model: String`（**不含** api_key / base_url） | `runtime-session`、`runtime-agent`、`runtime-team`、`runtime-telemetry` |
| `SessionService`（已有） | `runtime-session` | 现有 store `open/read/fold` API | `runtime-goal`（可选）、`Runtime.session`、宿主 |
| `SessionHandle`（新） | `runtime-session` | 当前 `session_id` + 可被宿主取走的 writer 槽（`take_writer()`） | `Runtime::take_session_writer`、`runtime-team`（取 parent id）、`runtime-telemetry`（取 session id） |
| `SubagentHooksService`（新，可选） | `runtime-telemetry` | 子会话 `HooksFactory`（仅在 telemetry 行存在且宿主未注入 `RuntimeConfig.subagent_hooks` 时提供） | `runtime-team`（可选依赖，取子代理 hooks） |

备选：不新增 `ModelInfoService`，扩展 `LlmService` 或把 model 留在 `RuntimeConfig`。推荐新增服务：
保持 `LlmService` 单一职责（只包 `Arc<dyn LlmProvider>`），不把模型/诊断字段塞进 provider trait 对象；
同时让消费方从服务表而不是被宿主修改过的 `RuntimeConfig` 读取有效模型信息。

`SessionHandle` 的 writer 必须是**一次性取走**的槽（例如 `Arc<Mutex<Option<SessionWriter>>>` 或
等价类型），避免 clone 出两个 writer 破坏单写者不变量；`SessionService` 继续只负责 store 操作，
不暴露 writer。

### 2.2 Provider 所有权

`ProviderFactory::build`：

1. 读取本行 `ProviderRowConfig`；
2. 使用与当前 `provider_from_row` / `resolve_provider` 相同的优先级：**注入实例
   (`RuntimeConfig.provider`) > 行配置字段 > `RuntimeConfig.provider_spec`**；注入实例存在时忽略行
   配置并保留现有 `tracing::warn!`；
3. 需要构建时用 `env.providers`（`RuntimeConfig.provider_candidates()`）解析 kind/model/base_url/api_key；
   `ProviderPlugin` 持有已构造的 `Arc<dyn LlmProvider>`、`ModelInfo` 与 schema；
4. `ProviderPlugin::apply` 提供 `LlmService` 与 `ModelInfoService`（`provides()` 两个 ServiceKey）；
5. 删除 `assemble_with` 中的 provider 解析与 `effective.provider_spec` / `effective.model` 改写；
   `RuntimeConfig` 本身不再被宿主“修正”，有效模型从 `ModelInfoService` 读取。

消费方迁移：

- `runtime-agent`：`AgentPlugin` 在 `apply` 时从 `ModelInfoService` 取模型名构建 `AgentSpec`（`AgentLoopFactory` 不变）；无该服务时退回 `RuntimeConfig.model` 的兼容值仅在旧测试/手工 kernel 中保留。
- `runtime-team`：在 `apply` 时从 `ModelInfoService` 取模型名、从 `LlmService` 取 provider，构造子代理
  `SubagentHost`；不再在 factory 阶段克隆 `env.provider`。
- `runtime-telemetry`：在 `apply` 时从 `ModelInfoService` + `SessionHandle` 构造遥测 hooks；不再在
  factory 阶段依赖 `env.session_id`/`env.provider`。
- `runtime-session`：在 `apply` 时从 `ModelInfoService` 取 header 与 `model.selected` 所需的
  provider label/model（见 2.3）。

### 2.3 Session 所有权

`SessionPlugin`：

1. 由 `SessionFactory` 持有会话配置（`RuntimeConfig` 的 data_dir/cwd/preset/session_origin/sessions_dir，
   以及可选的注入 store）；`apply` 需要 `ModelInfoService`；
2. 默认构造 `FsSessionStore::from_config(config, model_info.provider_label, model_info.model)`；
   如宿主注入了 `SessionStore`（见 D3），使用注入的 store（其 header 字段由注入者负责）；
3. 调用 `store.open(&data_dir, config.session_id.as_deref())`，得到 `SessionWriter` 与 `session_id`：
   - 新建会话时 `open` 仍写入 header 与 `model.selected`（保持现有 store 行为与事件顺序）；
   - 恢复已有会话时行为不变（`InvalidSessionId` / `UnknownSession` 错误保持）；
4. 提供 `SessionService(store)` 与 `SessionHandle { session_id, writer_slot }`；
5. `Runtime::from_kernel` 从 `SessionHandle` 取 writer（或提供 `Runtime::take_session_writer` 委托给
   handle 的槽）；不再由 `assemble_with` 预打开 writer；
6. `Runtime` 不再需要 `effective.session_id`/预构造 writer；`session`/`writer` 的来源统一是服务表。

内部顺序：

- 标准依赖边：`runtime-session` 需要 `ModelInfoService`（由 provider 提供）；`runtime-agent` /
  `runtime-team` / `runtime-telemetry` 在 apply 读取模型信息与会话句柄；`runtime-goal` 保持对
  `SessionService` 可选；`runtime-mcp` 状态事件仍在 `from_kernel` 或装配结束后写入 writer（不变）。
- 需要保持 `model.selected` 在 header 后第一条事件；需新增/调整测试覆盖新会话顺序、恢复会话、删行错误。

### 2.4 `BuildEnv` 与错误语义

推荐 `BuildEnv` 收缩为：

```rust
pub struct BuildEnv {
    pub config: RuntimeConfig,          // 仍含原始配置（行配置由各工厂叠加）
    pub providers: ProviderRegistry,    // provider 候选表
    // 删除 provider/session/session_id/subagent_hooks 等预构造字段
}
```

`Runtime::assemble_with` 保留对**结构性必需行**的快速预检（与当前 provider 预检同类）：

- 没有 `runtime-provider` 行 → `RuntimeError::MissingService { service: "LlmService", row: "runtime-provider" }`；
- 没有 `runtime-session` 行 → `RuntimeError::MissingService { service: "SessionService", row: "runtime-session" }`。

这样保持现有错误变体/行映射与测试，不因 kernel 的 `UnknownRequirement` 抢先改变错误形状。预检只
检查行是否存在，不构造 provider/session；真正构造仍由插件完成。需确认是否接受这两个结构性预检
（替代方案：让 kernel 直接报 `UnknownRequirement`，会改变现有测试与错误语义，不推荐）。

`Runtime::from_kernel` 缺服务时仍用 `RuntimeError::MissingService { service, row }`；`take_session_writer`
仍只成功一次，重复调用仍报 `MissingSessionWriter`。

### 2.5 子代理 hooks / telemetry

当前 `subagent_hooks` 在 `Runtime::assemble_with` 用 `has_telemetry` 提前构造，供 `TeamPlugin` 使用。
迁移后：

- `TelemetryPlugin` 在 apply 时用 `ModelInfoService` + `SessionHandle` 构造主遥测服务；若存在
  `RuntimeConfig.observer` 仍按现有顺序组合（内置遥测在前、observer 在后）。
- 子代理 hooks 工厂：telemetry 行存在且宿主没有注入 `RuntimeConfig.subagent_hooks` 时，由
  `TelemetryPlugin` 提供 `SubagentHooksService`；`TeamPlugin` 通过可选 `ServiceKey` 读取；宿主
  `RuntimeConfig.subagent_hooks` 仍优先；telemetry 行缺失时保持无子代理遥测。若认为该服务过重，
  备选方案是 `TeamPlugin` 继续通过 `RuntimeConfig` 获取宿主 hooks，并仅对 telemetry 自动 hooks 走
  `SubagentHooksService`（D7）。

## 3. 已确认的决策

> 推荐列在每项前面；如果全部接受，可直接回复「按推荐方案做」。

- **D1 范围/顺序**：现在做批次二（provider/session 所有权），批次三（HostServices/TurnContext、
  capability preset、行合并）等 C 完成后再单独确认。**推荐：是**；C 内 provider 与 session 因
  `model.selected`/header 顺序强耦合，作为同一个协调批次设计，内部按实现需要拆提交（可能 1–2 个），
  不再强行先单独迁 provider 或 session。
- **D2 新增服务契约**：新增 `ModelInfoService`（provider label + model，不含密钥/URL）与
  `SessionHandle`（session_id + 一次性 writer 槽）；遥测按 D7 决定是否新增 `SubagentHooksService`。
  **推荐：接受**（保持 `LlmService`/`SessionService` 的单一职责；符合类型化服务契约）。
- **D3 会话存储注入/后端**：第一批 C 中 `runtime-session` 默认仍用 `FsSessionStore`；新增一个
  `RuntimeConfig.session_store: Option<Arc<dyn SessionStore>>` 作为宿主/测试注入缝（memory store 不再
  只是测试里单独使用）。**是否同时把 `backend = "fs" | "memory"` 做成 runtime-session 行配置？**
  **推荐：先只做注入缝**；行配置后端留到后续（memory 的跨轮/跨 runtime 生命周期语义未定）。
- **D4 错误语义**：保留 provider/session 行缺失时的
  `RuntimeError::MissingService { service: "LlmService"|"SessionService", row: ... }`；通过在
  `assemble_with` 做结构性行预检实现，而不是让 kernel 先报 `UnknownRequirement`。
  **推荐：保留**；`runtime-agent` 继续不硬依赖 `SessionService`，`runtime-goal` 保持 session 可选。
- **D5 provider 优先级**：保持 **注入 `RuntimeConfig.provider` 实例 > provider 行配置 > `provider_spec`**；
  注入实例存在时忽略行配置并保留 warn；`ModelInfoService` 对注入实例使用 `provider.name()` +
  `RuntimeConfig.model`。**推荐：保持**。
- **D6 兼容/提交**：保留 `Runtime` 现有公共字段、`take_session_writer`、`Runtime::build/assemble_with`
  与 `Runtime::service`/`plugin_contracts`；不改行 id、预设文件、session JSONL/事件种类；C 完成后按
  需单独更新 `ARCHITECTURE.md`/`AGENT.md`/`DSH-ALIGNMENT.md`/TODOS/本 ADR 状态。
  **推荐：接受**。
- **D7 telemetry/team 的 hooks 归属**：由 `TelemetryPlugin` 在 apply 时构造主遥测并（在无宿主注入时）
  提供 `SubagentHooksService` 给 `TeamPlugin` 可选读取；宿主 `RuntimeConfig.subagent_hooks` 仍优先。
  **推荐：接受**；否则需要保留一部分 `assemble_with` 预构造逻辑，所有权不完整。
- **D8 是否在本批顺带做批次三内容**：不做 `HostServices`/`TurnContext`、长驻宿主 kernel、capability
  preset、runtime 行合并；只做 provider/session 所有权与必要的服务/工厂调整。**推荐：是**（批次三
  另起 ADR）。

## 4. 实施预览（确认后执行）

1. 新增 `ModelInfoService`、`SessionHandle`、`SubagentHooksService`（若 D7 接受）的类型与
   `ServiceKey` 常量；扩展 `Plugin::provides` 契约与测试。
2. 重写 `ProviderFactory` / `ProviderPlugin`：解析/构造 provider，提供 `LlmService` + `ModelInfoService`；
   移除 `assemble_with` 的 provider 预解析；迁移 `AgentPlugin`/`TeamPlugin`/`TelemetryPlugin` 到 apply
   时读取服务；保留 provider 优先级测试（`runtime/tests/providers.rs`）。
3. 重写 `SessionFactory` / `SessionPlugin`：apply 中打开 store/writer，提供 `SessionService` +
   `SessionHandle`；移除 `assemble_with` 的 session 预构造；`Runtime::from_kernel`/`take_session_writer`
   改从服务表取 writer；保留/新增 session 事件顺序、resume、错误语义测试。
4. 收缩 `BuildEnv`，清理 `env.provider/session/session_id/subagent_hooks` 引用（含 telemetry/team）。
5. 文档：`ARCHITECTURE.md`（§2.18/§2.27/§4.3）、`AGENT.md`、`docs/DSH-ALIGNMENT.md`、`TODOS.md`、
   本 ADR 状态；每个提交跑根门禁（fmt/clippy/test --workspace --offline）；未改桌面源码则不额外跑
   桌面测试，若影响桌面调用则按门禁补跑。

**验收方向**：provider/session 不再在 `assemble_with` 中构造；插件 `apply` 真正拥有构造与失败；现有
runtime/headless/desktop 行为与事件顺序回归全绿；无字符串 DI/动态加载/HMR；新增服务在
`Runtime::plugin_contracts()` 可见，`Runtime::service::<T>()` 可取。

## 5. 实施记录（2026-12-16）

决策结果与落地：

- **D1/D2**：接受推荐；provider/session 作为同一个协调批次实施，新增
  `ModelInfoService`、`SessionHandle`、`SubagentHooksService` 三个类型化服务。
- **D3**：按最完整方案同时做了 `RuntimeConfig.session_store` 注入缝与 `runtime-session` 行配置
  `backend = "fs" | "memory"`（注入优先于行配置；memory 仅当前 runtime 进程内有效，跨轮共享由宿主
  注入同一 store）。`drust-plugin-schema` 的 `runtime-session` schema 与 `SessionRowConfig`
  对齐并有测试。
- **D4**：保留 provider/session 行缺失的 `RuntimeError::MissingService { service, row }`（装配入口
  结构性行预检）；会话打开失败由 `SessionPlugin` 以 `KernelError::Apply` 携带原始
  `RuntimeError`，kernel 保留同 id 的结构化 Apply，runtime 还原 `UnknownSession` /
  `InvalidSessionId` / `Session` 等原始变体。`TeamPlugin` 不再在 factory 阶段校验 session id；
  缺失 session 的处理由结构预检与会话打开错误承担。移除了不再可达的 `RuntimeError::MissingSessionId`。
- **D5**：provider 优先级保持注入实例 > 行配置 > `provider_spec`；注入实例存在时忽略行配置并 warn；
  `ModelInfoService` 对注入实例用 `provider.name()` + 配置模型名。
- **D6**：`Runtime` 公共字段/`take_session_writer`/`build`/`assemble_with`/`service`/
  `plugin_contracts` 保持；未改行 id、预设 TOML、session JSONL/事件格式、runtime 行数。
- **D7**：`TelemetryPlugin` 在 apply 构造遥测并始终提供 `SubagentHooksService`（宿主
  `RuntimeConfig.subagent_hooks` 优先；未注入时用 `ModelInfoService` + `SessionHandle` 构造自动
  hooks）；`TeamPlugin` 通过可选 ServiceKey 读取，telemetry 行缺失时退回宿主注入值。
- **D8**：未做批次三内容（HostServices/TurnContext、`Runtime` 收缩、capability preset、行合并）。
- **BuildEnv**：收缩为 `{ config, providers }`；provider/session/model 信息不再预构造进环境。
- **验证**：`crates/drust-runtime/tests/session_ownership.rs`（memory 后端、注入 store 优先、模型
  元信息、UnknownSession/InvalidSessionId 保持、未知 backend、一次性 writer、宿主 hooks 优先）、
  `crates/drust-kernel/tests/contract.rs`（结构化 Apply source 保留）、`runtime/tests/contracts.rs`
  与既有 headless/CLI/桌面测试；根门禁 fmt/clippy/test --workspace 全绿。
- **代码提交**：`refactor(runtime): 将 provider 与 session 所有权归还插件`；文档提交：
  `docs(runtime): 记录 provider/session 所有权迁移`。

# HostServices / TurnContext 所有权分层（批次三 ADR，已实施）

> 状态：**已实施**（2026-12-16）。属于 `docs/SERVICE-CONTRACT-PLAN.md` 批次三（阶段 D）；
> 与同批的 Runtime 薄 facade、capability preset/inactive 行配套。目标是把“长期宿主资源”与
> “每轮/每 agent 组装体”分开：宿主持有可跨轮复用的句柄，轮级对象仍按轮重建；保持 Rust 原生、
> 编译期装配，不引入动态 loader/HMR、字符串 DI 或 per-agent 动态 Context。

## 1. 现状与问题

批次二之后 provider/session 的构造已归插件，`Runtime` 也已收缩为只持有 kernel 与 writer 的薄 facade；
但每次 `Runtime::build` 仍从零构建全部能力。provider 实例、会话 store、MCP 连接、调度表、拦截器注册表、
提问通道与子会话 hooks 实际上是可以跨轮复用、且重建有成本的宿主资源；同时 session writer、工具表、
agent、team、PTC、goal、workspace、遥测又必须随轮重建（会话/取消/观测都按轮隔离）。

## 2. 决策

### D1 所有权边界

- **HostServices（长期，宿主持有）**：
  - provider 实例 + `ModelInfoService`（provider 标签/模型名，保证 `model.selected` 不因复用而丢失 kind）；
  - `SessionStore`（通过 `SessionService::store()` 共享；writer 仍每轮打开）；
  - `McpService`（连接/状态归宿主；本轮工具快照仍每轮重新注册）；
  - `ScheduleService`、`InterceptorRegistry`、提问通道、子会话 hooks 工厂。
- **TurnContext（每轮/每 agent，`Runtime` 的薄包装）**：本次 kernel、`SessionWriter`、工具表、agent、team、
  PTC、goal、workspace、遥测、interceptor/agent 绑定等。每轮重新装配；`take_session_writer` 仍一次性。
- approval/sandbox/compaction/prune/auto-title/prompt 等策略仍是 `RuntimeConfig` 的轮级配置（构造廉价、
  且变更语义属于单轮配置）；不为了“长期”把它们从配置里抽成 service 句柄。

### D2 构造方式：由插件构造，宿主持有

- `HostServices` 不手工 `new` 任何实现：`HostServices::from_runtime(&Runtime)` / `Runtime::host_services()`
  从一次正常 `Runtime::build` 的服务表提取 Arc 句柄，确保首次构造仍走预设行、工厂、`apply` 与 schema。
- `Host::build(config)` 返回 `(Host, TurnContext)`，首个 turn 正常装配；后续 `Host::turn(config)` 把
  host 句柄通过 `RuntimeConfig` 已有的注入缝写进新一轮配置，再正常 `Runtime::build`。
- 新增的注入缝只有 `RuntimeConfig.model_info`（与注入 provider 配套）与 `RuntimeConfig.mcp_service`
  （复用 MCP 宿主）；其余复用 `provider`/`session_store`/`schedule_service`/`interceptors`/`asker`/
  `subagent_hooks`。`mcp_service` 尊重行/配置里的 `mcp = false`：关闭时仍走空宿主，不复用连接。

### D3 优先级与失效

- `HostServices::apply` 写入的值优先于目标配置里的同名普通字段；Host 代表一个固定宿主资源集合，
  需要更换 provider/MCP/调度表/过滤链时应重建 Host，而不是在同一个 Host 上逐轮改字段。
- 本轮配置的其他字段仍照常生效（例如 `session_id`、`preset`、`subagents`、`ptc`、`limits`、`cwd`、
  `session_origin` 等）；`turn_context` 等轮级入口不被 Host 覆盖。
- 不引入跨进程/热更新：MCP 配置变化或 provider 切换需要新 Host（或直接 `Runtime::build`）。

### D4 生命周期、清理与并发

- 每个 `Host::turn` 产出新的 kernel/TurnContext；`TurnContext` drop 清理本轮插件作用域与轮级服务。
  宿主持有的 `Arc` 句柄不随轮 drop；Host drop 时随引用计数释放。
- 同一 Host 可以被多个轮次顺序使用；并行 session 应各自持有 Host（或共享同一明文线程安全 store 时由
  宿主显式决定），不共享 session writer/agent/team 等轮级状态。
- 不改变插件 `Scope` 清理语义；不新增全局静态注册表。

### D5 不做

- 不做动态插件启停/HMR、不把 kernel/session/agent loop 骨架变成插件、不引入 per-agent 动态 Context 覆盖、
  不做外部字符串服务名。

## 3. 落地

- 新模块 `crates/drust-runtime/src/host.rs`：`HostServices`、`Host`、`TurnContext`（实现 `Deref`/`DerefMut`
  到 `Runtime`），`Runtime::host_services()`；根导出 `Host`/`HostServices`/`TurnContext`。
- `RuntimeConfig` 新增 `model_info: Option<ModelInfoService>`、`mcp_service: Option<McpService>`；
  provider 注入分支使用 `model_info`；`McpPlugin::from_service` 复用宿主连接并重建本轮工具快照；
  `SessionService::store()` 暴露共享 store。
- 测试 `crates/drust-runtime/tests/host_services.rs`：跨轮复用 provider 与 `ModelInfoService`（目标配置
  故意放另一个 provider）、memory session store 跨轮可读旧会话/新会话且不落盘、schedule/interceptor/
  asker/hooks 注入缝、`mcp_service` 注入优先于读取 mcp 配置。
- headless 已接入：`drust_headless::SessionHost` 首次调用 `Host::build`，后续轮次复用 `Host::turn`，
  并在未指定会话时记住首轮打开的新 session id；`run_turn`/`run_turn_with`/`run_turn_streaming`/
  `resume_turn_with` 保留为临时 `SessionHost` 包装（单轮行为不变）。桌面宿主尚未接入（在途改动
  不触碰）；CLI 一次性进程没有复用收益。需要更换 provider/MCP 等宿主资源时新建 SessionHost。

## 4. 回滚

- 本批为加性 API/字段：删除 `host.rs` 导出与两个 `RuntimeConfig` 字段即可回到批次二行为；所有新增字段
  默认 `None`，既有 `Runtime::build`/headless/CLI/桌面测试不需要 Host 即可通过。

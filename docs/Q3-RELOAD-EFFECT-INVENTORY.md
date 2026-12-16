# Q3：Kernel::reload / Ctx::effect 清点与移除方案

> 状态：**待维护者确认，尚未删除任何 API**。这是 F 阶段 Q3 的清点交付，不改变本轮
> 构建期契约与失败语义。
> 基线：main @ 08f7b6a（2026-12-16）。清点命令只统计 crates/*/src、crates/*/tests 与
> apps/desktop/src；工具层的 `ToolOutcome::with_effect` / `ToolEffect` 是业务状态事件，
> 不是 `Ctx::effect`，不计入。

## 1. 生产调用点

### `Kernel::reload`

- 定义：[`crates/drust-kernel/src/kernel.rs`](../crates/drust-kernel/src/kernel.rs) 的
  `Kernel::reload(&mut self, id, config)`。
- **生产调用点：0**。没有 runtime、headless、CLI、desktop 或预设代码调用它；桌面插件设置
  的实际路径是写 `plugins.toml` 后下一轮重新装配（`plugins_set` + 下一轮 `Runtime::build`）。
- **测试调用点：6 处**，全部在 `kernel.rs` 的 `#[cfg(test)]` 内：
  - `reload_replaces_the_service_instance`（约 L1303）
  - `reload_runs_only_the_target_plugins_cleanups`（约 L1330）
  - `reload_unknown_plugin_is_an_error`（约 L1352）
  - `reload_keeps_metadata_order`（约 L1376）
  - `reload_rejects_invalid_config_and_keeps_services`（约 L1397）
  - `failed_reload_rolls_the_service_table_back`（约 L1432）
- 只为 reload 服务的相邻 API：
  - `Kernel::plugin_config`（定义约 L119）：调用点只在上述 kernel 单测（L1312/L1360/
    L1411/L1440）；生产无调用。
  - `Kernel::ctx` 晚到上下文（定义约 L64）：生产无调用；只有 kernel 单测 L1224 和
    `kernel/tests/contract.rs` L716（构建后拒绝 provide 的测试）使用。
  - `Ctx::with_scope_for_reload`、快照/恢复、`PluginRecord` 的 reload 分支仅被 reload 使用。
- 文档仍公开承诺该能力：`ARCHITECTURE.md` §2.33/§4.2、`AGENT.md` B25 末尾、
  `docs/DSH-ALIGNMENT.md` §5；`docs/SERVICE-CONTRACT-PLAN.md` 将它列入“服务契约之后”的
  对比/阶段说明。它们是文档承诺而非生产依赖。

### `Ctx::effect` / `Scope::effect`

- 定义：`Ctx::effect`（[`crates/drust-kernel/src/ctx.rs`](../crates/drust-kernel/src/ctx.rs)
  约 L357）委托 `Scope::effect`（同文件约 L241），清理回调由 `Scope::dispose` / `ScopeState`
  drop 逆序执行。
- **生产调用点：0**。没有 runtime 插件、工具插件、preset-host 或桌面代码调用 `ctx.effect`；
  MCP/子代理等资源释放走 `Arc`/`Drop`，不依赖 kernel effect 清理。
- **测试调用点：4 处**，全部在 `kernel.rs` 的 `#[cfg(test)]`：
  - `ctx.effect`：L1098（清理逆序）、L1270（reload 单插件清理）、L1226（dispose 幂等/晚到）
  - `Scope::effect`：L1167（scope 自身清理顺序）
- 内核仍在生产路径使用 `Scope`/`ScopeState` 做作用域释放（`Kernel::drop`/`dispose` 逆序释放
  插件作用域、失败插件回滚），但当前没有任何生产 effect 注册者；`Scope::dispose` 本身有用，
  “公开 effect 注册 API”没有消费者。
- 文档/计划里有 `Ctx::effect` 的作用域清理语义（`ARCHITECTURE.md` §4.2/§4.3、
  `docs/SERVICE-CONTRACT-PLAN.md` 对齐表）；DSH 对齐文档只把清理能力作为内部语义，不构成
  产品路径。

## 2. 结论与建议（待确认）

按 `docs/ARCHITECTURE-DIRECTION.md` §5.3/§8.1 的默认方向，建议**移除产品承诺，保留最小内部
生命周期**：

1. **删除公共 `Kernel::reload`**，连同仅为其存在的 `Kernel::plugin_config`、reload 专用的
   `Ctx::with_scope_for_reload`、快照/恢复分支和对应单测（或把这些单测移到 `#[cfg(test)]`
   的内部辅助，不再暴露为公共 API）。`PluginRecord` 保留插件实例/配置/schema/Scope 以支持
   `plugin_contracts`/`plugin_schemas` 与内核清理，不再承担“可替换配置”的承诺。
2. **移除公共 `Ctx::effect`**；把 `Scope::effect` 降为内部/测试 API（或直接移除 effect 注册，
   只保留 `Scope` 的注册清单与回滚）。建议保留 `Scope`/`ScopeState` 的逆序释放原子性，因为
   `Kernel::drop`、`dispose`、失败回滚仍在使用；若测试不依赖，可进一步删除 effect 容器。
3. **移除 `Kernel::ctx` 的晚到注册语义**：构建成功后服务表已 seal，晚到 `provide` 只会被拒绝；
   若没有诊断需要，删除该公共方法（或降级为测试内部）。F1 的 sealed 测试可改为内部单测。
4. 同步文档：从 `ARCHITECTURE.md`、`AGENT.md`、`docs/DSH-ALIGNMENT.md` 移除“公共热/reload
   与 effect 注册”的承诺，保留“内核内部 Scope 逆序清理、构建失败回滚、整体 Drop/dispose”。
   不引入动态 loader/HMR；若未来出现真实产品路径（例如持久插件资源需显式释放），另立设计并
   补异步清理/集成测试。

不建议把 reload/effect 包装成“内部但公开”的新 API：当前没有生产消费者，新增抽象没有产品
路径，会与方向文档 §0.4 和“无真实需求不要保留动态生命周期”冲突。

## 3. 风险与回滚

- 移除是源码级 API breaking（`Kernel::reload`、`plugin_config`、`ctx`、`Ctx::effect`、可能的
  `Scope::effect`）；仓库内调用点已全部列在上文，无生产调用，迁移只影响 kernel 单测与文档。
- 不触及会话日志、事件 schema、服务契约、预设文件或桌面在途改动；不需要数据迁移。
- 若确认保留某一部分（最可能保留内部 `Scope` 清理语义），按上表逐项保留并补“内部 API +
  集成测试”说明；不要保留没有调用方的公开方法。

## 4. 给维护者的决策点

- 是否批准按第 2 节删除公共 `Kernel::reload` 与 `Ctx::effect`（以及仅测试使用的
  `plugin_config`/`Kernel::ctx`/`Scope::effect` 降级或删除）？
- 删除是否可以作为 F 收尾后的单独提交（推荐，便于 revert），还是必须与 F 的某个子项合并？
- 是否希望保留 `Scope` 的 effect 容器作为未来资源清理的内部基础，还是连 effect 容器一起移除？

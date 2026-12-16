# DeepRusting 待办（backlog）

> 这里只记**还没做**和**做了一半**的事，以及为什么还没做。做完就删掉这一条，
> 历史留在会话日志、`ARCHITECTURE.md` 与 `docs/DSH-ALIGNMENT.md` 里。编号只是引用锚点，不表示顺序。
>
> 状态：`待做` / `占位`（有 UI 或接口但没有真实实现）/ `待定`（需要先拍板）。
>
> 与 DSH 的取舍结论（抄了什么、刻意不抄什么、两轮对齐记录）见
> [`docs/DSH-ALIGNMENT.md`](docs/DSH-ALIGNMENT.md)。
> 当前产品方向、架构原则与模块改造工作单见 [`docs/ARCHITECTURE-DIRECTION.md`](docs/ARCHITECTURE-DIRECTION.md)；它未列入本文 backlog 不等于已否决，实施顺序以该文档为准。

## 已清空的批次（留作索引，不再是待办）

| 批次 | 内容 | 实现说明 |
|---|---|---|
| D1–D4 / S1–S4 / L1–L3 | 停止本轮、设置可编辑、删除与重命名、压缩参数；标题事件、审批、presets、usage 汇总；子代理、MCP、搜索 | `ARCHITECTURE.md` §2.5–§2.20 |
| A1–A8 | edit_file、提问、稳定系统提示、工具结果剪枝、运行时插件化、持久 shell、异步委派、权限默认 | `docs/DSH-ALIGNMENT.md` §4.1 |
| B1–B10 | 多 provider、插件化收尾、插件契约、事件 veto、MCP 管理面、子代理进度、fork、web_fetch、工作区 diff、计划任务 | `docs/DSH-ALIGNMENT.md` §4.2 |
| m05412 四步 | 成本计价 + 子代理账本、非 Windows 沙箱 fail-closed、计划模式与目标轮、安装包与 CI | `ARCHITECTURE.md` §2.21–§2.24、`scripts/package.ps1`、`.github/workflows/ci.yml` |
| N2–N6 / P1–P5 | 中止修复卡的「已停止」观感、桌面起标题开关、mock 分支 e2e、桌面压缩参数、CLI `delete`/`rename`；插件设置页、单插件 `Kernel::reload`、内存会话后端、PTC 执行器（`--ptc`）、桌面 UI 单元测试（vitest） | `ARCHITECTURE.md` §2.32–§2.35、`apps/desktop/mock-e2e.mjs` |
| 桌面多会话（`docs/DESKTOP-MULTI-SESSION.md`） | `SessionSlot`/`SessionRegistry`、按会话路由 `turn_submit/abort/status`、全局 `turn-event`、按 `(session,id)` 路由审批与提问、侧栏运行脉冲、检查器「运行中」、计划任务走登记表 | `ARCHITECTURE.md` §2.37 |
| 审查修复（`docs/REVIEW-B1-B10.md`） | B4 总线接线（`event_bus` 下传、`PolicyHook`、子代理继承、reader 容错）、B3 校验默认开 + 行号 + 按行 `critical` + `optional_requires`、B9 diff 卡片 + tracker 读序 + 会话 cwd 作根、B1/B2 `OpenAiFactory` 与 provider 行、B5/B6 `mcp.server` 事件 + `--stream` + 进度总线可替换、B10 可注入时钟 + `schedule_update` | `ARCHITECTURE.md` §2.36、`docs/REVIEW-B1-B10.md` |
| 服务契约批次一（ServiceKey） | kernel 类型化 `ServiceKey`（TypeId）依赖解析、`DuplicateService`、`plugin_contracts`；20 条 runtime 行 + 5 个工具行迁移；`Runtime::service::<T>()` 只读访问器；文档同步 | `ARCHITECTURE.md` §2.18 / §2.28 / §4.3、`docs/DSH-ALIGNMENT.md` §4.5、`docs/SERVICE-CONTRACT-PLAN.md` |
| 服务契约批次二（provider/session 所有权） | provider 解析构造归 `runtime-provider`（`LlmService`+`ModelInfoService`）；session store/open 归 `runtime-session`（`SessionService`+`SessionHandle`、`backend=fs|memory`、`session_store` 注入）；`BuildEnv` 只剩 config+providers；会话打开错误保留原始 `RuntimeError` | `ARCHITECTURE.md` §2.40 / §4.3、`docs/DSH-ALIGNMENT.md` §4.6、`docs/PROVIDER-SESSION-OWNERSHIP.md`、`runtime/tests/session_ownership.rs` |
| 服务契约批次三 | `Runtime` 收缩为只持有 kernel+writer 的薄 facade；`HostServices`/`Host`/`TurnContext` 长期宿主分层与 `model_info`/`mcp_service` 注入；capability preset 叠加 runtime 行 + `inactive` 三态行；asker/compaction/prune/auto-title 合并为 `runtime-policy` 并迁移旧行 id | `ARCHITECTURE.md` §2.18 / §2.40 / §2.41 / §4.1 / §4.3、`docs/DSH-ALIGNMENT.md` §4.7、`docs/HOST-TURN-OWNERSHIP.md`、`docs/SERVICE-CONTRACT-PLAN.md` §12 |
| 插件对齐 P1–P14（`PLUGIN-ALIGNMENT-WORKORDER`） | 能力全插件化（20 条 runtime 行 + 工具行 + 全部 schema）、Agent 循环编译期可替换、team/goal/workspace/schedule/ptc/mcp 服务插件化、provider 候选注册、类型化循环内拦截链、eval 经预设工具行、宿主边界与文档收口 | `ARCHITECTURE.md` §2.18 / §2.38 / §2.39 / §4.1 / §5.1、`docs/DSH-ALIGNMENT.md` §4.4 |
| F 阶段：契约与正确性（F1–F6，2026-12-16） | kernel 契约强制与后置校验、工厂/apply 统一失败语义、Q3 reload/effect 清点、headless `SessionHost` 接入 Host/Turn、Q4 回执/幂等/预算 RFC、文档与门禁；未 push；`apps/desktop` 在途改动未触碰 | `ARCHITECTURE.md` §2.18 / §2.28 / §2.40、`docs/Q3-RELOAD-EFFECT-INVENTORY.md`、`docs/Q4-EFFECT-RECEIPT-BUDGET-RFC.md`、`docs/HOST-TURN-OWNERSHIP.md`；提交 `cde0b86`、`08f7b6a`、`c755d02`、`388cad2`、`8e71e29`（F6 随后） |

## 还没有做的

目前没有排期中的待办；以下是被刻意搁置的形态与 F 后待维护者确认的决策，真要启动时需要先拍板
或改设计：

- **云形态的会话存储**：`SessionStore` 是 trait，`FsSessionStore` 与 `MemorySessionStore` 之外要加对象存储，
  前提是租约、跨设备同步与冲突合并的语义先定下来；现在的日志格式、锁与 fork 都假设单机文件。
- **服务契约后续架构项（非排期）**：session/projection/tools 薄壳下沉的评估，以及桌面宿主对
  `SessionHost`/`Host` 生命周期的接入（headless 已接入，桌面在途改动暂不触碰）；保持 Rust 原生与
  编译期装配，不引入动态加载/HMR/字符串 DI；方向见
  [`docs/SERVICE-CONTRACT-PLAN.md`](docs/SERVICE-CONTRACT-PLAN.md)。
- **Q3：公共 `Kernel::reload` / `Ctx::effect` 去留（待定）**：清点已完成，生产调用 0、仅 kernel 单测；
  默认删除公共承诺、保留内部/测试 `Scope` 清理；F 未自行删除公共 API，见
  [`docs/Q3-RELOAD-EFFECT-INVENTORY.md`](docs/Q3-RELOAD-EFFECT-INVENTORY.md)。
- **Q4：回执/幂等/预算事件 schema（待定）**：RFC 已交付（建议新增 `tool.receipt`/
  `budget.exhausted`，旧 reader 跳过未知类型，避免改旧载荷或升 schema），幂等 v2 与恢复矩阵见
  [`docs/Q4-EFFECT-RECEIPT-BUDGET-RFC.md`](docs/Q4-EFFECT-RECEIPT-BUDGET-RFC.md)；未扩 `EventKind`。
- **桌面 UI 的组件级测试**：纯函数（投影解析、markdown、切轮）已由 vitest 覆盖；组件层仍只有 CDP
  端到端。要做需要引入 DOM 测试环境，收益要单独评估，不默认引入。

## 已定的技术债（不是待办，是纪律）

- `agent-core` 不许依赖 tauri / axum / clap；`ui/` 不许出现 Tailwind 类名。
- 日志是唯一事实：任何 UI 状态都必须是日志的纯函数投影，不许"另存一份"。
- 流式事件不是事实：进程崩了只留那条 `assistant.message`，重放不会再产生 delta。
- 合成键鼠打不进 WebView2，端到端只走 CDP（`apps/desktop/e2e.mjs`、`apps/desktop/mock-e2e.mjs`）。
- 取消是轮询出来的：provider 不出事件时也要能停（`CANCEL_POLL` = 100ms），但**已到达的文本要落盘**，空回复不写消息。

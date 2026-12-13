# 桌面端多会话：设计与实现计划

这份文档回答一个问题：为什么桌面端现在只能"切会话"，不能"同时跑多个会话"，以及要改成并行多会话需要动哪些文件、按什么顺序动、怎么验收。

结论先行：**引擎已经支持并行，缺的是桌面外壳的单槽位调度**。桌面端把"一轮对话"当成进程级独占资源（`AppState` 里唯一的 `config` / `cancel` / `running`），改成每会话一个 `SessionSlot` 即可；不需要引入插件运行时，也不需要改 `fold`、事件 schema 或日志格式。

## 1. 现状（证据）

`apps/desktop/src/state.rs`：

| 位置 | 现状 | 后果 |
|---|---|---|
| `:19-28` | `AppState { settings, config, cancel, running /* AtomicBool */, approver, asker, schedules }` 全是进程级单例 | 全局只有一个运行中的 turn |
| `:183-190` | `begin_turn` / `end_turn` 抢 `running` 标志 | 第二个 `turn_submit` 直接报 "a turn is already running" |
| `:89-99` | `update_settings` 重建唯一 `config` | 设置改动影响所有未来轮次，无法按会话快照 |
| `:214-285` | `build_config` 把 provider/model/审批/沙箱/异步子代理折进一份 `HeadlessConfig` | 会话之间无法用不同模型/模式 |

`apps/desktop/src/commands.rs`：`:309-337` `turn_submit(session_id, prompt, on_event)` 先 `begin_turn` 再起任务，事件走本条命令的 `Channel`；`:335-337` `turn_status` 只返回全局布尔；`:339-368` 每个 turn 拉一个 mpsc → 转发任务 → `run_turn_streaming`。

`apps/desktop/src/schedule.rs`：`fire_schedule` 直接 `spawn` 调 `drust_headless::run_scheduled_turn`，**绕过**单轮槽位（`crates/drust-headless/src/run.rs:227-261`）。也就是说定时任务现在已经能和用户轮次并发——这是并行引擎可行性的现成证据，但副作用是：调度会话不受"同会话串行 / 并发上限"约束，也不出现在 UI 的运行列表里。

引擎侧 `crates/drust-headless/src/run.rs:168-219`：`run_turn_streaming(config, prompt, session, tx, cancel)` 每轮独立 `Runtime::build`、独立单写者 `SessionWriter`、独立子代理进度 pump、独立 `CancelToken`。两个不同 session id 的轮次之间**没有**共享可变状态；同一 session id 的并发写入才会撞 seq。

## 2. 目标与非目标

**目标**

- 多个会话可以同时运行（例如在 A 等审批时切到 B 继续跑）。
- 切会话不打断、不丢事件；后台会话结束有提示。
- 同一会话仍然严格串行（写者不变量），并给出明确错误。
- 定时任务纳入同一套并发治理，并且能被 UI 看见。
- 设置改动只影响"下一次提交"，运行中的轮次用提交时的快照。

**非目标**

- 不是多窗口。桌面仍然单窗口，会话在窗口内切换。
- 不引入运行时插件 / 热配置（沿用 AGENT.md B9、B11：每轮静态装配，`presets/*.toml` 与 `<data>/plugins.toml` 是唯一接线处）。
- 不做云同步、远程执行器、跨设备会话。
- 不改 `fold` 与事件 schema；`REVIEW-B1-B10` 里与事件相关的修复（B3/B4/B5）照常做，本文档只动外壳。
- 不追求"同一会话内多轮重叠"（做不了也做不得：日志追加顺序就是事实顺序）。

## 3. 不变量

1. **一个会话同时只有一个写者**：`SessionWriter` 的锁 + 桌面层"同会话拒绝"双重保证。并发只能在会话之间。
2. **日志仍是唯一事实**：并行不改变 append-only 与 fsync；崩溃后按 JSONL 恢复，无需额外状态库。
3. **事件只按会话归属**：每轮提交时的 session id 就是事件路由键；不按窗口/组件猜测。
4. **运行中配置冻结**：提交时快照 `HeadlessConfig`；会话槽里的配置只在下一次提交时按当前 settings 重建。
5. **审批/提问不跨会话错投**：pending 表键含 session id，UI 负载里带 session id 与标题。
6. **AGENT.md 的三条不变量与 B11** 全部保持；本方案不新增依赖。

## 4. 设计

### 4.1 核心模型：`SessionSlot` 与 `SessionRegistry`

新增 `apps/desktop/src/slots.rs`（或并入 `state.rs`，建议独立文件，便于单测）：

```text
struct SessionSlot {
    session_id: String,          // 已落盘会话的真实 id；草稿会话是 "draft:<ms>"
    config: HeadlessConfig,      // 最近一次提交时的快照（含 approver/asker）
    cancel: CancelToken,
    running: Arc<AtomicBool>,    // 本会话是否在跑
    run_id: Mutex<Option<String>>, // 最近一次 turn 的 run id（给 UI/状态查询）
    last_active: Instant,        // LRU 清理用
}

struct SessionRegistry {
    slots: Mutex<HashMap<String, Arc<SessionSlot>>>,
    max_concurrent: usize,       // 默认 4（const MAX_CONCURRENT_TURNS）
    app: AppHandle,              // 用于 app.emit 全局事件
}
```

要点：

- `slot_for(session_id: Option<&str>) -> Arc<SessionSlot>`：`Some(id)` 查表，未命中就用当前 settings 的 `build_config()` 新建；`None` 建草稿槽（`draft:<ms>`），turn 结束后用返回的真实 id 迁移键（`registry.rekey(draft, real)`），后续追问落回真实槽。
- 同会话抢占：`slot.begin_turn()` 用 `compare_exchange(false, true)`，失败返回 `Error::Busy { session }`，错误文案给 UI。
- 总并发：`registry.running_count()` 达到 `max_concurrent` 时拒绝新提交（`Error::TooManyRuns`），而不是无限排队；排队会让 UI 状态难以解释，先不做。
- 空闲清理：`sweep_idle(now)` 丢掉超过 30 分钟未活动且不在运行的槽（只丢内存，不删日志）；`turn_submit` 每次调用顺带 sweep，避免无界增长。上限另加 20 个空闲槽的硬帽。
- 会话删除（`session_delete`）时先 `slot.remove(id)` 并 `cancel`，再删文件。

### 4.2 提交流程

`commands.rs` 改造（保持 IPC 形状尽量兼容）：

```text
turn_submit(session_id: Option<String>, prompt: String) -> TurnHandle { session_id, run_id }
turn_abort(session_id: String) -> bool          // 按会话取消
turn_status(session_id: Option<String>) -> Option<RunInfo>  // None = 全局概览
turn_running() -> Vec<RunInfo>                  // 运行列表
```

- 提交：`registry.slot_for(session_id)` → `begin_turn` → 起 tokio 任务：构造 per-turn mpsc（容量沿用当前实现）→ 事件同时写入 `Channel`（兼容旧版 UI）并 `app.emit("turn-event", { sessionId, event })`；任务结束 `end_turn`，释放槽位，LRU 时间戳更新。
- 事件通道：新 UI 只监听全局 `turn-event` 并按 `sessionId` 分发；`Channel` 保留两个版本，P3 再删。
- 返回值 `TurnHandle` 让前端立即知道这次提交落在哪个 session/run，不必等 `TurnResult`。

### 4.3 审批与提问按会话路由

`apps/desktop/src/approval.rs` 现在的 `pending: Mutex<HashMap<String, oneshot::Sender<bool>>>` 只有 approval id，负载不带 session。改造：

- `TauriApprover` 构造时不再单例注入，而是由 `build_config` 为每个会话包装一层 `SessionApprover { session_id, session_title, inner }`（`Approver` trait 是 `&self` + async，包装只转发）。
- pending 键改为 `(session_id, approval_id)`；`emit("approval-requested", { sessionId, sessionTitle, approvalId, toolName, arguments, reason })`。
- `approval_decide(session_id, approval_id, approved)` 按会话查表；找不到返回 `not found`，不做跨会话兜底。
- `RunEvent::Exit` 或窗口销毁：所有 pending 以 `Unavailable` 关闭（保持 `approval.rs` 的 fail-closed 语义），并 `cancel_all`。
- 提问（`question.rs` / `TauriAsker`）同构，键 `(session_id, question_id)`。

### 4.4 事件分发的兼容性

- 每个触发提交的 turn 现在自带 `Channel<TurnEvent>`；并行后必须让"当前不在前台的会话"也能收到事件，所以全局事件是主路径。
- `turn-event` 负载：`{ sessionId, event }`；UI `listen` 一次，store 按 `sessionId` 写入对应 `SessionState`。
- 旧 `Channel` 仍会收到同一条事件，保证 P1 阶段 UI 不改也能跑（只是看不到后台会话的实时输出）。

### 4.5 设置与会话快照

- `settings_set` 只更新 `Settings` 与全局默认模板；**不**重建运行中槽的 config。
- 槽的 config 在 `turn_submit` 时重建：`build_config(settings, provider_override=None, origin=User)`；草稿槽与已有槽统一走这条路径。
- 会话级覆盖（例如"这个会话用 fast 模型"）先不做；如需，后续在 `Settings` 里加 `per_session` 表，键是 session id，`build_config` 读一次。本文档不实现。

### 4.6 调度器接入

`schedule.rs` 的 `fire_schedule` 改为：

```text
let slot = registry.slot_for_new_session(Origin::Schedule)?;   // 新建会话 + 槽
registry.submit(slot, prompt, /* origin */ Schedule, schedule_id, scheduled_for, missed)
```

- 并发上限与普通提交共用；到上限时本次 fire 跳过，写 `schedule-fires.jsonl` 一条 `skipped=true`，不补跑（下次 tick 按 next_at 正常）。
- 调度会话出现在 `turn_running()` 与 UI 运行列表里，标题显示 `schedule: <id>`。
- 关闭窗口时 `stop_scheduler` 先停 ticker，再对调度槽 `cancel_all`（与现有 `RunEvent::Exit` 顺序一致：先停调度，再取消运行）。
- `missed` 语义不变：停机期间错过多次只补一次。

### 4.7 并发、取消与关闭

- 同会话：第二次提交 → `Busy`；运行中 `turn_abort(session_id)` 立即取消该槽。
- 跨会话：互不影响；取消 A 不触碰 B 的 `CancelToken`。
- 关闭窗口：`cancel_all` → 等待 forwarder 结束（最多 2s，超时直接退出）→ `Exit`。
- 崩溃：JSONL 是唯一恢复源；重启后槽表为空，`session_list` 照常显示历史，用户点开即新轮次（`turn_submit(Some(id))` 打开旧 writer 继续追加）。

### 4.8 共享资源

| 资源 | 并发下的处理 |
|---|---|
| `data_dir` 下会话 JSONL | 每会话独立文件，无竞争 |
| `schedule-fires.jsonl` | 调度宿主内部串行写（ticker 单任务），保持单写者 |
| `trace/` 与 usage 账本 | 文件名含 run id，天然隔离；`usage_summary` 读全量 |
| `plugins.toml` / `presets` | 每轮 runtime 启动时读，运行中不重载（B9/B20） |
| `approver` / `asker` | 每槽一个包装，pending 键含 session |
| `settings.json` | 全局一份，只在提交边界读取 |

## 5. UI 变更（`apps/desktop/ui`）

1. **Store**：`sessions: SessionState[]` 改为按 id 存 `blocks`（现有单会话结构平移），加 `runs: Record<string, RunInfo>`；事件入口 `applyTurnEvent(sessionId, event)`。
2. **事件接线**：`bridge` 增加 `listenTurnEvents(handler)`；不再依赖每个 turn 的 `Channel` 回调（P2 切换，P1 双轨）。
3. **Sidebar**：运行中的会话显示转圈/脉冲点；后台会话完成时弹轻提示（`toast` 或 badge 更新），不强制切回。
4. **审批/提问对话框**：标题带会话名（`sessionTitle`），允许"先处理 A"再切回 B；队列按到达时间，不按会话排序。
5. **Inspector**：加"运行中"区块，列出 `turn_running()` 的会话、开始时间、run id。
6. **错误**：`Busy` / `TooManyRuns` 直接映射成对话内错误条，文案见 §8。

## 6. 测试计划

**单元（`apps/desktop/src/slots.rs`，`#[cfg(test)]`）**

- 同一 session 连续两次 `begin_turn`：第二次 `Busy`，错误里带 session id。
- 两个 session 并行：都能 `begin_turn`，`running_count == 2`，取消一个不影响另一个的 `CancelToken`。
- 并发上限：`max_concurrent=1` 时第二会话被拒。
- `sweep_idle`：运行中的槽不被清，空闲超时的被清，`rekey` 后草稿槽不存在。
- 审批路由：两个会话 pending，按 `(session, id)` 分别 resolve，互不影响；关闭时全部 `Unavailable`。

**集成（`apps/desktop/tests/multi_session.rs`，`#[tokio::test]`）**

测试注入点：`#[cfg(test)]` 提供 `build_config_for_test()`，内部把 `HeadlessConfig` 换成指向本地 mock 的 provider（复用 `drust-headless` 现有测试里的桩，或加一个 `#[cfg(test)] static FAKE_LLM: OnceLock<...>`；**不改生产 API**）。

- 两个会话并行各跑一轮（mock 立即返回），两边的 `TurnEvent` 都完整、乱序到达也能按 session 归位。
- A 在等审批、B 正常跑：A 的 `approval-requested` 带 A 的 session id，B 不受阻塞。
- A abort：A 收到 `run.finished(Interrupted)`，B 继续到完成。
- 调度 fire 与用户会话并发：调度槽出现在 `turn_running()`，两者事件不串。
- 关闭清理：`cancel_all` 后所有槽 `running=false`，pending 全部 `Unavailable`。
- 同会话第二次提交返回 `Busy`，且第一次事件不受影响。

**桌面 e2e（`apps/desktop/e2e.mjs`，CDP）**

- 开 A、跑长回答、切 B、再开 C 并行；A 完成时 B 界面不闪断。
- 审批弹窗出现在 A 的会话名下；处理完后 A 继续。
- 侧栏运行时指示与结束后态正确。

**回归**

- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --offline -- -D warnings`、`cargo test --workspace --offline` 全绿（桌面单独 `cd apps/desktop && cargo test --offline`）。
- 现有 73 套件 664 用例不回归；新增用例数在 PR 里写清。

## 7. 分阶段落地

**P1：内核（不改 UI）**

- `slots.rs` + `AppState` 持有 `SessionRegistry`；`build_config` 拆成 `build_config(&self) -> HeadlessConfig` 与 `build_config_for(&self, origin) -> HeadlessConfig`。
- `turn_submit` / `turn_abort` / `turn_status` 按 session 路由；`Channel` 保留。
- 审批/提问按 `(session, id)` 路由并带 session 负载。
- 单测 + 集成测试；旧 UI 行为不变（并行只对 API/脚本可见）。
- 门禁全绿。

**P2：UI 多会话**

- 全局 `turn-event` 事件；store 按 session 分发；Sidebar 运行指示；对话框带会话名；完成提示。
- e2e 更新；旧 `Channel` 标记 deprecated。

**P3：调度与打磨**

- `fire_schedule` 接入 registry（上限、跳过记录、运行列表）。
- 空闲槽清理、`TooManyRuns` 文案、Inspector 运行区块。
- 删除 deprecated `Channel` 路径。

## 8. 验收标准

- [ ] A、B 两个会话可同时运行；A 等审批时 B 能完成一整轮，两者事件按 session 正确归位。
- [ ] 同会话并发提交被拒绝，错误可读（"会话 <title> 正在运行，先停止或等待"），日志不受影响。
- [ ] `turn_abort(A)` 只停 A；B 不受影响。
- [ ] 定时任务触发时出现在运行列表，与用户会话并发不互相拖垮；到并发上限时跳过并留痕。
- [ ] 设置改动后，运行中的轮次仍用旧配置；下一次提交用新配置。
- [ ] 关闭窗口 2s 内退出；pending 审批/提问全部 `Unavailable`；重启后所有会话可继续。
- [ ] `cargo fmt` / `clippy -D warnings` / `cargo test` 全绿；桌面测试与 e2e 全绿。
- [ ] AGENT 规则检查：无新依赖、无 cordis fiber/JS 插件运行时、无第二份会话状态、无第二 agent loop。

## 9. 风险与缓解

| 风险 | 缓解 |
|---|---|
| 同会话写冲突 | 桌面层 `Busy` + 引擎单写者锁；两条路径都测 |
| 事件错投/重复 | 单一 `turn-event` 出口，负载带 sessionId；集成测试覆盖乱序 |
| approval id 跨会话碰撞 | pending 键 `(session, id)`；UI 负载冗余 sessionId |
| 后台会话资源占用 | 并发上限 4 + 空闲槽清理 + 单轮已有 token/时长预算 |
| 设置漂移 | 提交边界快照，运行中不重建 |
| 前端多会话性能 | 每会话独立 blocks；侧栏列表已有虚拟化则沿用，运行态只多一个字段 |
| 关闭窗口卡住 | forwarder 2s 超时；先停调度再取消 |

## 10. 明确不做

- 多窗口/分屏（Tauri 单窗口，成本高收益低）。
- 会话级模型覆盖 UI（先留 API，后做）。
- 会话运行中热改配置（与 B9/B20 冲突）。
- 依赖插件运行时实现并发（每个会话就是一组插件，编译期装配即可）。
- 引入第二份会话状态（AGENT.md B11）。

## 11. 变更清单（文件级）

```text
apps/desktop/src/slots.rs        新增：SessionSlot / SessionRegistry / 单测
apps/desktop/src/state.rs        改：AppState 持有 registry；build_config 拆分；begin/end 迁移
apps/desktop/src/commands.rs     改：turn_submit/abort/status 按会话；事件双轨；命令清单
apps/desktop/src/approval.rs     改：pending 键 (session,id)；负载带 session
apps/desktop/src/question.rs     改：同上
apps/desktop/src/schedule.rs     改：fire 走 registry；跳过留痕
apps/desktop/src/lib.rs          改：setup 建 registry；invoke 新命令；退出清理顺序
apps/desktop/src/runner.rs       新增（可选）：把 turn 编排从 commands 抽出，便于集成测试
apps/desktop/ui/src/store.ts     改：按会话分发与运行态
apps/desktop/ui/src/bridge/*.ts  改：listenTurnEvents；deprecated Channel
apps/desktop/ui/src/components/Sidebar.tsx   改：运行指示
apps/desktop/ui/src/components/ApprovalDialog.tsx / QuestionDialog.tsx 改：会话名
apps/desktop/e2e.mjs             改：多会话用例
```

# Q4 RFC/ADR：副作用回执、幂等键与预算事件 schema

> 状态：**草案 / 待维护者确认**。按 F 阶段要求，本轮只交付设计与兼容性分析，**不修改
> `EventKind`、不实现 M 阶段行为**。
> 基线：main @ 388cad2（F1–F4 完成后）。

## 1. 问题与约束

产品承诺的四条硬约束是：**预算可控、崩溃可续、执行有回执、每步可回放**。本 RFC 回答：

1. 工具调用边界需要声明什么副作用元数据；回执如何证明“外部世界被改了什么、能否重试”。
2. 幂等键绑定什么、如何跨重试/续跑复用，未知结果如何处理。
3. 预算上限、用量、父子继承和耗尽事实如何在日志中表达，且不重复计费。
4. 新事实使用什么事件 schema，如何兼容旧日志。

约束（详见 `AGENT.md`、`ARCHITECTURE.md`）：

- 会话日志是产品事实的唯一来源；工具不直接写日志，由 loop/runner 追加事件。
- 日志追加式演进，不重写历史；B5 新事件必须同时交付“变体 + `type` 名 + 关联 ID + fold/往返测试”。
- 不承诺 exactly-once；只承诺契约允许的幂等重试和可证明的补偿。
- 隐私：不记录 API key、完整 prompt 或敏感正文；尽量只记录 ID、计数、摘要与错误码。

## 2. 当前事实（基线审计）

### 2.1 工具契约与副作用

- `Tool` 当前只有 `name` / `description` / `schema` / `parallel_safe` / `requires_approval` / `call`；
  没有副作用类别、幂等策略、超时或回执元数据。
- `ToolOutcome.effects`（`todo.written`、`plan.mode`、`task.state`、`deliverable.presented` 等）
  是**会话内业务状态事件**，不是外部副作用回执；文件写入、shell 进程、网络请求目前不会产生独立回执。
- 工具在执行器里直接执行，结果由 loop 追加为 `tool.call` → `tool.result`；没有执行前/后的回执事实。

### 2.2 日志与事件

- header schema 为 `SCHEMA = 1`，`SessionHeader` 和所有现有载荷结构均为 `deny_unknown_fields`。
- `EventKind` 已有 `run.started` / `run.checkpoint` / `run.finished`、`turn.*`、`step.*`、
  `tool.call` / `tool.result`、`approval.*`、`hook.denied`、`interceptor.*`、`workspace.changed`
  等；**没有** receipt、idempotency 或 budget 事件。
- `ToolCallData` 只有 `call_id/name/arguments`；`ToolResultData` 只有 `call_id/message/error_code`。
- `RunCheckpointData` 带 `status`、累计 `Budgets`、`tool_calls: Vec<ToolCallRecord>`、`approvals`；
  `ToolCallRecord.idempotency_key` 已存在；`ToolCallStatus` 只有 `Pending/Running/Completed/Failed`。
- 关键兼容性事实：`reader` 对**未知事件类型**会跳过并记入 `SkippedEvent`（`reader.rs`），
  但对已知事件类型里的未知字段/新枚举值不会按“未知类型”处理；head 版本要求 `header.schema == SCHEMA`。
  因此：
  - 直接给 `ToolResultData`/`RunCheckpointData`/`TurnReason` 加字段或变体会让旧 reader 解码失败，
    或必须提升 schema 并使旧二进制拒绝打开会话；
  - 新增独立 `EventKind` 类型则可被旧 reader 跳过，旧会话仍能打开（只是看不到新事实）。

### 2.3 幂等现状

- `drust-agent::idempotency_key` 生成 `idem:` + `sha256(session_id \n call_id \n sha256(arguments))`。
  `arguments` 按模型原始 JSON 字符串哈希，不重排；续跑时为缺键的旧 checkpoint 补键；已有 key 不改写。
- 键在 `tool.call` 之后的 checkpoint 里生成，随 `ToolCallRecord` 持久化；续跑重试复用。
- 缺口：键不含 `run_id`、工具名/契约版本或副作用类别；没有“重试前查回执”的链路；`ToolCallStatus`
  没有 `Unknown`/`NeedsConfirmation`，崩溃后只靠逻辑推断。

### 2.4 预算现状

- `BudgetLimits` 覆盖 `max_steps` / `max_tokens` / `max_wall_seconds` / `max_cost_usd`；
  `BudgetUsage` 累计 token/cost/tool_calls/wall_ms；`BudgetStop` 枚举四项。
- 检查在 runner 的 step 边界（`agent`），顺序固定为 steps → tokens → wall → cost；当前
  `TurnReason` 只有 `MaxSteps` / `MaxTokens`，wall/cost 耗尽被表示成
  `Error { code: Some("budget_exceeded") }`，不是独立事件。
- 子代理通过 `AgentSpec.limits` 继承父的 `BudgetLimits` 值；子会话 header 有 `parent_id`，
  telemetry 使用父会话关联；目前没有共享预算账本/预留/父子汇总的日志契约，存在父/子重复计费风险。
- 预算上限来自配置，没有写入日志的“有效预算”事实；日志里的 `Budgets` 是运行结束/checkpoint
  时的累计用量。

## 3. 设计决策（建议）

### D1 优先新增最小事件类型，不扩展现有载荷

虽然方向文档的默认倾向是“优先不新增独立事件类型”，但基线兼容性表明：给 `ToolResultData` /
`RunCheckpointData` / `TurnReason` 加字段或变体会破坏旧 reader；而新增独立 `EventKind` 可以被旧
reader 跳过，不需要提升 `SessionHeader.schema`，也不改写历史。因此建议：

- **新增 `tool.receipt`**：外部副作用回执事实（只在工具契约声明有副作用且需要回执时产生；
  只读工具/纯会话内 effect 不产生）。
- **新增 `budget.exhausted`**：预算耗尽事实；保留现有 `run.finished`/`turn.ended` 的信号以兼容，
  但回放和 UI 以显式事件为准。
- **不修改** 既有 `ToolCallData`/`ToolResultData`/`RunCheckpointData`/`TurnReason`/
  `SessionHeader.schema`；旧日志缺回执视为 legacy，fold 标记为不可验证而不是报错。
- 两个新事件都按 B5 补齐：变体、`type` 字符串、关联组、fold 语义、序列化往返测试。

如果维护者坚持“绝不新增事件类型”，备选是把 `SessionHeader.schema` 升到 2 并扩展现有结构，
但旧二进制会拒绝打开新会话，回滚成本更高；不推荐。把回执存到日志之外则违反“日志唯一事实源”。

### D2 工具契约元数据（实现 M 时加入 `drust-tools`）

新增字段一律带向后兼容默认值，所有内置工具必须显式分类，未知/第三方工具不得默认为“可任意执行”。

```rust
enum EffectClass {
    ReadOnly,                     // 只读/无外部副作用
    LocalSessionState,            // 只改会话内业务状态（现有 ToolOutcome.effects）
    WorkspaceMutation,            // 文件/工作区写入
    ProcessExecution,             // 子进程/shell
    NetworkRequest,               // 网络请求
    ExternalWrite,                // 其他外部世界写入
    Unknown,                      // 未分类；默认要求确认/保守处理
}

enum IdempotencyPolicy {
    Pure,                         // 同参数重复执行等价，无需键
    ByKey,                        // 使用幂等键；宿主必须按 key 去重
    NotIdempotent,                // 不得自动重试；默认要求一次性确认
}

enum ReceiptPolicy {
    None,                         // 只读/无外部副作用
    Summary,                      // 可选摘要（仍建议写）
    Required,                     // 有外部副作用；没有 receipt 不得声称完成
}

struct EffectContract {
    effect: EffectClass,
    idempotency: IdempotencyPolicy,
    receipt: ReceiptPolicy,
    timeout: Option<Duration>,
    cost_hint: Option<CostHint>, // 可选；不代替真实 usage
}
```

- `Tool::effect_contract()` 返回上述契约；默认实现为
  `{ effect: Unknown, idempotency: NotIdempotent, receipt: Required }`（保守默认）。
- 内置工具逐个审计（M/F 后续）；MCP 工具有协议元数据时映射，否则按 `Unknown` +
  `NotIdempotent` + `Required` 处理，不能绕过审批/预算。
- 审批/veto 拒绝时仍然写 `tool.result`（既有要求）；未实际进入外部执行的不强制写 receipt，
  或者按工具契约写 `NotApplied` 的 receipt（实现时确定，不得缺配对 `tool.result`）。

### D3 幂等键 v2

键绑定 `session/run/call`，并带工具身份与原始参数摘要：

```text
idem:v2:<64 hex> =
  sha256(
    "drust.idempotency.v2\n" +
    session_id + "\n" +
    run_id + "\n" +
    call_id + "\n" +
    tool_name + "\n" +
    sha256_hex(raw_arguments_json)
  )
```

- `raw_arguments_json` 保持模型输出原样，不解析、不重排；换行分隔避免字段边界歧义。
- `run_id` 让“同 session 的不同 run 的相同 call id”不会误复用；`tool_name` 避免工具改名/路由变化
  后误认；未来若需要工具契约版本，使用新的域前缀 `idem:v3:` 而不是改 v1/v2 字节格式。
- 兼容规则：日志/checkpoint 中已存在的 `idempotency_key` **是权威值，永不重算/改写**；新调用写 v2；
  续跑旧 checkpoint 时，已有 v1 key 照常作为不透明去重键使用，缺键的旧 record 补 v2（当前逻辑补
  v1，需要迁移并加旧日志兼容测试）。
- 键本身不包含参数正文；可以出现在日志/UI，不需要脱敏，但不能反推正文。
- 工具执行器必须把 `call_id`/幂等键交给支持 `ByKey` 的工具；仅在工具内部用参数拼 key 不算完成契约。
  不在本 RFC 实现 `Tool` 签名；M 阶段给工具执行上下文增加只读 `ToolCallContext { call_id, idempotency_key }`
  或等价注入点，并保证所有执行路径（普通工具、MCP、PTC）共享。

### D4 回执事件 `tool.receipt`

#### 关联与位置

- `EventKind::ToolReceipt(ToolReceiptData)`，wire `type = "tool.receipt"`。
- 关联组：`Correlation::StepOnly`（需要 run/turn/step/trace；`call_id` 在载荷中，和
  `tool.call`/`tool.result` 对齐）。
- 事件顺序（新写入）：`tool.call` → 审批/veto →（实际执行）→ `tool.receipt` →
  `tool.result` → checkpoint/后续事件。
  - 回执先于模型可见结果落盘，保证“已确认完成”不会因结果落盘前崩溃而丢失。
  - 崩溃在回执之后、`tool.result` 之前：续跑看到 receipt，**不重新执行**；追加一条恢复
    `tool.result`（新事件，不改旧行）或在恢复路径消费回执后继续（实现时二选一并写测试）。
  - 崩溃在副作用之后、回执之前：`tool.call` 无 receipt/result；按契约处理（见 D6）。
  - 只读/无副作用工具不写 receipt；审批/veto 未执行时以配对 `tool.result` 记录拒绝。

#### 载荷草案

```rust
struct ToolReceiptData {
    call_id: CallId,
    tool: String,
    effect: EffectClass,
    idempotency_key: String,
    attempt: u32,                 // 从 1 开始；同一 call/key 的重试递增
    status: ReceiptStatus,
    /// 稳定错误/说明码；不写敏感正文。
    error_code: Option<String>,
    /// 只引用已有审批/策略事件的 ID，或省略。
    approval_id: Option<String>,
    /// 可选的目标标识（工作区相对路径标签、资源标签或摘要）；不得写绝对路径/正文。
    target: Option<String>,
    /// 可选的结果摘要（哈希/计数等证明），不写大文本。
    evidence: Option<ReceiptEvidence>,
}

enum ReceiptStatus {
    Applied,       // 外部效果已确认发生（可回放事实）
    NotApplied,    // 已确认未执行/未产生外部效果（含审批拒绝后的未执行）
    Unknown,       // 执行可能已发生但结果未知；必须进入确认/补偿路径
    Compensated,   // Applied 之后已补偿/回滚；需另有补偿证据
}

struct ReceiptEvidence {
    digest: Option<String>,       // 内容/产物摘要（算法前缀+hex）
    count: Option<u64>,           // 例如写入文件数/字节数
    detail_code: Option<String>,  // 稳定、非敏感的补充码
}
```

说明：

- `Applied`/`NotApplied`/`Unknown`/`Compensated` 直接对应方向文档 §6.2 的对账三态。
  “工具返回错误”不等于 `NotApplied`：只有在工具能证明副作用未发生时才能写 `NotApplied`；
  否则写 `Unknown`。这样不会把不可幂等操作误判为可重做。
- `attempt` 使同一调用的重试可追溯；旧 attempt 的记录不被覆盖。fold 以同一 call/key 的最新
  attempt 为准，但在同一 key 出现多个 `Applied` 或 `Unknown` 与 `Applied` 冲突时记录 fold issue
  供 UI/校验展示，不静默丢弃。
- 回执是事实，不替代 `tool.result`：前者回答“外部世界怎样了”，后者是模型可见的工具结果。
  对于 `ReceiptPolicy::Required` 且 `status != Applied`，不能向模型假装调用成功；恢复路径必须显式
  返回 `Unknown`/`NotApplied` 的错误码或要求确认。
- 回执由 loop/执行器在拿到工具观测后写入；工具只通过类型化接口返回结构化结果/错误，不直接写日志。

#### fold / 投影

- `SessionView`（或新的回执投影）提供 `receipts: Map<CallId, Vec<ToolReceiptData>>` / 按 key
  查询；纯函数、无常量/时钟。
- fold 校验：receipt 的 `call_id` 必须在先有 `tool.call`；receipt 所属 step 关联必须有效；
  缺回执（`ReceiptPolicy` 未知时）不报错但 UI 标注“未验证”；旧日志无 receipt 全部按 legacy。
- 不把完整参数/工具输出复制到 receipt；投影层若需要高亮文件变更，引用 `workspace.changed` 等已有事实。

### D5 预算事件 `budget.exhausted`

#### 载荷草案

```rust
struct BudgetExhaustedData {
    boundary: BudgetBoundary,     // ModelCall / ToolCall / SubagentStart / TeamStart / Turn / Run
    reason: BudgetReason,         // Steps / Tokens / Wall / Cost / Concurrency / ChildLimit
    limit: BudgetLimitValue,      // 触发项的有效上限（带单位）
    usage: BudgetUsageData,       // 触发时的累计用量（input/output token、cost、tool_calls、wall_ms、steps）
    /// 子/团队预算事件的有效来源；根预算时为 None。只写 session id，不写正文。
    inherited_from: Option<SessionId>,
}

enum BudgetLimitValue {
    Steps { limit: u32 },
    Tokens { limit: u64 },
    Wall { limit_ms: u64 },
    Cost { limit_usd: f64 },
    Concurrency { limit: u32 },
    Children { limit: u32 },
}

struct BudgetUsageData {
    steps: u32,
    input_tokens: u64,
    output_tokens: u64,
    cost_usd: f64,
    tool_calls: u32,
    wall_ms: u64,
}
```

- `EventKind::BudgetExhausted(BudgetExhaustedData)`，wire `type = "budget.exhausted"`。
- 关联组：`Correlation::RunOnly`（预算归属一次 run；子会话各自是自己的 run + header `parent_id`）。
- 何时写：每次预算检查判定耗尽且即将停止/取消该边界时写一次；同一 run 重复触发只写一次
  （fold 也按 run 去重并保留首次原因）。不把“接近上限/剩余额度”做成高频日志。
- `BudgetLimits` 的配置/继承目前没有日志事实；为了让耗尽事件自解释，事件携带触发项的有效上限与
  用量。**可选扩展**（需确认）：在 run 开始时写一条 `budget.limits`（RunOnly，含完整有效 limits 和
  `inherited_from`），用于验证未耗尽运行和父子预留；本 RFC 不默认新增第三种预算事件，先验证
  “耗尽事实”是否足够。
- 预算耗尽不是“失败吞掉状态”：写事件后保留当前 turn/step 已完成的事实；`turn.ended`/`run.finished`
  仍按现有结构写（可能仍是 `Error{budget_exceeded}`，不改旧 payload）；新的回放/投影以
  `budget.exhausted` 为权威原因。steps/tokens 仍可同时保留既有 `MaxSteps`/`MaxTokens`
  reason，避免破坏旧消费者。
- 父子账本：`run.checkpoint.budgets` 是**该 run 自身**的用量；父会话汇总通过 session header
  `parent_id` + 每个 run 的 checkpoint/usage 计算，不能把子 run 的用量重复加进父 run 的
  `Budgets`。若父预算需要为子代理预留/共享额度，M 阶段先实现“显式分配的有效上限 + 子 run
  记录 `inherited_from`”，再考虑并发预留；本 RFC 不冒充已经强制的共享账本。
- 未知模型保持 `unpriced`：cost 上限遇到未定价路径时不能猜价；策略应显式拒绝或要求确认，
  并在 `BudgetExhaustedData.reason` 使用可解释的稳定码（或单独的 `UnknownPrice` 边界/原因），
  不把未知费用记为 0。

### D6 崩溃恢复对账矩阵

恢复以日志事实为准，不以内存状态为准：

| 已有事实（同一 call） | 动作 |
| --- | --- |
| `tool.call` 有，receipt/result 都无；工具 `Pure` 或 `ByKey` | 复用幂等键重试（`ByKey` 必须由宿主去重）；不改变 call_id |
| `tool.call` 有，receipt/result 都无；`NotIdempotent`/`Unknown` 副作用 | 不自动执行；生成/投影 `Unknown`，要求确认/补偿，保留可恢复位置 |
| receipt `Applied`，无 result | 不重新执行；追加恢复 `tool.result`（或等价恢复结果）后继续；记录尚未写 result 的缺口 |
| receipt `NotApplied`，无 result | 可安全重试（若仍需要执行）或按错误收尾；不重复已证明未发生的外部效果 |
| receipt `Unknown`，无 result | 禁止自动重试；进入确认/补偿路径，写结果或保持可恢复的明确状态 |
| result 已有，receipt 缺失（效果类工具） | 不重新执行（已有模型结果）；fold 标注“回执缺失/未验证”，不补写历史；新日志按 D4 顺序应避免此形状 |
| receipt `Applied` + result 已有 | 无动作；后续按新调用/key 处理 |
| 审批/veto 拒绝且有配对 `tool.result` | 不重新执行；不产生外部副作用；无需补 receipt |

验收重点：在 side effect 之后、`tool.result` 之前强杀（可幂等路径）重启不重复；不可幂等路径必须
停在 `Unknown`/确认；未知结果有显式状态；`Unknown` 不被 `Failed` 或 `NotApplied` 吞掉。

### D7 版本与兼容

- 本轮新事件类型不改变 `SessionHeader.schema = 1`；旧 reader 跳过未知事件并告警，旧二进制仍可打开
  新日志但看不到新事实，符合 B2 的可回滚读取。
- 新载荷结构遵循现有 `deny_unknown_fields` 约定；**任何字段变更都视为新 schema**，通过新的
  `type` 名称（如 `tool.receipt.v2`）或未来 session schema 迁移，并让 fold 同时支持旧/新类型；
  不做“同一 type 偷偷加可选字段”——旧 reader 会因未知字段失败。
- 新 reader 必须读旧日志：无 receipt/budget 事件时不失败；回执缺失按 legacy/unverified；
  `fold`、golden JSON、往返、未知类型跳过、截断恢复测试一起交付（M 阶段实现时）。
- 隐私：新事件只记录 ID、枚举、计数、摘要与稳定错误码；`target` 使用工作区相对标签/资源摘要；
  不写 key、完整 prompt、文件正文或绝对路径。

## 4. 实施拆分（M 阶段，不在 F 阶段执行）

1. `drust-tools`：`EffectContract`/`EffectClass`/`IdempotencyPolicy`/`ReceiptPolicy` 与向后兼容默认值；
   所有内置工具可列出元数据；未知工具默认保守。
2. `drust-tools-builtin`：逐个审计副作用分类、审批默认、超时、幂等与回执；写类工具产生回执观测；
   不把日志写入工具内部。
3. `drust-session`：新增 `tool.receipt` / `budget.exhausted` 变体、wire 名、关联、fold、往返与
   reader 兼容测试；保留 schema 1。
4. `drust-agent`：幂等键 v2、`ToolCallContext` 注入、回执先于 result、恢复矩阵、预算事件写入；
   崩溃/kill 测试使用临时文件/子进程而非 sleep 猜测。
5. `drust-runtime` / `drust-team` / telemetry：子代理预算继承与显式预留、父子汇总不重复计费、
   回执投影/查询入口；headless 通过 SessionHost 暴露只读视图（不在本轮）。
6. `drust-projection` / CLI / 桌面：投影与只读验证面；UI 必须区分 receipt/legacy/unverified 与
   replay/live、预算耗尽原因。

## 5. 待确认问题（维护者）

1. 是否接受“新增 `tool.receipt` + `budget.exhausted` 两个事件类型、不提升 session schema”的方案？
   方向文档的默认倾向是优先不新增；若不接受，请选择 schema 2 扩展或退回更弱的审计承诺。
2. `EffectClass`/`ReceiptPolicy` 的默认值：未知工具是否默认 `Unknown + NotIdempotent + Required`
   （更安全但会要求更多确认/审批）？哪些内置工具允许 `ReceiptPolicy::Summary/None`？
3. 回执先于 `tool.result` 的排序及“receipt 无 result”的恢复结果处理，是否同意追加恢复
   `tool.result`（新事件、不改旧行）或另有恢复策略？
4. 预算是否需要在 run 开始时额外记录 `budget.limits`（用于未耗尽运行和父子预留校验），还是先只记录
   `budget.exhausted`？父子预算是显式分配还是运行时共享扣减？
5. 幂等键升级为 v2 后，旧 checkpoint 已有 v1 key 保留为不透明键；缺键旧记录补 v2 是否可接受？
6. 审批/veto 拒绝的外部副作用工具是否需要写 `NotApplied` receipt，还是只保留配对 `tool.result`？

## 6. 结论

在“日志是唯一事实源、旧日志必须可读、不可重写历史”的约束下，建议的最小方案是：

> **一次调用 = `tool.call` + 可选 `tool.receipt` + `tool.result`；一次预算停止 =
> `budget.exhausted`（不改旧事件结构、不提升 session schema）。**

这是对“优先不新增事件类型”的偏离，但它是为了满足 B2/B5 的兼容性要求；如果维护者更看重
事件类型数量，可选择 schema 2 扩展路线并在 M 阶段重新评估旧二进制兼容成本。无论选择哪条，
本轮不修改 `EventKind`，等 Q4 决策后再进入 M 实现。

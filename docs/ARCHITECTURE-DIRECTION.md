# DeepRusting 方向与实施工作单：契约原生的本地 Agent 运行时

> 状态：现行方向；**F 阶段主体已完成（2026-12-16，F1–F6；Q3/Q4 待维护者确认），M 尚未开始**。
> 不是已完成工作的记录：完成细节已并回 ARCHITECTURE/TODOS 与本文件 §8.1 状态；Q3/Q4 未决。
> 基线：main @ 8e71e29（F5 后，F6 文档/门禁随后提交）。apps/desktop 仍有未提交在途改动；实施前先看 git status，不要覆盖。
> 适用：交给实施 agent 的工作单，也作为维护者的方向基线。
> 必读：AGENT.md、ARCHITECTURE.md、TODOS.md、docs/DSH-ALIGNMENT.md、docs/HOST-TURN-OWNERSHIP.md。
> 冲突处理：本文件不改变 AGENT.md 的三条不变量和 B1–B25；如与硬约束冲突，先停下来问维护者。

## 0. 给实施 agent 的规则

1. 这是一个商业产品，不是个人玩耍项目。每个阶段都必须有真实入口和用户可见结果，不能只有内部 API。
2. 按 F → M → B → X 顺序做：F 是契约与正确性，M 是可演示的产品楔子，B 是上线硬化，X 是平台化。不要为了“像 Cordis”提前做 X。
3. 不要在 apps/desktop 的在途改动上硬覆盖。先协调/提交桌面改动，再动桌面文件。
4. 不新增没有调用方的公共 API、没有产品路径的内核抽象、没有验收测试的“架构准备”。
5. 跨 crate、跨服务、跨插件、跨进程的接口按“边界皆契约”交付；无类型字符串只允许出现在外部协议边界。
6. 保持现有不变量：日志是唯一事实、fold 是纯函数、证据与事实分离、工具不写日志、审批/veto 顺序、沙箱 fail-closed、预设是唯一接线处、隐私不落敏感值。
7. 完成一项就同步文档：README/ARCHITECTURE/TODOS；完成的工作单不要留在 docs；本文件只保留仍有效的方向和未完成项。
8. 标为【待确认】的事项不要自行拍板；标为【已定】或给出默认方案的技术事项可直接执行，但改动公共行为前必须先补测试和文档。

## 1. 方向

【已定】产品北极星：**可验证的自主执行（verifiable autonomy）**。

用户买的不是“插件平台”，而是敢把真实任务交给本地 Agent：预算有上限、崩溃能续、执行有回执、每步可解释。对外承诺固定为四件事：**预算可控、崩溃可续、执行有回执、每步可回放**。

【已定】架构宪法：**一切边界皆契约**。

契约必须可执行、可验证、可追踪；做不到的只能算约定，不算契约。能编译期强制的用 Rust 类型、所有权和 Send/Sync；不能的用构建期校验、运行期拒绝和证据日志。

【已定】项目定位：

- 不是 Cordis 兼容层，不是 DSH 功能复刻；是 Rust 原生的本地 Agent 运行时。
- DSH 的“一切皆插件”继续作为能力组合范式；本项目的主原则是“一切边界皆契约”。插件是能力的交付方式，契约才是可信执行的核心。
- Rust 原生运行时的形状是：静态热路径、显式生命周期、动态只在边界、扩展走外部协议。

【已定】明确不做：Cordis Proxy/Reflect/Fiber 运行时、进程内 ESM/Rust 热替换、通用字符串服务注入、以功能数量追赶 DSH、以 Rust 速度作为主要卖点、在用户规模不足时做插件市场。

### 1.1 商业化楔子（默认假设，需真实用户验证）

- DSH 官方本身在快速覆盖通用能力；**功能对等不是竞争策略**。只做“更少的 DSH + Rust”既没有定价权，也会被官方持续覆盖。
- 默认楔子假设：**需要让本地 Agent 长时间执行真实任务、同时关注预算与审计的 Windows 开发者/技术团队**。关键是“敢放权”：预算可控、崩溃可续、执行有回执、每步可回放。
- 首批不靠插件生态取胜：先用 MCP/ACP 接入外部能力；插件市场和商店属于 X 阶段。没有用户规模前，空市场只会消耗工程资源。
- Q1 的最终用户/细分市场由维护者通过真实访谈决定，不由实施 agent 猜；在 Q1 确认前，只做通用的契约、回执、预算基础设施，不做垂直功能。

## 2. 背景与基线

### 2.1 三家对比结论

- **DSH**：真正的 Cordis 内核，Context 代理、Reflect、Fiber epoch、事件、Effect、Loader/HMR 都在产品主路径上；目标是通用、可扩展的 Agent 平台。
- **deeppyro**：Cordis 风格的原生 Python 简化实现，保留五类抽象，但去掉依赖响应式重载、内部事件和动态加载。
- **deeprusting**：编译期插件 DAG + 类型化服务表 + 显式所有权分层；不是 Cordis 运行时，也不应该为了“像 Cordis”变成它。

### 2.2 当前已落地（不要重做）

- Runtime 已收缩为只持有 kernel 与 writer 的薄 facade；专用服务字段已移除。
- provider/session 所有权已在插件：runtime-provider 提供 LlmService + ModelInfoService，runtime-session 打开会话并提供 SessionService + SessionHandle。
- HostServices / Host / TurnContext 已实现：长期宿主资源与每轮状态分层，但产品入口尚未采用。
- capability preset / inactive 行、runtime-policy 一插件四服务、旧策略行迁移已落地。
- 非 standard 预设只继承 CORE_RUNTIME_ROWS（provider/tools/approval/sandbox/policy/prompt/session/telemetry/agent/projection）；标准预设写全 17 条 runtime 行。

### 2.3 已确认的缺口（本工作单要处理）

- TeamPlugin/GoalPlugin 的 provides() 与实际 apply 可能不一致；内核不做 post-apply 校验。
- 工厂阶段 build() 失败绕过 fail_fast/critical/BuildReport，直接中止装配。
- Ctx::effect、Kernel::reload 只在 kernel 单测出现，生产路径没有使用，却仍作为公共能力存在。
- 服务表是 last-writer-wins；raw/any 通道、Kernel::services() 可以绕过类型化契约；服务覆盖不校验来源。
- Host/Turn 分层只有测试使用；headless/桌面仍每轮 Runtime::build。
- 真实产品能力（可回放、副作用回执、预算硬约束）还没有成为默认 UX 和发布验收项。
- 还没有外部扩展协议、安装/自动更新/崩溃报告/遥测等上线基础设施。
- 当前 apps/desktop 有在途 UI 改动；不要让本工作单的实施与它们相互覆盖。

### 2.4 为什么不是“再补几个 Cordis API”

DSH 的强大来自一个统一的动态模型：同一套 Context/Fiber/Effect 在能力、配置、事件、清理上反复复用。deeprusting 的内核是静态 DAG；如果没有一整套动态生命周期、隔离和加载器，只补几个同名 API，只会得到“看起来像 Cordis、行为和承诺不一致”的半成品。

正确的路线是把 Rust 的强项（静态契约、所有权、确定性、性能）变成产品原则，而不是把 JS 的动态魔法硬塞进 Rust。

## 3. 项目宪法：一切边界皆契约

### 3.1 什么算契约

每一条跨越边界的接口，必须能回答四个问题：

1. **承诺什么**：能力、输入/输出、错误语义、版本。
2. **要求什么**：依赖的服务、权限、配置、前置条件。
3. **改变什么**：是否有外部副作用、能否幂等、如何补偿、超时与预算影响。
4. **留下什么证据**：事件、回执、日志、可重放的重建方式。

回答不了这四问的接口，不得进入核心。

### 3.2 契约的强制层级

| 层级 | 手段 | 例子 |
|---|---|---|
| 编译期 | 类型、所有权、生命周期、Send/Sync、newtype/typestate | 服务 trait、工具参数、scope 归属 |
| 构建期 | 服务依赖图、provides 与实际提供比对、schema/manifest 校验 | 插件装配、配置 schema、扩展清单 |
| 运行期 | 权限、预算、超时、幂等、回执、拒绝/终止 | 工具调用、子代理、MCP 调用 |
| 证据层 | 追加日志、纯函数 fold、replay/verify | 会话日志、trace、回执 |

**硬规则**：一个契约至少要在编译期、构建期、运行期三层之一有真实执行方式；三者都没有的，只能算文档约定，应该从公共承诺中删掉。

### 3.3 Rust 的契约边界（别说过头）

Rust 没有内建的 Design-by-Contract 语言机制，也没有 require/ensure/invariant 语法。它强在：

- 类型和 trait 检查结构契约；
- 所有权/借用/生命周期检查资源与别名契约；
- Send/Sync 把线程安全契约编译期化；
- unsafe 的前置条件/实现不变量是安全契约，但只靠文档和 unsafe 标记，编译器不证明语义；
- 行为契约（幂等、副作用、预算、权限、错误语义）仍要靠测试、运行时守卫和证据系统。

所以：**不要声称“一切契约 Rust 都会检查”。准确说法是：能静态化的契约在 Rust 中零成本强制，不能静态化的契约必须显式设计执行与证据。**

也正因如此，不要为了“契约化”把每个内部类型都变成 dyn Trait；模块内部用具体类型，能力边界才用 trait/协议。

### 3.4 边界事实：日志是证据

- 会话日志是唯一事实；UI、回放、评测、审计都从它投影。
- 任何影响模型输入的东西都必须能从日志或日志引用的不可变数据重建。
- replay 指“使用录制响应的确定性回放”，不是把 live 模型再调一遍；live 重跑必须单独命名。
- 回执、预算、审批、拒绝、工具结果都必须有可回放的事件或投影，不能只存在内存/日志文本里。

### 3.5 权限与预算先于执行

- 没有预算的自主运行不进入产品路径；预算在工具/子代理/进程边界前检查。
- 权限和沙箱是运行期拒绝机制，不是提示词建议。
- 预算、权限、回执要能继承和汇总到会话/子代理，不能各自另开一套账。

## 4. Cordis / DSH 取舍

| Cordis 机制 | 取舍 | Rust 原生做法 |
|---|---|---|
| Context Proxy、ctx.service、traceable/shadow、this.ctx | 舍弃实现 | 显式 Scope + 类型化 ServiceHandle；只在装配边界查表；核心热路径直接调用 |
| ReflectService、accessor、mixin、@Inject | 舍弃反射 | 显式注册 ServiceRegistry；服务用 trait/struct 方法，不做动态属性 |
| Service 基类、构造即注册 | 改造 | Plugin trait + 显式 provide；装配期注册，构造器不搞隐式注册 |
| inject、PENDING、FAILED | 改造语义 | 构建期校验依赖；显式 Waiting/Active/Failed/Stopped；start 返回激活结果；不保留静默 PENDING |
| Fiber epoch、自动卸载/重载 | 不对齐 | Scope 生命周期 + generation；只有明确标记的可替换服务槽才支持 watch/ArcSwap；普通服务构建后冻结 |
| Effect/disposer | 改造 | 同步资源 RAII/Drop；异步资源显式 shutdown().await + JoinSet/CancellationToken；不依赖 async drop |
| Events 五种派发模式 | 照抄语义，改造实现 | 事件用 enum/trait 定义，派发模式固定在类型上；监听器归属 scope；不做 thisArg/filter 魔法 |
| isolate/intercept | 照抄隔离语义 | 子 Scope 覆盖显式服务槽；intercept 变成类型化配置参数，不做运行时元数据合并 |
| Loader/profile/bundle patch/group/inactive | 照抄配置语义 | 稳定 id、分层 patch、before/after、禁用/诊断；实现用编译期 PluginFactory + 启动时读配置，不动态 import |
| HMR、ESM/CJS 缓存替换、Node 模块加载 | 舍弃 | 配置变更重建 Scope 或重启进程；第三方/可热更新插件放独立进程或 WASM |
| Standard Schema、config update waterfall、volatile | 改造 | 内部配置 serde；UI schema 用 schemars 生成；更新显式返回 Applied/NeedsRestart；特定 volatile 字段用 ArcSwap/watch |
| internal/get、internal/set、internal/listener | 基本舍弃 | 用 Plugin::start/stop、Scope 生命周期回调、显式配置接口；不做内部钩子总线 |
| “没有特权内核” | 改造 | 保留能力 seam（能力由服务提供）；但保留一个最小的 Rust 运行时内核负责 scope/生命周期/配置/失败策略，不追求动态加载一切 |

一句话：**照抄“插件-服务-作用域-资源”的所有权语义，改造接口和生命周期实现，舍弃 JS 反射/代理/模块热替换。**

## 5. 目标运行时形态

### 5.1 作用域与所有权

目标层级是：

~~~text
Host / Process Scope       长期：provider、session store、MCP、调度、遥测、子代理 hooks
  ├─ Session / Agent Scope 可选：只放确实需要按会话/Agent 隔离的服务
  └─ Turn Scope            每轮：writer、agent loop、team、PTC、goal、workspace
~~~

- **只隔离真正会变的 service**：大部分 Host 服务以 `Arc` 共享，不要给每个 session/agent 都建一棵完整服务树。
- **默认保留每轮新的 Turn Scope**：与现有 B22 的“一轮一份 runtime”一致；只有在性能或产品需求证明必要时，才把确有长期状态的服务上移。
- **HostServices 是过渡实现**：新增长期资源前先定义 `ServiceKey` 契约，不要再向 `HostServices` 添加一个 Option 字段；等真实需求出现再演进成 Host Scope 内的服务注册表。
- **Host 采用顺序**：先把 Host/Turn 接入 headless，保持单轮行为不变并补测试；桌面等当前在途 UI 改动稳定后再接入。
- **Session/Agent Scope 不在首轮强制实现**：没有 per-agent 服务隔离的真实用例前，不要为了“像 DSH”新增一层 Scope；先以小而明确的 Turn Scope + Host 服务把产品做出来。

### 5.2 服务表与契约验证

- 装配期注册服务，**构建完成后 seal**；运行期默认不可再 provide。
- 插件实际提供的 `ServiceKey` 集合必须与 `provides()` 声明一致；不一致在构建期报错，不能只靠测试自觉。
- 每个 `ServiceKey` 只能有一个 owner；不允许后写覆盖先写。需要可替换服务槽时，必须显式声明为动态槽，并定义代际/旧句柄语义。
- `ctx.provide` 必须写入声明的契约；`raw/any` 不再作为核心服务通道。确需无类型值，放入明确的领域扩展表或外部协议边界。
- 服务取用按类型：核心路径静态类型，能力边界用 trait object；不要新增字符串服务名。
- 不反推 Cordis 的 `ctx.isolate` 符号表；作用域覆盖用显式 Scope/ServiceKey；首轮只实现实际需要的覆盖。

### 5.3 生命周期与清理

- 状态显式：Created → Active → Stopping → Stopped，失败为 Failed；**不保留静默 PENDING**。启动失败必须可报告、可回滚。
- `start` 的结果必须是“激活成功或明确错误/等待原因”；不要把“缺服务但 await 成功”当正常完成。
- 同步资源用 RAII/Drop；异步资源用显式 `shutdown().await`、`JoinSet`、`CancellationToken`。**不承诺 async drop。**
- scope 关闭顺序固定：子 scope → 自身资源 → 释放给父级；错误聚合后返回，不因一个清理失败跳过其余清理。
- provider 在使用方清理完成前不释放的语义可以保留，但只在确有动态生命周期时实现；静态每轮重建的场景不引入空转机制。
- **effect/reload 清理**：实施前清点生产调用点。截至基线，除 kernel 单测外无生产使用。F 已清点并交付
  [`docs/Q3-RELOAD-EFFECT-INVENTORY.md`](Q3-RELOAD-EFFECT-INVENTORY.md)（生产调用 0，remove/降级方案待确认）；
  默认方案仍【待确认】：删除公共 `Kernel::reload` 与 `Ctx::effect` 承诺，或降级为内部/测试 API；
  不要为了保留它们而硬造消费者。若保留，必须有真实产品路径、异步清理设计和集成测试。

### 5.4 事件

- 首轮不引入通用 Cordis Events/内部 get-set 钩子；已有的工具 veto、拦截链、session 事实事件保持原职责。
- 如果后续确需新增事件面：必须用类型化 enum/trait 定义事件和派发模式；监听器归属 Scope；禁止字符串事件名和 `thisArg` 魔法；禁止在逐 token/逐 chunk 热路径派发。
- 事件不替代服务契约：事件用于扩展/拦截/观察，服务用于直接能力调用。

### 5.5 配置与预设

- 内部配置用 serde 结构体 + 校验；UI 表单 schema 用 schemars 从配置类型生成，插件行 schema 只保留一个来源。
- 预设继续是唯一接线处：稳定 id、分层 patch、before/after、inactive、CORE_RUNTIME_ROWS 与 standard 可选能力行的边界保持。
- capability preset 是启动期组合选择，不是 DSH per-agent preset；没有 per-session/preset realm 需求前不要实现它。
- 配置更新必须显式返回 Applied / NeedsRestart 等结果；不做 Cordis 式 internal/config、commit、update waterfall；配置持久化属于宿主/配置存储，不属于插件。

### 5.6 失败模型

- 统一失败规则：工厂构造失败、插件 apply 失败、激活失败都使用同一套 critical/fail_fast 语义，并进入可查询的 BuildReport/诊断；不能再出现“工厂阶段失败整次中止、apply 失败可继续”的双重标准。
- 非 critical 失败不能让已产生的半成品泄漏；失败必须回滚当前 scope 并记录原因。
- `BuildReport` 至少能看到 applied/failed/missing_optional/inactive 与失败阶段；不能靠 stderr 或字符串猜。
- 隐私与脱敏保持：错误中不落 API key、完整 prompt 或用户绝对路径（必要时只记录 hash 或路径标签）。

### 5.7 扩展边界

- 第一方能力继续编译进二进制；第三方工具先走 MCP，第三方 Agent 先走 ACP/进程协议。
- 进程内动态 Rust 库插件不进入路线：Rust ABI 不稳定；外部插件用独立进程或 WASM，带版本化 manifest、能力声明、权限、沙箱和签名。
- 插件市场/商店属于 X 阶段；没有真实供给和用户前不做。
- 调度、权限、预算、回执必须对扩展调用同样生效，不能有“插件绕过审批”的快路径。

### 5.8 性能约束

- 热路径静态：Agent loop、LLM 流式解析、JSON、工具执行使用具体类型/泛型；动态分派只在能力边界。
- 服务解析、权限/预算策略、事件派发在 scope/turn/step 边界完成并缓存；不要在每个 token 上查表、加全局锁或做 JSON 克隆。
- 尽可能用 `Arc` 快照、不可变配置、`ArcSwap`（仅在需要热变化的少数槽）、有界 channel 和背压；不跨 await 持锁。
- 先测量再抽象。若每轮重建 kernel/Turn Scope 成为真实瓶颈，再基准驱动地把可复用服务上移；不要提前做复杂缓存。
- 不是追求“每纳秒最快”，而是：**静态热路径接近静态内核性能，动态边界只在低频路径付费。**

## 6. 产品能力：应该创造什么

### 6.1 Agent Flight Recorder：可回放的运行证据

**目标**：任何历史 session 都能解释“模型看到了什么、工具实际做了什么、策略/审批为何放行或拒绝”，并能确定性 replay。

要求：

- 从日志重建模型视图；系统提示、工具 schema、上下文、运行时事实等影响请求的输入必须可从日志或其引用的不可变数据重建。
- recorded replay：使用录制的 provider 响应重放，必须与 live 调用明确区分；不能让用户误以为 replay 是重新调模型。
- 支持从任意完整 turn fork，并比较两个分支的消息/决策/成本/副作用差异。
- UI/CLI 明确标注 replay/live、成本、审批、副作用回执；失败/中断/预算停止都要可复盘。
- 若为了重建证据需要新增事件，严格遵守 B5（变体 + name + correlation + fold + 往返测试），并处理旧日志兼容。

验收：录制会话逐字节重建模型视图；相同录制输入 replay 结果稳定；fork 对比可展示差异；损坏/未来版本日志显式拒绝。

### 6.2 Effect Receipts：副作用回执与崩溃恢复

**目标**：让用户知道外部世界被改了什么、能否重试、失败后怎么继续。

要求：

- 工具契约增加副作用类别、权限、幂等策略、超时和回执信息；不能只靠工具函数内部随手写文件。
- 幂等键绑定 session/run/call；重试前查已有回执；对不可幂等操作，默认要求授权或一次性确认。
- 崩溃恢复必须先对账：已确认完成 → 不重做；未执行 → 可重做；结果未知 → 明确进入“需确认/需补偿”路径。
- 禁止承诺所有副作用 exactly-once；回执和补偿只在能证明的范围内保证。
- 回执应成为可投影、可检查的事实；不能只存在于 UI 或内存。

验收：模拟写入文件后、记录结果前强杀，重启不重复操作（可幂等路径）；不可幂等命令要求明确授权；未知结果有显式状态；审批/veto 被拒绝时仍写配对 tool.result。

### 6.3 Budgeted Autonomy：自主有硬预算

**目标**：用户可以给 Agent 一个任务，明确知道最多花多少、跑多久、开多少并发。

要求：

- 预算契约至少覆盖现有 max_steps/max_tokens/max_wall_seconds/max_cost_usd；并发上限、子代理数量/深度等按实际能力纳入同一策略，不要散落成未校验配置。
- 预算随父会话继承到子代理/team/异步任务；子代理账本带 parent_session_id，不能重复计费到父会话。
- 预算检查发生在模型调用、工具调用、子代理启动等边界，并支持取消/优雅收尾；耗尽必须是可回放的事实/状态，不是只返回错误码。
- 未知模型保持 unpriced 语义（B13）；不要猜价格；需要强成本上限时，未定价必须显式拒绝或要求用户确认。
- 预算耗尽不等于失败吞掉状态：保留已完成的 turn/step 和可恢复位置。

验收：单步、工具、子代理的超限测试；父/子账本汇总；取消时预算/使用量与日志一致；未知模型路径明确。

### 6.4 外部扩展与产品化

**首轮不做**；但契约要为它留边界：

- 按 B17，MCP 仍是装配期快照，改配置下一轮生效；不要让 MCP 成为绕过权限/预算的后门。
- 将来第三方工具/Agent 用独立进程/WASM + 版本化协议，不放进程内热加载。
- 插件市场和商店在 X 阶段再评估；之前先证明用户愿意为可验证自主执行付费。

### 6.5 产品入口

- CLI/headless：至少提供只读的回放/校验/回执/审计查看能力（命名由实现定，但必须真实可用，不是 debug flag）。
- 桌面：把 Flight Recorder、回执、预算展示进用户流程；不能只是聊天窗口 + 设置页。
- 这是产品要求，不是“以后加 UI”：M 阶段必须有至少一条用户可走通的真实路径。

## 7. 模块改造意见

### 7.1 阶段图例

- **F（Foundation）**：契约、正确性、失败语义、所有权基础设施；在新增产品能力前先完成。
- **M（MVP wedge）**：首个可演示/可试用的商业化楔子，必须有真实用户入口，不能只有内部 API。
- **B（Beta/上线）**：上线硬化、产品化、安全与分发。
- **X（Platform）**：PMF 之后的平台化；本轮不排期。

### 7.2 crate 工作单

| 模块 | 阶段 | 改造意见 | 最低验收 |
|---|---|---|---|
| `drust-core` | F | 保持纯数据层：ID、消息、时间。只在两个以上 crate 需要时新增共享身份/版本类型（如 receipt/effect/budget 的 ID）；不得引入 IO/tokio/时钟。 | 依赖清单不变或更少；B1 分层检查通过；新类型 serde 往返。 |
| `drust-session` | F/M | 把日志做成证据系统：明确事件/回执/预算/幂等的持久化模型与版本兼容；往返、回放、截断恢复测试；新状态必须用新事件表达。不准 UI 私存业务状态。 | 录制会话 replay 重建一致；旧日志 decode 不回归；新事件按 B5 四件套；崩溃/截断测试。 |
| `drust-kernel` | F | 构建后 seal 服务表；记录实际提供的 ServiceKey 并与 provides() 比对，不一致直接失败；拒绝重复/未声明/非 owner 覆盖；raw/any 退出核心服务表；按 5.3 清理 effect/reload 的公共承诺。 | 新增 provides_mismatch、sealed_service_table、reject_overwrite 测试；Team/Goal 契约测试通过；不存在未验证的服务覆盖路径。 |
| `drust-presets` | F | 保留声明式层叠、inactive 三态、CORE_RUNTIME_ROWS 与 standard 可选能力行的边界；capability preset 仅做启动期组合；不引入 runtime 模块加载；用户覆盖只来自预设/plugins.toml。 | minimal/standard/inactive/旧行迁移测试；预设变更不改代码就能装配/降级；文档与 AGENT B9 一致。 |
| `drust-plugin-schema` | F/B | 插件行 schema 只保留一个来源；优先从 serde 配置类型派生/校验 JSON Schema，避免手写漂移；如有契约/权限元数据，单独建模而非塞进配置 schema。 | schema 与 serde 结构的漂移测试；插件页与契约测试使用同一 schema；缺失 schema 的 runtime 行仍被拒绝。 |
| `drust-runtime` | F/M | 工厂构造失败进入统一 critical/fail_fast/BuildReport；生产路径用 Host/Turn；不要把新能力加回 Runtime 字段；HostServices 不再靠新增 Option 字段扩展，长期资源必须走 ServiceKey/契约；新增失败/诊断测试。 | 非 critical 工厂失败不会中止整体或明确声明为 fatal；headless 使用 Host/Turn；装配前能验证 actual provides；无新增 Runtime 专用字段。 |
| `drust-agent` | F/M | 在 loop 边界落实预算/权限/回执/取消契约；工具副作用经统一回执，不靠工具私自写日志；保留静态循环、类型化拦截链、审批/veto 顺序；支持 grace shutdown。 | 强杀恢复不重复副作用（可幂等路径）；预算检查/继承/终止测试；取消和失败状态可回放；replay 等价测试。 |
| `drust-tools` | F | Tool 契约增加副作用类别、权限需求、幂等策略、超时/成本影响、回执元数据；提供向后兼容默认值；运行时按契约执行，不靠文档。 | 所有内置工具可列出契约元数据；缺权限/审批的负面测试；没有走默认“未知工具就直接执行”的后门。 |
| `drust-tools-builtin` | F/M | 逐个审计 fs/shell/web/skill/memory/goal/todo 等工具：副作用分类、幂等性、审批默认、沙箱/权限、回执；不可逆操作必须显式授权；保持 plan mode 读门。 | 每个工具至少一个成功 + 拒绝/失败测试；写类工具带回执；沙箱/审批/plan 路径回归；不把日志写入工具内部。 |
| `drust-llm` | M | 稳定 provider 契约：请求/回复、流式、取消、超时、usage/计价元信息；不在 trait 中绑定某个厂商；为确定性 replay/record 预留清晰边界。 | 契约测试覆盖流式、取消、错误；usage 元信息可被预算/遥测读取；不泄露 key。 |
| `drust-llm-deepseek` | M | 只实现 wire 适配与厂商能力；遵守统一契约、usage、取消；不得在 agent 或 runtime 写厂商特判。 | 离线 SSE/分片/tool_calls/usage 测试；取消时资源释放；模型/kind 记录符合隐私规则。 |
| `drust-llm-openai` | M | 同上；优先保证 OpenAI 兼容端点的稳定与可测试性。 | 同上；fake server 端到端覆盖。 |
| `drust-llm-anthropic` | M | 同上；Anthropic Messages/SSE 专有差异留在适配层。 | 原生 wire 测试；错误/取消/usage 测试。 |
| `drust-llm-catalog` | F | 仅做编译期 provider 候选注册和元数据；runtime 不硬编码候选；未知 kind 明确报错。 | catalog 增删/未知 kind 测试；新 provider 无需改 runtime/headless。 |
| `drust-mcp` | B | MCP 当成外部工具协议：与 tools 契约映射（schema/权限/审批/超时/回执）；遵守 B17 装配期快照；启动失败按 startup 策略；不得绕过预算/沙箱。 | fake MCP 成功/失败/协议错误测试；工具元数据映射；拒绝/超时/断连不挂死；不写敏感参数。 |
| `drust-sandbox` | F/B | 把权限/沙箱当成外显契约：路径、网络、进程权限的模式统一；没有隔离能力时保持 fail-closed；策略决策可审计。 | 策略类型/拒绝测试；跨平台保守行为；工具调用不会绕过沙箱。 |
| `drust-sandbox-windows` | B | 与平台无关 seam 对齐；受限 token/ACL/Job Object 的资源释放和失败路径测试；不可静默降级为无沙箱。 | 真实 Windows 集成测试；进程树清理；权限拒绝测试；失败返回明确错误。 |
| `drust-team` | F/M | 子代理/团队继承父的预算、权限、沙箱、回执链；scope 清理与取消；进度只走瞬时通道不进日志；后台上限明确。 | 子代理预算账本；父子取消；崩溃/失败回收；回执中的 parent/session 关联；不把敏感内容写 trace。 |
| `drust-schedule` | B | 计划任务契约：规则版本/持久化、宿主归属、幂等触发、错过补一次、预算/权限与普通 turn 相同；CLI/headless 不假装有守护进程。 | 持久化/重启/错过窗口/重复触发测试；schedule 触发也受预算/审批约束。 |
| `drust-ptc` | B | 运行外部 node 程序，必须沿用同一工具权限/审批/沙箱/预算，不能绕过 Registry；限定协议版本、超时和进程清理；写回执。 | 拒绝路径、超时/强杀、协议错误、预算用尽测试；不绕过工具审批；结果可回放。 |
| `drust-projection` | M | 从日志纯函数投影回执、预算、飞行记录器所需视图；投影版本与 golden JSON；不读时钟/环境；UI 不独立算业务规则。 | 纯函数/无 IO 边界测试；golden 快照；新增投影注册表/keys 测试；敏感字段不泄漏。 |
| `drust-prompt` | F/M | 保持装配确定性；所有影响模型输入的 prompt 片段/上下文必须可从日志或不可变引用重建；不把隐藏环境/时钟混入 fold；为 replay 证据提供来源。 | replay 后模型视图一致；固定输入下 prompt 稳定；新增片段有来源/测试。 |
| `drust-telemetry` | M/B | usage/预算会计、价目表、子代理归集、unpriced 语义保持；trace 只留 hash/计数/时延；不得落 key/正文/绝对路径。 | usage/预算对账测试；未知模型 unpriced；隐私扫描；子代理账本不重复计父。 |
| `drust-workspace` | B | git 快照/diff 作为可解释证据；只在明确许可的路径写入；保存快照是事实，不做静默自动回滚；若提供补偿/撤销，必须显式、可审计。 | 每轮快照/diff 测试；不在读工具里写东西；拒绝路径；大仓库/异常 git 处理明确。 |
| `drust-eval` | M | 升级成确定性 replay/回归工具：录制 provider 响应、固定输入断言、fork/分支对比、预算/回执校验；不联网；输出可机器读。 | 离线 replay golden；失败/取消/成本 case；与 headless 共用 replay 路径；CI 可跑。 |
| `drust-headless` | F/M | 把 Host/Turn 用于真正入口（先做可复用 SessionHost，保留原单轮 API 包装）；继续做窄编排层，不放 UI 规则；为 CLI/桌面暴露回执/预算/校验能力。 | Host 复用测试；单轮行为不回归；kill/resume 与 replay 集成；不增加 TUI/桌面依赖。 |
| `drust-cli` | M/B | 做产品可见的只读/验证面：至少回放、校验、回执/预算查看（命令名可设计）；保留 NDJSON/退出码契约；CLI 只是薄适配层。 | 命令 help/参数/退出码测试；CLI 走真实 headless 路径；敏感内容不进终端日志。 |
| `apps/desktop` | M/B | 把 Flight Recorder、回执、预算做成用户流程；继续 UI 只是客户端、Rust 窄命令；保持多会话串行与全局 turn-event；先协调在途 UI 改动。 | `npm run build`、桌面 `cargo test`、CDP e2e；新增信任功能有真实 UI 场景；不引入第二份业务状态。 |
| `presets/` | F/M | 维护 CORE_RUNTIME_ROWS 与 standard 可选能力行；minimal 只含 core runtime + 文件工具；新能力通过预设行接入而不是 runtime if 分支；不写旧策略行 id。 | 预设测试/清单测试；新能力可禁用/可降级；文档同步。 |
| `scripts/`、`packaging/`、`.github/` | B | 上线硬化：Windows 安装/签名、自动更新、崩溃报告/可选遥测、SBOM/checksums、全量 CI、干净机器安装冒烟；发布包不包含会话/密钥。 | 干净 Windows 安装与启动；签名/校验；升级/卸载；CI 在干净环境复现。 |
| 文档（README/ARCHITECTURE/TODOS/AGENT） | F/M/B | 每项行为变化同步三份文档；本方向文档保持为未完成工作单；完成项并回 ARCHITECTURE/README；不保留过期计划和虚假承诺。 | 文档 diff 包含测试/验收；无“实现了但文档说没有”或反向漂移；完成项及时迁移。 |
| 测试与基准（跨 crate） | F/M/B | 补契约测试、负向测试、崩溃/恢复、replay 等价、预算继承、Host 复用；为每轮开销/启动做基线测量，避免热路径回归。 | 见第 8 节；CI 全绿；新增关键测试在实现前先能失败（红→绿）。 |

## 8. 阶段门槛与验收

### 8.1 F —— 契约与正确性（先做）

**状态：主体已完成（2026-12-16）。** 提交：F1 `cde0b86`、F2 `08f7b6a`、F3 `c755d02`、
F4 `388cad2`、F5 `8e71e29`、F6 文档/门禁随后提交。F 未 push；`apps/desktop` 在途改动未触碰。
两项公开决策仍待维护者确认：Q3（公共 reload/effect 尚未删除）、Q4（RFC 已交，未扩 EventKind）。

目标：在增加任何营销型产品能力前，让现有内核的“契约”真实成立。

交付：

1. ✅ 条件 provides 修复、post-apply 对照（`ProvidesMismatch`）、seal、拒绝重复/未声明/非 owner 覆盖；
   raw/any 退出核心服务表，`Kernel::services()` 不再公开；Team/Goal 契约测试通过（`cde0b86`）。
2. ✅ 工厂构造、apply、契约校验失败统一走 `critical`/`fail_fast`/`BuildReport`（`FailureStage`、
   `inactive`），非关键失败回滚半成品（`08f7b6a`）。
3. ◐ effect/reload 清点完成（`docs/Q3-RELOAD-EFFECT-INVENTORY.md`，`c755d02`）；公共
   `Kernel::reload`/`Ctx::effect` **尚未删除**，默认删除/降级方案待 Q3 确认。
4. ✅ headless 通过 `SessionHost` 接入可复用 Host/Turn（`388cad2`）；单轮 API 保留包装；桌面未接入，
   不向 Runtime/HostServices 增加固定字段。
5. ✅ 回执/幂等/预算 RFC/ADR 已交付（`docs/Q4-EFFECT-RECEIPT-BUDGET-RFC.md`，`8e71e29`）；
   **未扩 EventKind**；建议新增 `tool.receipt`/`budget.exhausted`（兼容性理由）待 Q4 确认。
6. ✅ 每个修复/失败语义/契约/Host 测试已补；根门禁 fmt/clippy/全量 workspace test 通过。

出口标准：不存在已知的“声明与实际不一致”路径；契约验证在构建期或测试中真实生效；Host 有真实入口；
文档与实际一致。**effect/reload 的公开承诺仍待 Q3 决策后清理**，因此 F 的状态是“主体完成、
Q3/Q4 决策待确认”，不进入 M。

### 8.2 M —— 可演示的商业楔子

目标：让目标用户看到一个“敢交给它跑”的本地 Agent 产品闭环，而不是 API 演示。

必须包含一个可走通的流程：**设置预算 → 开始任务 → 桌面/终端看到执行 → 强杀进程 → 重启恢复 → 查看回执/预算 → replay/verify 复盘**。

交付：

1. **Flight Recorder**：录制响应的确定性 replay；从完整 turn fork；分支差异（消息/决策/成本/回执）；模型可见输入的日志证据链。
2. **Effect Receipts**：副作用分类/幂等键/回执；崩溃恢复对账；不可幂等操作显式授权；未知结果状态。
3. **Budgeted Autonomy**：预算继承到子代理/团队；预算耗尽可恢复、可解释；unpriced 路径明确。
4. **真实入口**：CLI/headless 与桌面至少一条完整路径；UI/CLI 显示 replay/live、预算、回执，不把 replay 伪装成 live 调模型。
5. **隐私与安全不退化**：trace/日志不含 key、完整 prompt、用户绝对路径；权限/审批/沙箱路径仍生效。

出口标准：目标用户能在干净环境完成上述闭环；kill/resume 不重复可幂等副作用；相同录制输入 replay 结果一致；至少 5 个目标用户愿意继续试用（数量由维护者验证）。没有这些，不进入 B。

### 8.3 B —— 上线硬化

目标：从“能演示”变成“能安装、能升级、能支持、能排障”的产品。

交付：

- Windows 安装包装、签名、自动更新通道、卸载/回滚说明；干净机器启动冒烟。
- 首次启动引导：provider/keychain；权限/沙箱选择；本地数据路径；隐私说明。
- 崩溃报告/可选遥测/诊断包；不默认上传 prompt 和敏感路径。
- 会话格式迁移/兼容策略；旧版本会话和回放的回归测试。
- 安全审查：插件/外部进程/MCP 权限、路径/网络/进程沙箱、依赖供应链；SBOM/校验和。
- 文档、FAQ、故障排查；支持渠道。
- 性能基线：冷启动、每轮开销、服务解析、内存、流式吞吐；没有数据就不要做性能承诺。

出口标准：干净 Windows 安装 → 首次成功任务 → 升级 → 崩溃恢复全部可操作；有可恢复故障的解释和日志；发布包通过全部门禁。

### 8.4 X —— 平台化（PMF 之后）

只有用户明确需要第三方扩展且现有 MCP/ACP 不够时，才启动：

- 版本化外部插件协议（独立进程/WASM）、manifest/能力/权限/签名/沙箱；
- 插件 SDK、安装/更新/卸载、审计；
- 团队策略、合规导出、SSO/企业部署；
- 插件市场/商店。

没有 X 才能做的功能，不要提前阻塞 M/B 上线。

### 8.5 验收测试清单

**标准门禁**（每次提交/PR）：

~~~powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo test --workspace --offline
~~~

桌面改动额外执行：`apps/desktop` 的 `cargo test --offline`、`cargo build --offline`、`ui` 的 `npm run build`，以及 CDP e2e。

**必须新增的测试类别**：

- 契约：每个插件的实际 provide 集合与 provides() 一致；late/duplicate/undeclared provide 被拒绝；非 owner 覆盖被拒绝。
- 失败：工厂构造失败、apply 失败、非 critical 失败、回滚、BuildReport/inactive 可读；没有静默 PENDING。
- 恢复：写文件/外部操作后、结果落盘前强杀；重启后已确认副作用不重复；未知结果有显式状态；审批拒绝仍有配对 tool.result。
- 预算：token/步数/时间/成本/子代理归集；超限有可回放终止状态；unpriced 不猜价。
- 回放：录制响应 replay 的模型视图一致；live 重跑与 replay 的标签/路径分离；损坏/未来版本日志显式拒绝。
- Host：headless 使用 Host/Turn；仍是一轮一份 runtime 的语义不被破坏；不新增进程级单例。
- 隐私：全仓扫描 key/绝对路径/prompt 泄漏；trace 只有 hash/计数/时延。
- 结构：B1 依赖边界；AGENT B1–B25 不回归；无新增未使用公共 API。

## 9. 明确非目标与禁止事项

- 不做 Cordis 运行时、Context Proxy、Reflect、Fiber epoch、通用事件总线、HMR/ESM loader。
- 不做进程内动态 Rust 插件（无稳定 ABI）；第三方扩展一律走协议与隔离边界。
- 不做“功能数量追上 DSH”；不为对齐而加 API；不做没有用户路径的架构准备。
- 不做 per-session/per-agent 的动态 Context/preset realm，除非出现真实需求并有审计契约；先使用 CORE_RUNTIME_ROWS 与启动期预设。
- 不做静默覆盖服务、最后写入获胜、非 owner 覆盖；不用 raw/any 绕过类型化服务表。
- 不把 trace 变成正文日志；不在日志/trace/错误中写 API key、完整 prompt、用户绝对路径。
- 不惜一切代价做性能：不用逐 token 动态查找/加锁换“灵活”；不牺牲确定性换“像 Cordis”。
- 不在 M 门槛前启动 B 的外围功能或 X 的平台功能（尤其是插件市场）。
- 不覆盖 apps/desktop 的在途改动；不在未协调时修改桌面命令/api/桥接。
- 不引入第二份会话状态、第二套业务事件模型或第二个 writer。

## 10. 待维护者确认

以下事项不是实施 agent 可以自行拍板的，默认方案只在维护者没有给出相反指示时使用：

| 编号 | 事项 | 默认建议 |
|---|---|---|
| Q1 | 首个商业用户的细分市场与楔子 | 需要维护者用真实访谈确认；在确认前只做通用的契约/回执/预算基础设施，不做特定垂直功能。默认假设：需要本地长时自主执行、关注预算与审计的开发者/技术团队。 |
| Q2 | 首发平台/支持矩阵 | 默认 Windows 优先（现有沙箱与桌面能力最强），其他平台先保证 CLI/库可用；不要把跨平台承诺写进首发宣传。 |
| Q3 | 公共 `Kernel::reload` / `Ctx::effect` 的最终去留 | **清点已完成**（`docs/Q3-RELOAD-EFFECT-INVENTORY.md`；生产调用 0，仅 kernel 单测）；默认从产品承诺中移除，保留测试/内部 `Scope` 生命周期；如保留须有真实产品路径、异步清理与集成测试。F 未删除 API，待确认。 |
| Q4 | 回执/幂等/预算事件的具体 schema | **RFC/ADR 已交付**（`docs/Q4-EFFECT-RECEIPT-BUDGET-RFC.md`）；未扩 EventKind。RFC 建议新增 `tool.receipt` 与 `budget.exhausted`（旧 reader 跳过未知类型，避免改旧载荷/升 schema 的破坏），并给出幂等 v2、回执三态、恢复矩阵与预算继承方案；Q4 默认“优先不新增事件类型”与兼容性结论有偏离，待确认后再进入 M。 |
| Q5 | 品牌、许可证、开源边界与商业模式 | 维护者决定；在 B 阶段前必须明确，避免对外形成“官方项目复刻”的混淆。 |

## 11. 文档维护

- 本文件是实施工作单，不是一次性分析文章。每完成一项，更新对应状态与验收结果；完成的细节并回 README/ARCHITECTURE/TODOS，并从本文件删除过时项。
- 如果维护者改变方向，先修改本文件的宪法与决策，再写代码；不要用代码/测试“事实上决定”方向。
- 后续 agent 进入仓库时，按 AGENT.md 的阅读顺序读本文件；若本文件与 AGENT.md 的三条不变量/B1–B25 冲突，先询问维护者。

---

**最终一句话**：deeprusting 不靠变成 Cordis 获得市场，也不靠插件数量取胜；它靠“**一切边界皆契约，每一次自主执行都可验证**”形成自己的产品身份。

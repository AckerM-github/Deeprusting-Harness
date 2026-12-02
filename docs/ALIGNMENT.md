# 架构对齐：DeepRusting vs deeppyro vs DSH

> 结论先行：**日志与 fold 这一层我们已经对齐**（甚至比 deeppyro 更严格）；
> 差的是**日志之上的三件事**——投影（projection）、执行策略（executor）、生命周期（dispose）。
> 这三件决定了「任务面板 / 审批弹框 / 插件热更 / 崩溃续跑」能不能做，而不是做得好不好看。

## 0. 三方速览

| 维度 | DeepRusting（我们） | deeppyro（Python） | DSH（TS） |
|---|---|---|---|
| 底座 | 14 个 crate，约 1.4 万行 src + 3000 行测试 | asyncio，src 下 351 个 .py | cordis DI + fiber，约 80 个包 |
| 插件模型 | `Plugin{id, requires, schema, apply}` + `Ctx` 类型化服务表 | `Plugin` v3（无参 `setup`）+ `Service.provide` + `PluginContext`（`__slots__` 封闭） | `{name, inject, Config, apply}`，`ctx.effect` 管清理 |
| 装配 | bundle TOML（id/plugin/config/before/after/critical）+ `presets/{standard,minimal}.toml` | `bundle.toml` 41 个插件单层 core → 用户 bundles → `plugins.toml` patch | `cordis.patch.yml` 593 行 + `presets/*.patch.yml` 整行覆盖 |
| 事件数 | **30**（24 核心 + `run.*` 3 + `task.*` 3） | **30**（27 + `task.state/handoff/handoff.result`） | **62**（含 web/client 生态事件） |
| 流式 delta 落盘 | 否（一条 `assistant.message`） | 否 | 否 |
| fold | 纯函数，`SessionView{messages,state,pending_approvals,issues,last_seq}`，**含 tasks/handoffs/goal/plan_mode** | 纯函数，`SessionView` **含 tasks/handoffs** | projection 注册表（`ProjectionDefinition{key,stateVersion,init,apply,wire}`） |
| UI 投影 | **注册表**：8 个内置投影（transcript/todos/approvals/deliverables/session/goal/planMode/tasks） | fold → `timeline()` → SSE 11 种帧 | 投影整值 + 推送帧 |
| 工具 | **10 个内置**（fs 三件 + shell + 工作目录 + skill/memory/jobs + todo/present）+ MCP + 子代理 | 13 个内置 + 插件工具 | 37 处 `defineTool`，流水线 pre/execute/post |
| 执行器 | **`ToolExecutor` seam**，`NativeExecutor`（批内并发 + 独占屏障） | `tools/pipeline` waterfall + `PermissionGate` | **executor seam**：`native` 与 `ptc` 两实现 |
| 沙箱 | **`Sandbox` seam + Windows 受限 token/ACL**（`drust-sandbox{,-windows}`） | Windows restricted token + ACL（fail-closed 127） | `dsh-sandbox` seam |
| 审批 | `Allow/Deny/Ask{trait}`，loop 内串行 | 三处（waterfall / gate / approval-policy） | `ctx.approval` waterfall，fail-closed |
| 多 agent | `drust-team`：同进程、独立会话文件、深度 2 | `team/native_manager` + `task` 子系统 + fold 出 tasks | `ctx.subagents` provider 注册表 + `ctx.jobs` |
| 遥测 | trace/usage JSONL + **`drust eval` 离线回放** | trace/usage + **eval/replay 离线回放** | token-meter / session-stats |

## 1. 六个结构性差异

### D1 生命周期：我们注册进全局表，对方注册进作用域

我们的 `Ctx` 只有 `provide/get/require/has`，`apply` 把工具塞进 `Registry`（值注册，无句柄），
kernel 没有 dispose 链。后果很具体：插件**卸载/热更**做不了，`schema()` 虽然存在但没有任何代码消费它，
所以「插件设置页」也无从生成。

deeppyro 用 fiber：每次注册都包成 `effect`，`dispose()` **反向清理**；DSH 有 56 处 `ctx.effect`。
两者都因此能热更 volatile 配置（`plugins/settings_store.py` 用 pydantic 的 `model_json_schema` 直接生成设置表单）。

**建议**：`Ctx` 加 `effects: Vec<Box<dyn FnOnce()>>`，`register_*` 返回 guard，`Kernel::dispose()` 倒序执行；
`schema()` 接桌面设置页（先只读展示，再写回 `presets/plugins.toml`）。不要抄 fiber 的隐式树——显式列表更好测。

### D2 投影：我们每加一个状态就要改一次 DTO

`SessionViewDto` 现在只有 `id/title/cwd/createdAt/lastSeq/messages`。
而 fold 里其实已经有 `state.todos`、`state.deliverables`、`pending_approvals`——**全部没有出口**；
`goal.changed` 与 `plan.mode` 两个事件甚至被 fold 直接忽略（`fold.rs:207-208` 的 `=> {}`）。
这就是「任务面板」做不出来的真正原因：不是 UI 缺，是数据没上来。

deeppyro 的 `SessionView` 连同 `tasks/handoffs` 一起给 Web；DSH 更进一步，把投影做成可注册的类型表，
每个投影自己声明 `wire.view`，UI 拿的是整值快照而不是拼装的 DTO。

**建议**：先手写扩 DTO（`todos`、`pendingApprovals`、`deliverables`、`model`、`planMode`），
同时在 headless 留一个 `projection` 模块的雏形（`fn project(&SessionView) -> Value` 的注册表），等第三个消费者出现再抽象。

### D3 执行策略：策略正在往 runner 里长

`crates/drust-agent/src/runner.rs` 已经 1097 行（33 个函数），里面同时有：tool 派发、并行分批、超时、结果截断、审批、checkpoint、压缩、取消轮询。
deeppyro 把它拆成 `tools/pipeline.py`（pre-execute waterfall）+ `PermissionGate` + 沙箱；
DSH 直接定义 executor seam：`describe() + execute(batch)`，`native` 与 `ptc` 两个实现，
并行语义（重叠并行 + 独占屏障 + 结果按模型顺序回填）在 executor 里，不在 loop 里。

**建议**：抽 `agent::executor` 模块（先只有 `NativeExecutor`），把「分批/并行/超时/截断」搬进去，
loop 只负责 `prepare → execute(batch) → record`。PTC 等有需求时再加第二个实现。

### D4 审批与沙箱：我们有策略，没有 door

`ApprovalPolicy::Ask{approver}` 是个 trait，但桌面端固定 `Allow`，CLI 只有 `--approval allow|deny`。
deeppyro 把审批做成 `tools/pre-execute` waterfall，真正拦截在沙箱 `PermissionGate`；
DSH 的 approval 是 waterfall 且 fail-closed（拿不到答复就等于拒绝）。

**建议**：Ask 接桌面弹框（沿用现有 `approval.requested/decided` 事件，超时 → `unavailable`），
并明确 fail-closed：UI 不在线时不放行 shell。这一条和 D3 同批做，因为都需要「step 内可暂停」。

### D5 续跑：我们的恢复粒度是 run，对方是 step

我们 resume 只找最后一条 `run.started`，且**刻意不重跑**未配对的工具调用（安全，但等于放弃那一步）。
deeppyro 是 step 起点 checkpoint + `repair_open_turn` + 工具**幂等键**（`idem:sha256(session+call+args)`），
所以崩溃后能从 step 边界重跑同一步。

**建议**：先补幂等键（事件里已有位置），再考虑 step 级 checkpoint。没有幂等键的续跑只是「不崩」，不是「可续」。

### D6 多 agent：能跑，但看不见

`drust-team` 能起子会话并回收结果，但没有 `task.*` 事件，fold 也不知道有任务，UI 自然无处显示。
deeppyro 有独立 task 子系统（六态 `TaskStatus` + claim/start/complete/reopen/edit），
事件 `task/state`、`task/handoff`、`task/handoff/result` 进 fold，面板从父日志重建（冷启动也对）。

**建议**：先补 schema 里那 3 个缺失事件 + 子代理进度写 `task.state`，再做面板——顺序不能反。

## 2. 还差的「小但硌人」的能力

| 缺什么 | 对方怎么做 | 影响 |
|---|---|---|
| 提示词装配 | deeppyro `prompt-core/prompt-extension`；DSH `system-prompt`/`agent-instructions`/`persona`/`time-context` | 我们现在只有一个 `system: Option<String>`；读不到 `AGENTS.md`，模型不知道今天是几号 |
| 工作目录工具 | deeppyro `WorkingDirectory`；DSH `dsh-tool-working-directory` | cwd 固定，agent 不能「进入子目录」 |
| ask_user 工具 | 两边都有 | 模型想追问只能输出文本 |
| present / 交付物 | deeppyro `Present`；DSH `dsh-tool-present` | fold 有 `deliverables`，没有生产者 |
| 图片读取 | DSH `read_image` + `dsh-attachment` | 消息模型支持 image part，工具层没有 |
| 工具结果截断策略 | DSH `dsh-output-retention` + `dsh-spill`（大结果落盘） | 我们 64KiB 头尾截断，信息直接丢 |

## 3. 不必抄的部分

- **62 个事件**：那是 web/client 生态的代价，我们 27 + `plugin.<id>.<event>` 命名空间足够。
- **fiber 隐式生命周期**：56 处 `effect` 让「谁清理了什么」只能靠运行时追，显式 dispose 列表更可测。
- **Typert Remote + 投影推送 + SSE 三套协议**：我们 Tauri `Channel` 一条通道就够，别学。
- **DSH 的 `cordis.patch.yml` 整行覆盖**：容易误伤；我们 TOML 的 merge_patch 语义更细，保留。

## 4. 建议的下一步

**P0（这一轮就能做完，且互相咬合）**

1. **投影扩展 + 任务面板闭环**：`todo_write` 工具 → `todo.written` 事件 → DTO `todos` → 右侧可折叠面板。
   为什么排第一：这是唯一一条「日志里已有事实、UI 完全看不见」的链路，打通它等于把「事件→投影→UI」的模板立起来，
   后面的审批条、交付物、计划模式都照抄这套。约 1 天。
2. **抽 executor 模块**：把分批/并行/超时/截断从 `runner.rs` 搬走，`runner.rs` 只留状态机。
3. **审批 UI**：Ask 策略接桌面弹框，fail-closed，超时 `unavailable`。

**P1（下一轮）**

4. 压缩按 token 预算选段（对齐 deeppyro 的 85% / `keep_recent_tokens` / `tool_safe_cuts`）。
5. 幂等键 + step 级 checkpoint（让 resume 从「不崩」变成「可续」）。
6. 提示词装配（`AGENTS.md` + 时间上下文 + persona），这是编码 agent 的及格线。
7. offline replay/eval（fixtures + manifest 哈希），否则「AI 原生」没有验收手段。

**P2（先记着，不动手）**

8. Windows 沙箱（restricted token + ACL）——成本最高，等有真实用户再说。
9. team 升级到 `task.*` 事件 + 面板。
10. skills / memory / jobs / schedule 工具族。

## 5. 需要拍板的三件事

1. **投影**：先手写扩 DTO（快，但每加状态改一次），还是直接上注册表（慢，但一劳永逸）？建议前者 + 留雏形。
2. **执行器**：现在就抽 seam，还是等 PTC 有真实需求？建议现在抽——`runner.rs` 一个文件已经在承担 8 种职责。
3. **沙箱**：本轮是否要动 Windows 隔离？建议不动——先把「看得见、停得住、续得上」做扎实。
## 6. 本轮落地（按 m02200 的拍板：注册表 / 抽 executor / 动沙箱）

三条拍板都执行了，P0–P2 全部清零：

| 项 | 落地 |
|---|---|
| 投影 | `crates/drust-projection`：`Projection{key,version,project}` + `Registry`，内置 8 个投影；`SessionViewDto.projections` 直接给整值，桌面任务面板消费 `todos`/`deliverables` |
| 执行器 | `drust-agent::executor`：`ToolExecutor::execute(batch)`，`NativeExecutor` 负责分批/并行/超时/截断；`runner.rs` 只剩状态机 |
| 审批 | `Ask` 接桌面弹框（`TauriApprover` + `approval-requested` 事件 + `approval_decide` 命令），Esc/超时一律拒绝（fail-closed） |
| 生命周期 | `Ctx`/`Kernel` 的 `Scope::effect` 逆序清理 + `dispose`；`plugin_schemas()` 是 `schema()` 的第一个消费者 |
| 续跑 | 幂等键 `idem:sha256(session+call+args)` + 崩溃后按已落盘 `tool.result` 对账，不重复执行、不绕过审批 |
| 压缩 | `select_range_by_budget`（按预算选段、tool-safe 刀、512 token 预留） |
| 提示词 | `drust-prompt`：persona/环境/时间/AGENTS.md 分层装配，headless 默认启用 |
| 评测 | `drust-eval` + `drust eval` 子命令：recordings 回放、五条期望、manifest 哈希 |
| 沙箱 | `drust-sandbox` seam + `drust-sandbox-windows`（受限 token + 合成 workspace SID + Job Object）；`--sandbox workspace-write` 实测拒绝写用户目录 |
| 事件 | 补 `task.state/handoff/handoff.result`（共 30 个），子代理结束写终态 `task.state` effect |
| 工具 | 补 `todo_write`/`present`/`working_directory`/`skill`/`memory`/`jobs`（共 10 个）；`ToolEffect` 让工具产生状态事件而不自己写盘 |
| 多 agent | `drust-team` 子会话 + `task.*` 进度，桌面「任务」面板可见 |

仍未做、且有意不做的两项：**schedule 工具族**（需要常驻 ticker，见 TODOS N8）与 **PTC 执行器**
（没有真实需求，`NativeExecutor` 之外不写第二个实现）。

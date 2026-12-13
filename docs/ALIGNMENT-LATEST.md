# 与 DSH 最新版（2026-12-12 构建）的差距与取舍

> 前提：DeepRusting 是 **Rust 原生 + 一切皆插件** 的本地优先编码 agent（Tauri 桌面 + headless）。
> 不追求逐项对齐 DSH；判断标准只有四条：① 用户可见收益；② 是否与 Rust 原生冲突；
> ③ 是否在为「多前端 / 多租户 / 运行时热装插件」付账（我们暂时不需要）；④ 以后加会不会返工。

侦察材料：运行中的 `app.asar` 里解出的 72 个内核/平台包（DSH 0.3.0-rc.1，392 个包，事件 65 种）；
我们这边 19 个 crate、27.8k 行 Rust、30 种事件、8 个投影。

## 0. 一句话结论

1. **主干已经对齐**：日志即事实、fold 纯函数、投影注册表、执行器 seam、沙箱三档（Windows 受限 token）、
   审批 fail-closed、工具 `ToolEffect`、子代理继承沙箱/审批、jobs、skill/memory、usage/trace、离线评测。
   有四项**领先**：步数/token/时长/成本预算、幂等键 + 崩溃续跑、usage 账本与 `drust usage`、模型侧 `team` 工具。
2. **真正的架构欠账只有一个**：`一切皆插件` 只落了一半。`drust-kernel` 有插件契约、bundle 层叠、
   effect 倒序 dispose，但生产路径里**只有 presets 用它**；llm / session / tools / hooks / approval /
   sandbox / prompt / projections 全是 `drust-headless/src/run.rs` 里手写的 `build_agent()`。
   DSH 把这些都做成插件行，所以它的 profile、HMR、设置页、插件市场才能存在。这一条按我们的前提**必须还**。
3. **功能上真该补的只有五件**：`edit_file`（精确编辑）、`ask_user_question`（问人）、工具结果剪枝（pruner）、
   **稳定的 system prompt**（把时间/cwd 挪出系统提示，否则每轮 prefix cache 全失效）、持久 shell。
   其余建议按触发条件延后，并明确列出「不抄」清单。

## 1. 架构层对照

| 机制 | DSH 最新做法 | 我们现状 | 判断 |
|---|---|---|---|
| 插件契约 | 三形态（函数/类/对象）+ `inject` 服务名 + `Config`(StandardSchema) + `provide` | `Plugin{id, requires(), schema(), apply()}`（`drust-kernel/src/plugin.rs`） | **已对齐，补两点**：可选依赖（缺失则跳过 vs 硬失败）、`schema()` 用 schemars 出 JSON Schema 并真正校验 config |
| 运行时装配 | 全部是插件行：agent-loop、tool-registry、llm、session、projections、api 都在 bundle 里 | **手写装配**（`drust-headless/src/run.rs::build_agent`）；kernel 只有 presets 用 | **P0 必做**（这是「一切皆插件」的欠账） |
| 服务/DI | 按名字 `ctx.reflect.get/set`，动态 | 类型化 `Services::provide/get::<T>()` | **我们的更好**，保留；不要为了对齐改成字符串键 |
| 生命周期 | fiber 树 + `ctx.effect` 倒序清理，隐式依赖父子关系 | 显式 `Scope::effect` + `Drop`（`drust-kernel/src/ctx.rs`） | **已对齐且更适合 Rust**，不抄 fiber 树 |
| 事件总线 | emit/parallel/serial/bail/waterfall 五模式 | 无总线，只有 `RunHooks` 直调 | 可选。等插件要「能不能否决这次工具调用」时再加一条最小 waterfall |
| bundle/分层 | bundle → profile → home → CLI，**整行替换** | TOML bundle + RFC7386 merge_patch | **我们的更好**（整行覆盖是倒退），保留 |
| profile / .env 层 | 多 profile + 环境变量白名单 | 无 profile 概念 | 不抄：单用户桌面，收益低 |
| HMR | 监听 manifest/patch，热重载插件行 | 无 | 不抄：Tauri 一次 `cargo build` 5–7s，够用 |
| schema → 设置 UI | schemastery `meta` 驱动渲染设置页 | `Kernel::plugin_schemas()` **无消费者** | 可选（早晚要有「插件」页时接上，接缝已存在） |
| preset | 数据驱动插件行（`plugins:[子 entry]`） | 编译期 factory 表（`drust-presets/src/preset.rs`），只能配工具 | **P0 随装配一起改**：preset 要能配 llm/session/hooks，而不只是工具 |
| 投影注册 | `ProjectionDefinition{key,stateVersion,init,apply,wire}` 挂在插件 fiber 上 | 静态 8 个 builtin（`drust-projection/src/builtin.rs`） | 投影本身对齐；**把注册改成插件贡献**（P0 顺手做），`stateVersion` 可选 |
| 投影缓存 | 创建/turn end/销毁三点写 checkpoint + 节流 | 每次 `load_view` 全量 fold | 不抄：本地单会话毫秒级，先测再优化 |
| 会话事件 | 65 种 + `surfaceOp`（replace 区间）+ 版本迁移 v0→v3 | 30 种 + `message.replaced` + schema=1 无迁移框架 | 不为凑数扩事件；**新功能按需加事件**（问人要 `question.requested/answered`）；迁移框架在第一次改格式前补 |
| 存储 seam | `dsh-storage` + storage-domain + SQLite 持久化 | 只有 JSONL 文件 | 不抄：第二个后端出现前抽象是空转（云形态再谈，见 docs/CLOUD 讨论） |
| 会话查询 | 13 API + SQLite/FTS5 排名 | 子串扫描（`drust-headless/src/search.rs`） | 不抄：先量规模（1000 会话以内全扫可接受） |
| 宿主 API | Typert 双端 RPC + gateway + 窄 controller + remoteAccess | Tauri commands + `Channel` 流 | **不抄**：单进程桌面，`Channel` 够；将来做 Web 端再说 |
| 远程执行 | `dsh-exec-host`（local/ssh，远端装 daemon） | 无 | 不抄：实验特性，我们没有远程开发需求 |
| 工作目录上下文 | 每请求一条 runtime context 行，**不进 system prompt** | 拼进 system prompt（`drust-headless/src/run.rs::default_system`） | **P0 修正**：见下面「prefix cache」 |
| 工具注册表 | native/ptc 可组合（include/嵌套/屏障） | 扁平 `Registry` + `parallel_safe` 分批 | 可选：留接口位即可；ptc 另算（见 2. 不抄） |

### 1.1 P0：把运行时装配改成插件（具体做法）

新增 `crates/drust-runtime`（或把 `drust-headless` 拆成 `assembly` + `headless`）：

- 在 `drust-kernel` 里补三个服务契约（trait，放在各自 crate，runtime 负责 provide）：
  `LlmFactory`（按 config 造 `Arc<dyn LlmProvider>`）、`SessionStore`（open/create/list，JSONL 是唯一实现）、
  `ToolHost`（贡献工具 + 读取 `ToolContext` 能力）、`HookSink`、`Approver`、`SandboxFactory`、`PromptAssembler`。
- 每个能力一个 `Plugin` 行：`llm-openai`、`session-jsonl`、`tools-builtin`、`tools-mcp`、`tools-team`、
  `hooks-telemetry`、`approval-policy`、`sandbox-windows`、`prompt-default`、`projections-builtin`、`compaction`。
  `apply()` 只做「向 ctx 提供服务 / 注册工具 / 注册投影 / 注册 hook」，不自己跑 IO。
- `presets/standard.toml` 变成真正的产品定义：工具 + llm + session + hooks + sandbox 全在里面；
  `--preset minimal` 就是少几行。headless 与桌面共用同一个 `Runtime::build(config) -> AgentLoop`。
- 保留 `drust-agent` 不依赖 `drust-kernel`（loop 仍是纯状态机）；kernel 不依赖 agent。硬边界不变。

代价：约 3–5 天；收益：插件真正能换实现（换 LLM、换存储、加 hook、加工具都不用改 headless），
设置页/插件页有数据源，`--preset` 才有意义。**这是唯一值得现在做的架构返工。**

### 1.2 P0：稳定 system prompt（真实成本问题）

`default_system()` 现在把 `cwd` 和「现在是 2026-…」拼进系统提示，**每轮都变**，
OpenAI/DeepSeek 的 prefix cache 每轮都 miss（DSH 专门把 cwd 做成 per-request 的 runtime context 行就是为了这个）。
改法：system prompt 只保留 persona + 工具约定 + AGENTS.md；每轮的 `cwd`/时间/待办摘要作为
**当前 user 消息前的一条 `system` 或 `developer` 消息**（或 user 消息的固定前缀块）注入。
预期：多轮对话的 input token 成本明显下降，长会话首 token 更快。约半天。

## 2. 功能层对照

| 能力 | DSH 最新 | 我们 | 判断 | 工作量 |
|---|---|---|---|---|
| 精确编辑 | `str_replace_editor`（view/create/str_replace/insert，强制绝对路径，STALE_VERSION）+ `fs-patch`（Codex 补丁规范） | 只有 `read_file`/`write_file`（整文件覆盖） | **P0 必做**：编码 agent 没有它就等于每改一行重写整个文件，费 token 且易错。先做 `edit_file`（唯一匹配 + 0/1 次出现规则 + 失败回显上下文），够用后再考虑 patch | 1–2 天 |
| 问人 | `ask_user_question`（intent=plan-review/approval；子代理不能问人，必须父代问） | **没有**（只有审批弹框） | **P0 必做**：需求含糊时 agent 只能猜。要新增 `question.requested/answered` 事件 + 桌面弹框 + 超时 fail-closed | 1–2 天 |
| 工具结果剪枝 | `tool-result-pruner`：阈值 8192 字符、head 4096 / tail 1024，只在压缩触发后、选区间前跑，原文留日志 | 无（只有整体压缩） | **P0 值得**：纯本地字符串操作，省 token 且不丢事实，约 100 行 | 半天 |
| 持久 shell | 每 agent 一个持久 PTY，命令串行，超时/取消重开；默认超时 300s、输出 16k | 每次 `pwsh -Command` 新进程，cd/env/venv 不保留 | **P1 推荐**（Windows 编码场景刚需）：用 pwsh 长驻进程 + 哨兵行协议；失败回退现有 one-shot | 2–3 天 |
| 子代理异步 + 控制 | spawn 立即返回名字，父继续跑；`wait_agent`/`list_agents`/`send_message`/`interrupt_agent` | 同步 fork-join：`subagent`/`team` 调用要等子代理整轮跑完 | **P1 推荐**：长任务不阻塞父轮、能中途问进度。需要 loop 的「通知/收件箱」机制（也是 N10 进度流的前置） | 3–5 天 |
| team 任务板 | CAS + DAG 依赖 + writeScopes（仅告警）+ 交接 | 无（team = 并行 fork-join） | 不抄：单用户桌面，DAG 编排收益 < 复杂度 | — |
| 权限预设 | 预置 `只读/自动/自定义`（sandbox+approval 打包） | 只有 `allow/deny/ask` + `--sandbox` 两个独立旋钮 | **P1 便宜**：桌面设置里给「只读 / 可写 / 完全」三个预设，映射到已有的两旋钮 | 半天 |
| 沙箱默认值 | 默认 **read-only**（fail-safe） | 桌面与 CLI 默认 `danger-full-access` | **建议改**：桌面默认 `workspace-write`，危险模式要显式开；CLI 保持可配 | 半天 |
| goal 轮驱动 | idle+armed 时注入 goal prompt，配额按 user message 计 | 有 `goal.changed` 事件 + `goal` 投影，**无驱动** | 可选（P2）：无人值守长任务才需要；先确认产品要不要「自动续跑」 | 2 天 |
| plan mode | `/plan` + `exit_plan_mode(plan)` + 人工 Approve/Keep planning | 有事件 + 投影，无工具/驱动 | 可选（P2）：体验好但可后加；先有 ask_user 再谈 | 2 天 |
| web | `web_search`/`web_fetch` seam + deepseek provider | **0** | 可选（P2）：先加 `web_fetch`（HTTP→markdown），搜索等有 provider 再说；本地模型场景优先级低 | 1–2 天 |
| PTC `run_code` | 只暴露 `run_code`，内嵌 JS SDK 声明，超时/预算/副作用语义完整 | 无 | **不抄（暂）**：需要嵌 JS 运行时，收益是 token 效率；我们的 PTC 等价物是「工具 + 结构化输出」，等 token 成本真成问题时再做 | 1–2 周 |
| workflow（JS 编排） | `meta/script/args`，后台跑 | 无 | 不抄：与 PTC 重复，模型直接用 `team` 更简单 | — |
| Office/document | 三工具 + skill 门控 | 无 | 不抄：不是本产品形态 | — |
| upstream skills 下载 | 按 commit+digest 从 GitHub 拉目录 | 只读本地 `.drust/skills` | 不抄：本地技能够用；要装就手动放 | — |
| 会话查询/控制工具 | 5 个 query + 2 个 control（模型可读别的会话） | 无 | 不抄：人用 CLI `drust search` 即可；给模型开跨会话读是隐私面 | — |
| workspace 变更卡 | turn 前后 git 快照 + 文件捕获，事件推 UI | 无 | 可选（P2）：diff 视图很香，但要先有 git 快照策略 | 2 天 |
| MCP 管理 | manager + resources + 账户级配置 | `mcp.toml` 静态连接 | 可选：够用；等要动态增删再补 | — |
| 事件数量 | 65 | 30 | 不为对齐而加；新功能自带事件即可 | — |

## 3. 我们不抄、也不该抄的（写清楚原因，免得下次再讨论）

- **cordis 的隐式 fiber 树**：Rust 里显式 `Scope` + `Drop` 更可控，也更容易测。
- **整行覆盖的 patch 语义**：我们已有 merge_patch，能局部改配置是优势。
- **65 种事件 + surfaceOp**：事件是事实层，够用就好；我们的 30 种覆盖了所有现值投影。
- **Typert / API gateway / remoteAccess**：单进程桌面用 Tauri `Channel` 已经是最短路径；做 Web 端时另立 HTTP 层，不要现在背双端 RPC。
- **profile / .env 分层 / HMR**：都是为「一个安装跑很多配置」付的账，我们一个用户一个桌面。
- **SQLite 持久化 / 投影缓存 / FTS**：先测量再优化；加入第二后端前不抽象。
- **workflow / PTC / Office / exec-host**：要么重复，要么形态不符。
- **客户端插件 slot 市场 / 多前端（SDK/TUI/Web）**：单桌面形态不需要；预留 slot 注册即可，做 Web 端时另立入口。

## 4. 建议的下一步（按收益/成本排序）

| 顺序 | 事项 | 类型 | 预计 |
|---|---|---|---|
| 1 | `edit_file` 工具（唯一匹配 + 失败回显） | 功能 P0 | 1–2 天 |
| 2 | `ask_user_question`（事件 + 桌面弹框 + 超时） | 功能 P0 | 1–2 天 |
| 3 | system prompt 去易变内容（cwd/时间挪到 runtime context） | 性能 P0 | 半天 |
| 4 | 工具结果剪枝（8192/4096/1024） | 性能 P0 | 半天 |
| 5 | 运行时插件化（`drust-runtime` + 能力插件 + 数据驱动 preset） | 架构 P0 | 3–5 天 |
| 6 | 持久 shell（pwsh 长驻 + 哨兵） | 功能 P1 | 2–3 天 |
| 7 | 子代理异步 + `wait/list/send/interrupt` | 功能 P1 | 3–5 天 |
| 8 | 权限预设 + 桌面默认 `workspace-write` | 安全 P1 | 1 天 |

1–4 可以并行派工；5 只由一个人做（会碰 headless/desktop/CLI 三条装配线）；
6–8 等 5 落地后再做，否则装配线要改两次。

## 4.1 本轮落地（A1–A8 全部完成）

| 事项 | 落点 | 验证 |
|---|---|---|
| A1 `edit_file` | `crates/drust-tools-builtin/src/fs.rs`（唯一匹配，0/多次报错并回显行号，保留 CRLF） | tools-builtin 套件 |
| A2 `ask_user_question` | 事件 `question.requested/answered` + `SessionState.pending_questions` + `questions` 投影（第 9 个）+ 工具 + `QuestionAsker` seam + 桌面弹框 | `crates/drust-agent/tests/question.rs`、e2e `question` 场景 |
| A3 稳定系统提示 | `drust_prompt::render_runtime_context` → 每轮注入最新 user 消息（`context.rs::attach_runtime_context`），系统提示逐字节稳定 | `drust-prompt` 24 tests、`crates/drust-agent` 套装 |
| A4 工具结果剪枝 | `drust_agent::prune_tool_results`（8192/4096/1024），压缩触发后、选区间前运行 | `crates/drust-agent` 套装 |
| A5 运行时插件化 | `crates/drust-runtime`：`runtime-provider` → `runtime-tools` → `runtime-policy`，`runtime-prompt`；`assemble()` 用 kernel 拓扑装配 | `crates/drust-runtime/tests/assemble.rs`（14 tests） |
| A6 持久 shell | `crates/drust-tools-builtin/src/persistent_shell.rs`（哨兵行、超时重置、沙箱下拒绝） | tools-builtin 74 tests |
| A7 异步委派 | `crates/drust-team/src/runtime.rs`（spawn/wait/list/send/interrupt，按父会话缓存）；`--async-agents`；桌面默认开 | `crates/drust-team/tests/async_team.rs`（11 tests）、e2e `tools=19` |
| A8 权限默认 | 桌面默认 `workspace-write{cwd}`；CLI 仍显式 `--sandbox` | 桌面 e2e 全场景 |

额外修掉的两个缝：异步子代理的终态在 `wait_agent`/`list_agents` **观测时**补写 `task.state`（不再永远 running）；
`drust-headless` 删掉了 tools-builtin/team/mcp/presets/prompt/sandbox-windows 的直接依赖（只剩 `drust-runtime` 一条装配路）。

## 5. 附：证据位置

- 我们的装配入口：`crates/drust-runtime/src/plugin.rs`（四个插件）+ `crates/drust-headless/src/run.rs`（只剩入口职责）
- 插件契约：`crates/drust-kernel/src/plugin.rs`；生命周期：`crates/drust-kernel/src/ctx.rs`；bundle：`crates/drust-kernel/src/bundle.rs`
- 工具：`crates/drust-tools-builtin/src/lib.rs`（14 个）；执行器：`crates/drust-agent/src/executor.rs`
- 事件：`crates/drust-session/src/event.rs`（32 种，含 question.*）；投影：`crates/drust-projection/src/builtin.rs`（9 个）
- 提示词：`crates/drust-prompt/src/lib.rs`（稳定段 + `render_runtime_context`）+ `crates/drust-runtime/src/prompt.rs`
- DSH 侧证据（本次侦察）：`dsh-agent-loop/lib/index.js`、`dsh-tool-registry-ptc`、`dsh-compaction-tool-result-pruner`、
  `dsh-session-projection/README.md`、`cordis/src/fiber.ts`、`dsh-app-boot/README.md`（构建时已从 `app.asar` 解出，未入库）

## 6. 对齐验收标准（2026-12-13 新增）

清单会过时，口径不会。任何「对齐 DSH」的改动按下面四条验收；对应待办见
[`TODOS.md`](../TODOS.md) 的 B1–B10。

> 可直接交给执行 agent 的详细工作单：[`docs/ALIGNMENT-WORKORDER.md`](ALIGNMENT-WORKORDER.md)
> （含每个任务的现状证据、设计、验收标准、测试清单、风险与提交拆分）。

1. **插件化**：`build_config` 只读 TOML，`Runtime::build(config)` 是唯一装配入口；
   删掉任意一个插件行不改代码，程序仍能降级运行（session 消失 → 只读；sandbox 消失 → fail-closed）。
2. **契约**：第三方注册一个 hook，能 **veto 一次工具调用**，日志出现 `hook.denied` 事件。
3. **能力**：换模型只改 `presets/standard.toml`；新增 MCP server 不重启进程。
4. **观测**：桌面「插件」页能看到每个插件行的状态（active/failed/停用）；
   `Kernel::plugin_schemas()` 有消费者。

完成顺序建议：B1（多 provider）→ B2（插件化收尾）→ B3（契约）→ B4（事件总线）→
B5（MCP 管理）→ B6（子代理进度）→ B7（fork/revert）。

# REVIEW-B1–B10：实现质量审查

> 审查对象：`87a52f3`（worktree `D:\Code\dpro-review`，干净检出）
> 审查日期：2026-12-13
> 审查方式：五路只读代码审查（B1/B2、B3/B4、B5/B6、B7/B8、B9/B10 各一名审查者）+ 主审对关键 P0/P1 断言的独立复核（grep/读码）
> 审查口径：`workorder.md`（`git show 4cc5f76:docs/ALIGNMENT-WORKORDER.md`）§2 总体验收、§3 任务验收、§6 默认决策

## 一、门禁结果

| 检查 | 结果 |
|---|---|
| `cargo fmt --check` | ✅ 通过 |
| `cargo clippy --workspace --all-targets --exclude drust-desktop` | ✅ 通过 |
| `cargo test --workspace --exclude drust-desktop` | ✅ 73 套件 / 664 测试 / 0 失败 |
| 桌面（独立 workspace） | ⚠️ 未在根 workspace 内；本轮未跑 `--manifest-path apps/desktop/Cargo.toml` |

门禁全绿只说明"已写的测试不红"，**不说明验收满足**——多个验收点没有对应测试，或测试名为验收实则不覆盖（见 B10）。

## 二、总体结论

按工单验收严格执行：**B1–B10 不能算"完成"**。

- 真通过：**1** 个（B8）
- 有条件通过：**6** 个（B1、B2、B5、B6、B7、B10）
- 不通过：**3** 个（B3、B4、B9）
- §2 四条全局验收：只有"唯一装配入口 + 删行降级"基本成立（1.5/4），其余三条（veto+坏配置行号、换模型只改预设、桌面插件页）均未落地。

代码本身质量高于仓库此前水平（分层、错误建模、测试针对性都有明显进步），主要问题是**验收合同被静默降级**：验收项没做，文档却改写口径或直接标"已完成"。

## 三、判定总表

| 任务 | 判定 | 核心缺口（详见各节） |
|---|---|---|
| B1 多 provider 注册表 | ⚠️ 有条件通过 | `openai` 未注册但文档宣称三家；凭据 env 回退在 headless 边界不一致；`model.selected` 缺 `base_url`（未声明） |
| B2 唯一装配入口 | ⚠️ 有条件通过 | §2.1#3"换模型只改 `presets/standard.toml`"不成立（provider 行 config 被忽略）；缺真实 `plugins.toml` → `Runtime::build` 端到端测试 |
| B3 插件契约 | ❌ 不通过 | schema 校验默认关闭且真实宿主从不开启；无 TOML 行号；`optional_requires` 语义反转；桌面无插件页；`Runtime` 丢弃 `BuildReport` |
| B4 hook veto | ❌ 不通过 | `EventBus` 零接线（仅 agent 内部）；无 `PolicyHook` 示例/e2e；旧 reader 遇新事件整份读取失败，兼容验收缺失；handler panic 无兜底 |
| B5 MCP 管理面 | ⚠️ 有条件通过 | `mcp.server` 事件无生产者（验收④不成立）；进程死亡不检测；"下一轮生效"零测试；无进程组清理 |
| B6 子代理进度 | ⚠️ 有条件通过 | CLI 非流式，`subagent_progress` 永远出不来；`TeamRuntime` 会话级缓存命中时忽略新 bus（第 2 轮起桌面静默丢进度）；每 spawn 泄漏一个 tokio 任务 |
| B7 fork | ⚠️ 有条件通过 | 核心语义扎实；缺 fork→续跑集成测试；`drust sessions` 不显示 parent；stderr 打印 `at None` |
| B8 web_fetch | ✅ 通过 | 仅 P2/P3（无 SSRF、忽略 charset、裸 `<`、缺 timeout/redirect 回归测试） |
| B9 workspace diff 卡 | ❌ 不通过 | 消息流 diff 卡片与"点开看 git diff"整体不存在；tracker 读 stdout 顺序错误（脏文件多即超时→整条 None）；打包版 workspace 根=cwd 永不触发；无 e2e/截图 |
| B10 定时任务 | ⚠️ 有条件通过 | 验收指定的 ticker 注入测试不存在（名为 2s 实为手动 tick）；无 `update`/编辑；ARCHITECTURE 两处事实写反；UI 不同步、后台任务可能弹审批、无法取消 |

## 四、逐任务摘要

### B1 多 provider 注册表（⚠️）

**达标**：`ProviderSpec/ProviderFactory/ProviderRegistry` 三层干净；Anthropic 原生 Messages+SSE（text/tool/usage/错误码）有报文级测试；未知 kind 报错含 known kinds 且在会话创建前校验；`--provider` 默认 `$DRUST_PROVIDER`；`ProviderSpec` 手写 Debug 脱敏、`deny_unknown_fields`。

**缺口**：
- **[P1] 宣称三家实为两家**：`crates/drust-runtime/src/plugin.rs:111-115` 只注册 Anthropic+DeepSeek，全仓无 `OpenAiFactory`/`with_defaults`；但 `README.md:47` 写 `--provider deepseek|anthropic|openai`，ARCHITECTURE 同宣称。用户按文档执行必失败。→ 补 `OpenAiFactory`（`drust-llm-openai` 已有实现，只是接线）或删三处文档承诺。
- **[P1] 凭据回退不一致**：`crates/drust-headless/src/config.rs:292-299` 只认 `DRUST_API_KEY`/`DRUST_BASE_URL`，而 `drust-llm-anthropic`/`drust-llm-deepseek` 工厂支持 `<VENDOR>_API_KEY` 回退。按 ARCHITECTURE 用 `ANTHROPIC_API_KEY` 会被提前拒绝。→ `check()` 复用工厂凭据解析。
- **[P2] `model.selected` 缺 `base_url`**（`crates/drust-session/src/event.rs:284-289`），偏差合理但需在事件注释声明。
- **[P2]** CLI help 文案无快照测试；deepseek 适配器无 tool/错误码测试；桌面注入回归无证据（`apps/desktop` 是独立 workspace，根目录 `cargo test -p drust-desktop` 无效）。

### B2 唯一装配入口（⚠️）

**达标**：`Runtime::build` 是唯一装配入口；8 个运行时工厂；`BundleEntry.kind` 默认 `tool` 保证旧 `plugins.toml` 兼容；headless 直接依赖真实瘦身（只剩 core/agent/runtime）；降级矩阵测试覆盖删关键行/非关键行/未知行/顺序 hint。

**缺口**：
- **[P1] §2.1#3 不成立**：`crates/drust-runtime/src/factory.rs:186-192` 的 `ProviderFactory::build` 签名即 `_config: &Value`——行配置被忽略，`presets/standard.toml` 的 `runtime-provider` 行无 config，模型仍来自 `RuntimeConfig`。改标准预设无法换模型。→ provider 行解析 `ProviderSpec` 并定义与 `RuntimeConfig.provider_spec` 的优先级；或记录该验收降级。
- **[P2]** 坏行配置报错只有工厂 id、无行号（注释与实现不符，`factory.rs:146`）；`MissingService` 只说服务类型不说缺哪行（`config.rs:298`）；`session.started` 事件不存在，preset 值无断言；`cargo tree` 硬指标口径未统一（workorder 与 `ARCHITECTURE.md:437/:664` 三种写法）；无真实 `<data>/plugins.toml` → build 的 e2e。

### B3 插件契约（❌）

**达标**：`KernelError::Config{plugin,pointer,message}` 结构好；失败时也保留 `BuildReport`；pointer 转义、mount 序号、schema 类型/枚举/范围、`fail_fast` 三态、raw 与 typed 共存等 56 个合成测试扎实；自研 schema 校验零依赖。

**缺口**：
- **[P0] 校验默认关、真实路径从不开启**：`crates/drust-kernel/src/kernel.rs:149` 默认 `validate_config: false`，presets/runtime 都未开；`plugins.toml` 配置错仍走工厂文本错误，无 pointer、无 TOML 行号——§2.1#2 在真实装配路径不成立。
- **[P1] `optional_requires` 语义反转**：`kernel.rs:268-309` 缺依赖即整体跳过并级联收缩，与设计"插件照常 apply、自行 `ctx.get` 判断"相反，`Applied.missing_optional` 不存在。
- **[P1] 失败隔离未按行 critical 接线**：kernel 只有全局 `fail_fast`，真实装配用默认 `true`，`critical=false` 的行（telemetry/mcp）apply 失败同样中止。
- **[P1] 桌面装载状态消费者缺失**：`Runtime::build` 不保存 kernel/报告（`runtime.rs:31-62`），桌面无插件页，`plugin_schemas()` 无消费者。
- **[P2]** raw 通道只支持 `serde_json::Value` 字符串键，不能共享 `Arc<dyn Any>`；错误定位粒度低于验收。

### B4 事件总线与 hook veto（❌）

**达标**：库内语义优秀——veto 在审批/plan 之后、执行之前；否决 → 一条 `tool.result`（`error_code=hook_denied`）+ 紧邻一条 `hook.denied`（同 step_ids）；fold 不参与渲染；默认空总线零行为变化；6 个行为测试（放行等价、不执行、空 reason、顺序、选择性否决、配对）质量高。

**缺口**：
- **[P0] 总线未接任何宿主**：`EventBus` 仅 `drust-agent` 内部引用（git grep runtime/headless/team/apps 全空）；`RuntimeConfig` 无 `event_bus` 字段，`build_agent`/子代理构造都不传总线。验收① e2e 无从谈起。
- **[P0] 旧日志兼容未兑现**：`crates/drust-session/src/reader.rs:64-66` 对未知事件闭集拒绝（"不跳行、不截断"），`event.rs:1019` 反向断言"未知 type 必须解析失败"——回滚版本后含 `hook.denied` 的会话直接打不开（不 panic，但不可读）。
- **[P1]** 恢复/续跑路径的 veto（`runner.rs:459-504`）零测试；第三方 handler panic 无 `catch_unwind`，`ToolCallEvent` 缺 `session`。

### B5 MCP 管理面（⚠️）

**达标**：host 层握手失败/超时/stderr 尾/restart/排序有真实子进程测试；`drust mcp status` 文本+JSON 有 CLI 测试；`tools/list_changed` 翻转缓存重构工具有测试。

**缺口**：
- **[P1] `mcp.server` 事件无生产者**：事件定义、name/correlation、fold 忽略都齐，但全仓零构造点；`ARCHITECTURE.md:547` 还宣称"四件套缺一个会被往返测试抓住"——该测试不存在。验收④不成立。
- **[P1] 死亡不检测**：`host.rs:300-302` `status()` 只 clone 存量状态，无健康检查；`ServerState::Starting` 是死状态（从未构造）。
- **[P1/P2]** "下一轮生效"靠每轮整表重建成立但零集成测试，代价是每轮重付 N×最多 10s 握手；`startup=fail` 首败即 return，后续 server 不进表；只杀直接子进程，无 Job Object/进程组；桌面无 mcp 页（`McpRuntime::restart` 零消费者）。

### B6 子代理进度（⚠️）

**达标**：`ProgressBus` 广播+每 agent 状态对象设计干净；订阅先于 spawn 无丢首事件竞态；`task.state` 数量与 `wait_agent` 语义有回归测试。

**缺口**：
- **[P1] CLI 无出口**：`crates/drust-cli/src/main.rs:358` 走非流式 `run_turn`，JSON 只打印 `TurnOutcome`；`run_turn_streaming` 仅桌面在用。验收②"`drust run --json | grep subagent_progress`"不可能出现。
- **[P1] 桌面第 2 轮起丢进度**：`crates/drust-runtime/src/plugin.rs:405-429` 会话级进程缓存，命中时忽略新 `ProgressTx`；桌面每 prompt 新建总线且旧 pump 已 abort → 异步子代理进度发往死总线。
- **[P2]** 每 spawn 泄漏转发任务（`team/runtime.rs:226-235`，slots 永不清理）；非流式宿主 `progress=` 恒 0（`progress.rs:142-146` 只在有接收者时计数）；`Lagged` 被伪装成 `TurnEvent::Error`。

### B7 fork（⚠️）

**达标**：fork 点必须在 turn 边界（`fork.rs:97-177`）；header 写 parent/fork_at/origin=fork；子日志只读父前缀；并发写父日志返回 `Locked`；链式 fork、分叉互不影响、旧 header（无 fork 字段）加载兼容、父日志不被改动，均有行为测试。

**缺口**：[P2] 无 fork→续跑→对子会话 `resume` 的集成测试；`drust sessions` 不显示 parent（`session_store.rs:18-37`）；stderr 打印 `at None`；二次 fork 会复制旧 `session.forked` 标记；回滚删文件失败被吞（`fork.rs:136`）。注：workorder"源哈希不变"与设计"追加标记"矛盾，实现按设计。

### B8 web_fetch（✅）

截断（`MAX_BODY_BYTES=512KiB`）、声明长度 16MiB 预拒绝、重定向上限 5、30s 超时、离线回环测试、schema 校验、`critical=false` 预设行，均落实。剩余 P2/P3：无 SSRF 过滤（workorder 明确不做）、忽略 charset、裸 `<` 吞文本、缺 timeout/redirect/charset 回归测试、xhtml 类型。

### B9 workspace diff 卡（❌）

**达标**：事件管线正确——`drust-workspace` 零依赖 git CLI 快照、runtime 前后差分、空改动不 append、敏感信息不泄漏、二进制/非 git/根不存在降级、rename 双帧解析、30 个事件/8 投影契约齐全；`Inspector.tsx:332-354` 有静态小节。

**缺口**：
- **[P1] 交付物不存在**：消息流 diff 卡片、点开看 `git diff` 均无实现（`apps/desktop/src/commands.rs` 无 git 命令，全仓 `git diff` 只命中 Hero 示例 prompt）。
- **[P1] tracker 读 stdout 顺序错误**：`tracker.rs:146-174` 先 `wait_with_limit` 再 `read_to_end(stdout)`，子进程写满管道缓冲即阻塞 → 1s 超时 → 整条 `snapshot()` 返回 None；脏文件一多就永久无 diff，且无日志。
- **[P1] 打包版永不触发**：workspace 根取进程 cwd（`headless/run.rs:269`），启动器先 `cd` 到安装目录（非 git 仓库）；仅 `tauri dev`（cwd 在仓库）可见。
- **[P2]** 事件无文件数/体积上限；untracked 行数恒 0；失败 turn 不 record；无日志；无 headless e2e（`tests/run.rs:135` 主动关掉 `workspace_diff`）；无截图。

### B10 定时任务（⚠️）

**达标**：`Schedule` 纯函数 + `ScheduleHost` 分离；tmp+rename 原子持久化；`MissedTickBehavior::Delay`；错过多只补一次并计 missed；`origin=schedule` 新会话；`schedule.fired` 先 append 再跑；暂停/删除/重启恢复；关窗停止调度；9 个单测覆盖计算与持久化。

**缺口**：
- **[P1] 验收指定的测试不存在**：`apps/desktop/src/schedule.rs:652-665` 名为"2s 任务 100ms tick 5 秒恰好两次"，实为手动喂 5 次 `tick()`；`TICK:30s`/`now_secs` 硬编码不可注入；无 `run_scheduled_turn`/新会话测试。
- **[P1] 无 `update`/编辑**：`commands.rs:249-279` 只有 list/create/toggle/delete，UI 无编辑入口；`ARCHITECTURE.md:700` 命令表同样缺。
- **[P2] 文档两处事实错**：`ARCHITECTURE.md:510-511`"先落盘再跑→最多重复一次"写反（正确语义：可能丢一次、不重复）；`:513-516`"首事件是 `schedule.fired`"错——`FsSessionStore::open` 先写 `model.selected`（`runtime/session.rs:129-135`），`schedule.fired` 是第二条。
- **[P2]** 无重叠防护（长任务 + 短周期会并行开会话）；fire 后无 emit，UI 数据陈旧、新会话不出现在侧栏；后台任务复用交互 config，Ask 模式下可能弹审批且 payload 无来源；无法取消在跑的定时 turn；`schedule-fires.jsonl` 无轮转；`at` 只能填 UTC。

## 五、§2 全局验收核对

| # | 验收 | 结论 | 依据 |
|---|---|---|---|
| 1 | 唯一装配入口；删非 key 行仍可降级运行 | ⚠️ 基本成立 | B2 降级矩阵有测试；但 `MissingService` 不指出缺哪一行 |
| 2 | 插件可 veto 工具调用；坏配置装配期报错带行号与插件 id | ❌ | B4 总线未接线；B3 校验默认关、无行号 |
| 3 | 换模型只改 `presets/standard.toml` | ❌ | provider 行 config 被忽略（B2） |
| 4 | 桌面插件页 + `plugin_schemas` 消费者 | ❌ | 无页面、无消费者（B3） |

## 六、修复清单（P0/P1，按优先级）

1. **B4**：`RuntimeConfig.event_bus` + `EventBusService` 插件接线（含子代理总线策略）；`PolicyHook` 示例 + headless e2e（wiremock 模型 + 真实工具被拒）；reader 未知事件跳过并告警 + "旧 reader 读新日志"测试；handler `catch_unwind`。
2. **B3**：presets/runtime 开 `validate_config(true)`，pointer→TOML 行号；按行 `critical` 决定 fail-fast/skip；`Runtime` 保留 `BuildReport` + 桌面只读插件页；`optional_requires` 改为"不跳过、`ctx.get` 返回 None 并记 missing_optional"；`ToolCallEvent` 补 `session`。
3. **B9**：实现 `WorkspaceDiffCard`（消费 `workspace` 投影，显示文件数/状态/±）+ `workspace_diff(path)` 命令（`git diff -- <path>` 截断 N KB）并接入 UI；修 tracker 读序（并发读 stdout 或 `Command::output()` + 外层超时），加日志与文件数上限；Settings 增加工作区根/按会话 cwd 定位 git 根；补 headless e2e（mock + edit_file）与截图。
4. **B1/B2**：补 `OpenAiFactory` 注册或删 README/ARCHITECTURE/help 三处 openai 承诺；`check()` 复用工厂凭据回退；provider 行 config 解析 `ProviderSpec`（否则把 §2.1#3 降级写进 workorder）；CLI help 快照；deepseek tool/错误码测试。
5. **B5/B6**：`McpHost` 状态转换处发 `mcp.server` 事件 + 黄金样本 + all-kinds 往返测试；子进程 `is_closed` 探测（status 与 register_tools 前刷新）；`startup=fail` 继续记录后续行；Job Object/进程组清理；CLI 加 `--stream`（JSONL 事件到 stdout）+ e2e；`TeamRuntime` 缓存持可替换 bus 或 bus 进缓存键；回收转发任务（保留 JoinHandle、终态 abort）；`Lagged` 不再伪装成 `Error`。
6. **B10**：可注入 tick/Clock 的桌面集成测试（fires JSONL 两行、两个新会话 id）+ `run_scheduled_turn` headless 测试；`schedule_update` + UI 行内编辑；修正 `ARCHITECTURE.md:510-516`；fire 后 `emit("schedules-changed")`；每任务在跑标记；后台任务强制 `ApprovalMode::Allow` 或 payload 带来源。

## 七、过程问题

- **文档口径失实**：`docs/DSH-ALIGNMENT.md` 将 B1–B10 标"已完成"，与上述验收事实冲突；README 宣称三家 provider 实际两家。文档应先于或同步于验收修正。
- **桌面不在测试闭环**：`apps/desktop` 是独立 workspace（`apps/desktop/Cargo.toml:1`），根目录 `cargo test -p drust-desktop` 直接失败；B1/B2/B3 的"桌面回归"验收均无证据。建议至少 `cargo test --manifest-path apps/desktop/Cargo.toml` + 启动冒烟入 CI。
- **提交卫生**：B5/B6/B9/B10 主体挤在 `cb4f68e`（70 文件 +5077/−169），审查与回滚边界差；建议后续按任务提交。

## 附录：审查与验证方法

- 五路只读审查在 `87a52f3` 的独立 worktree 进行，未运行 cargo/npm、未改文件；验收口径逐条对照 `workorder.md`。
- 主审对关键断言做了独立复核（grep/读码确认）：`EventBus` 零接线、`validate_config` 默认 false、`mcp.server` 零构造、`session.started` 不存在、`OpenAiFactory` 不存在、`ProviderFactory` 忽略 `_config`、`schedule_update` 不存在、`apps/desktop` 独立 workspace、workspace 根=cwd、桌面无插件页/无 diff 命令。
- 门禁命令与结果见 §一（`87a52f3` worktree）。

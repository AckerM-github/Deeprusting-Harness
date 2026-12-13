# 会话级预设（minimal / standard）：设计与实现计划

> 结论先行：这套能力的零件其实已经齐了——内置 `presets/minimal.toml` 与
> `presets/standard.toml`、CLI 的 `--preset`、写定不可变的 `session.header.preset`——缺的只是
> 桌面端「创建时选择 + 按会话装配 + 插件页按会话展示」，外加一个现存的接线 bug：桌面
> `build_config` 把 `preset` 传成 `None`，工具集直接走内置注册表，绕过预设和用户补丁。
> 本文把改动拆成可执行任务并给出验收标准。

## 1. 现状（证据）

| 位置 | 现状 | 后果 |
|---|---|---|
| `presets/minimal.toml` | 只有一行 `tool-fs`（文件工具，无 shell） | minimal 语义已存在，只是没人选 |
| `presets/standard.toml` | 全套工具行 + runtime 能力行 | 能力层事实上的默认档 |
| `crates/drust-cli/src/main.rs:85` | `--preset` 全局参数；另有 `presets` 子命令列出内置预设 | CLI 侧已可选中，行为正确 |
| `crates/drust-runtime/src/session.rs:99-102`、`:198-201` | 新建会话时 `header.preset = config.preset.unwrap_or("standard")` | 会话落盘时就记录了预设 |
| `crates/drust-session/src/header.rs:47-48`、`:74-76` | `preset` 写定不可变；`valid_preset` 做小写短横形状校验 | 会话内没有“切预设”语义，只能新建/fork |
| `apps/desktop/src/state.rs:213` | `build_config` 里 `preset: None` | **bug**：工具集走 `builtin_registry()`，绕过 preset 与 `plugins.toml` 用户补丁 |
| `crates/drust-runtime/src/plugin.rs:438-446` | `base_tools`：`None` → `drust_tools_builtin::builtin_registry()` | 同上；`Some(name)` 才走 `preset::load` |
| `crates/drust-runtime/src/runtime.rs:218-226` | 能力层固定走 `standard`，`preset` 只决定工具集 | minimal 只减工具，不减服务/模型 |
| `apps/desktop/src/commands.rs`（`plugins_get`/`plugins_set`，约 `:321-343`） | 预设名硬编码 `"standard"` | 插件页永远展示 standard |
| `apps/desktop/ui/src/bridge/tauri.ts:160-163` | `newSession()` 只生成本地 `draft-<ms>`，无参数 | UI 没有选择入口；真实会话在首次 `turn_submit` 才落盘 |
| `apps/desktop/src/settings.rs` | `Settings` 无 preset 字段 | 没有“新会话默认预设” |

## 2. 目标与非目标

**目标**

- 新建会话时可选 `standard`（默认）或 `minimal`，选择随会话持久化（`header.preset`）。
- 每轮装配按会话的 preset 决定工具集；切会话、resume 不丢。
- 设置里可配“新会话默认 preset”。
- 插件页按当前会话 preset 展示与编辑，不再硬编码 `standard`。
- 修掉 `preset: None` 绕过预设/用户补丁的 bug（本改动的前置项，独立可落）。

**非目标**

- 不做运行中切 preset：header 写定，换档只能新建会话或 fork。
- 不改能力层：能力插件（provider/tools/policy/prompt/session/telemetry/mcp）仍固定 `standard`；
  minimal 只影响工具集。这是本方案的明确取舍（见 §10 风险）。
- 不做 preset 编辑器/安装器；`minimal`/`standard` 仍是编译进二进制的内置预设。
- 不做 DSH 式完整 agent preset（模型/system/沙箱的档位组合）——那是更大的概念，
  本改动只到“工具集档位”。

## 3. 语义

- **preset = 工具集档位**。`standard` = 全套（fs/agent/shell/web）；`minimal` = 仅文件工具。
- **影响矩阵**：工具集 ✓；能力层 ✗；模型/provider/沙箱/审批/压缩/子代理开关 ✗；会话头 ✓。
- **会话头写定**：创建时确定，之后只读。fork 继承父会话 preset；subagent 继承父会话；
  计划任务会话用创建时的默认 preset。
- **未知 preset**：创建时即失败（`turn_submit` 返回错误，信息带 preset 名），而不是运行到一半才炸。
- 用户补丁（`plugins.toml`）是**全局按 id** 的：它同时作用于 standard 与 minimal 中同 id 的行。
  插件页需要把这一点写清楚，避免用户误以为补丁只对当前会话生效。

## 4. 设计

### 4.1 配置模型

- `Settings` 新增 `default_preset: String`，默认 `"standard"`；反序列化缺省时回退 `"standard"`，
  不做迁移（老 `settings.json` 加载后惰性补齐即可）。
- `SettingsView` 新增 `default_preset`；设置页加选择器（standard / minimal，带一行说明）。
- `HeadlessConfig.preset` 语义不变（`None` 在装配层回落到 `standard`），但桌面不再传 `None`。

### 4.2 创建流程

- UI：新建会话时选择 preset（默认 `settings.default_preset`）；来源可以是侧边栏“新建会话”
  旁的下拉，或首条消息发送前的内联选择。
- `bridge.newSession(preset?)` → `DraftSession` 增加 `preset` 字段；`store` 的 `session/draft`
  携带它；`SessionRef` 展示用。
- `turn_submit` 新增参数 `preset: Option<String>`：
  - `session_id` 为 `None`（draft）：用 `preset.unwrap_or(settings.default_preset)` 创建真实会话，
    `header.preset` 写定；
  - `session_id` 为 `Some`：忽略传入值，**以磁盘 header 为准**（header 是唯一事实），
    读到之后传给装配；传入值与 header 不一致时记一条 warn 日志即可。
- Rust：`commands::turn_submit` 增参；`AppState::build_config` 增加 preset 覆盖参数，
  或按“当前会话预设”构造；`run_turn_streaming` 的 `config.preset = Some(preset)`。

### 4.3 装配（关键小重构）

现状把「能力层预设名」和「工具集预设名」混成了一个字段。建议拆开：

```rust
pub struct RuntimeConfig {
    /// 能力层预设（固定 standard，见 runtime.rs:218-226）
    pub preset: Option<String>,
    /// 工具集预设；None 时回落到 preset（再回落到 standard）
    pub tool_preset: Option<String>,
    ...
}
```

- `runtime.rs`：能力层继续 `layers(Some(data_dir), "standard")`；
- `plugin.rs::base_tools`：改为 `config.tool_preset.or(config.preset)` → `preset::load(data_dir, name)`，
  替换 `None => builtin_registry()` 的分支（或保留 None 兼容 headless 旧行为，但要在文档与测试里写明）；
- 桌面：`tool_preset = Some(session_preset)`，`preset = Some("standard")`。

### 4.4 会话恢复与并发

- `session_load` 返回 `preset`（`SessionLoad` 视图补字段；`SessionSummary` 已有 `preset`
  可复用，见 `crates/drust-headless/src/session_store.rs:96-97`）。
- 切到某会话后 `turn_submit` 不传 preset，Rust 侧读 header 装配。
- 多会话并行时各轮独立装配、各用各的工具集；同一会话仍串行（写入者锁不变）。
- 运行中改设置里的默认 preset：只影响之后新建的会话。

### 4.5 子代理 / fork / 计划任务

- subagent：继承父会话 preset（`drust-team` 创建子会话时把父 preset 传进去）。
  minimal 下没有 `tool-agent`，子代理工具自然缺失，UI 要提示“当前会话为 minimal，子代理不可用”。
- fork：继承父 `header.preset`。
- schedule：创建任务时记录当时的默认 preset，写进会话头（`origin = schedule`）。

### 4.6 插件页

- `plugins_get` / `plugins_set` 增加参数 `preset: Option<String>`，缺省用当前会话 preset；
  `inventory(data_dir, preset)` 与 `save_plugin_patch(data_dir, preset, patches)` 直接支持任意名字
  （两个函数本来就是参数化的，只是桌面调用处硬编码了）。
- 页面标题显示 `预设插件 · standard` 或 `· minimal`；切换会话时重新拉取。
- 保存仍只写 `data_dir/plugins.toml`（用户层按 id 合并，不改内置预设）。

## 5. UI 变更

- 新建会话：选择器（standard / minimal），minimal 的说明写「只有文件工具：无 shell、无子代理、无联网」。
- 侧边栏会话项：preset 徽标（standard / minimal），一眼看出会话档位。
- Inspector / 会话信息：preset + 当前工具数。
- 设置页：默认 preset 选择器。
- 插件页：标题带 preset；minimal 会话下展示 minimal 的行清单。

## 6. 兼容与迁移

- 老会话 header 已有 preset（历史版本写的是 `standard`），无需迁移。
- 老 `settings.json` 缺 `default_preset` → 加载时补 `standard`（惰性回写一次）。
- CLI / headless 行为不变：`--preset` 只影响新建会话；不传 → `standard`；`presets` 子命令不变。
- 旧调用方（不带 preset 参数的 `plugins_get/plugins_set`）保持兼容：缺省取当前会话 preset。

## 7. 测试计划

单元：

- `Settings` 反序列化缺 `default_preset` → 回退 `standard`；
- `valid_preset` 拒绝非法名（已有测试，补一条未知名字的装配错误用例）；
- `build_config(preset: Some("minimal"))` 后 `tool_preset` 正确；
- `base_tools`：`Some("minimal")` 只含 fs；`None` 按现状回退（或按新语义回落 standard）。

集成（`crates/drust-headless/tests`）：

- 两会话并行：standard 会话有 shell/web，minimal 会话没有；互不影响；
- resume：按 header preset 装配，工具集一致；
- 未知 preset：建会话即报错，错误信息包含 preset 名；
- fork 继承 preset；subagent 继承父 preset；
- schedule 会话按默认 preset 装配。

桌面（`apps/desktop`）：

- e2e：新建 minimal 会话 → 首轮工具列表无 shell/agent；切回 standard 会话 → 有；
- 设置默认 minimal → 新会话默认 minimal，已有会话不变；
- 插件页：切换会话后标题与行清单跟着变。

## 8. 任务拆解

| 编号 | 内容 | 改动文件 | 预估 |
|---|---|---|---|
| T1（前置） | 修 bug：`preset: None` 绕过预设；`RuntimeConfig` 增 `tool_preset`；`base_tools` 走它 | `drust-runtime/src/{config,plugin,runtime}.rs`、`apps/desktop/src/state.rs` + 回归测试 | 0.5 天 |
| T2 | `Settings.default_preset` + `SettingsView` + 设置页选择器 | `apps/desktop/src/settings.rs`、`ui/.../SettingsDialog.tsx` | 0.5 天 |
| T3 | 创建链路：`turn_submit` 增参、draft 携带 preset、header 写定、新建会话选择器 | `commands.rs`、`bridge/*.ts`、`App.tsx`、`Sidebar.tsx` | 1 天 |
| T4 | 会话恢复：`SessionLoad` 带 preset、徽标、切会话刷新 | `session_store.rs`、`bridge`、`Sidebar`、`Inspector` | 0.5 天 |
| T5 | 插件页参数化 preset | `commands.rs`、`bridge`、`SettingsDialog.tsx` | 0.5 天 |
| T6 | 测试与文档（本文 + 回归测试清单） | 各 crate 测试、docs | 0.5 天 |

合计约 3 天；T1 可独立先落，风险最小，且顺带修掉插件页“写了不生效”的问题。

## 9. 验收标准（DoD）

- [ ] 新建会话可选 standard / minimal，`header.preset` 正确落盘；
- [ ] minimal 会话工具表只有文件工具（无 shell / web / agent / 子代理），且装配不报错；
- [ ] standard 会话与今天行为一致（既有测试全绿，不新增失败）；
- [ ] resume / 切会话保持 preset；fork 与 subagent 继承父会话 preset；
- [ ] 设置里的默认 preset 生效，对已有会话无影响；
- [ ] 插件页按会话 preset 展示；工具行补丁真正生效（含 minimal 的 `tool-fs`）；
- [ ] CLI / headless 行为不变；`cargo fmt --check`、`clippy -D warnings`、`cargo test --workspace` 全过。

## 10. 风险与开放问题

1. **能力层固定 standard 与“minimal 名不副实”的张力**：本方案接受 minimal 只减工具；
   若以后要做“省上下文/省模型”的档位，需要单独引入 agent preset 概念，与工具集 preset 分开。
2. **用户补丁是全局按 id 的**：改 minimal 的 `tool-fs` 会影响 standard 会话的同 id 行。
   要么在插件页明示，要么后续给补丁加 preset 维度（不建议现在做，会破坏 kernel 的“按 id 合并”不变量）。
3. **每轮独立装配的开销**：多会话并行会各自 `Runtime::build`，内存与启动成本随会话数线性增长；
   现有行为已如此，本改动不加剧，但可记入性能观察项。
4. **minimal 下子代理不可用**：UI 提示而非报错；team 工具的缺失要在工具面板可见。
5. **未知 preset 的失败位置**：建议在 `turn_submit` 装配前校验（读到 preset 名后先 `preset::load` 一次），
   失败信息直接返回给 UI，避免“首条消息发出去了才报错”。

## 11. 与 DSH 的对照

DSH 在创建会话时选择 agent preset（预设包含工具、提示词、模型等组合），DeepRusting 现有
preset 只是工具集档位。本改动的目标不是复刻 DSH 的完整概念，而是先把「会话级选择 + 按会话装配 +
持久化 + UI 入口」这条链路打通；等工具集维度跑顺之后，再讨论是否把提示词/模型档位也纳入 preset。

# 桌面会话级权限与审批（对齐 DSH）

> 状态：设计稿（未实现）。与 [DESKTOP-SESSION-PRESET.md](./DESKTOP-SESSION-PRESET.md) 共用同一批会话级改动，建议合并为一次实现。
> 目标读者：实现桌面设置 / 权限 / 审批链路的 agent。行号以文档编写时的仓库状态为准。
> 关联：[ARCHITECTURE.md](../ARCHITECTURE.md)、[DSH-ALIGNMENT.md](./DSH-ALIGNMENT.md)、[TODOS.md](../TODOS.md)。

## 1. 结论先行

1. **权限（沙箱范围）与审批（执行命令前是否确认）是同一件事的两个轴**，拆成两个下拉框会让用户组合出危险又看不懂的状态。对外只暴露一个「权限档位」，内部映射到 `SandboxLevel × ApprovalMode`。四档：只读、工作区可写（需确认，默认）、工作区可写（免确认）、完全访问；高级两轴放设置里给需要的人。
2. **常驻输入框的是档位 chip**，形态对齐 DSH：图标 + 中文档位名 + 展开箭头，菜单向上弹，切换只影响当前会话、从下一轮开始（沙箱即时生效，审批在下一轮构建 Runtime 时生效）。完全访问与「免确认」方向必须弹**二次确认**（`RiskConfirmation` 式：标题 / 说明 / 勾选「我已了解风险」/ 取消 / 启用），降低权限不弹。
3. **设置页的两个控件只改「新会话默认」**，文案改成「默认权限 / 默认审批」，明确「只影响之后创建的会话，不改变当前会话」——DSH 的设置行就是这个语义（`PermissionRow.tsx:1-4`）。
4. **新建会话时选择**：在新建会话弹窗里带一行「权限」下拉，默认取设置页的默认值；选完全访问同样二次确认。DSH 没有这个弹窗（它用设置默认 + composer chip），这一项是 DeepRusting 的增量，可做成设置项「新建会话时显示权限选择」默认开、可关。
5. **权限写进会话 header 成为写定值**（`{ sandbox, approval }`），变更落 `session.permission_changed` 事件，记录 from/to/source。恢复会话、fork、子代理因此免费继承；子代理只能继承或降低、不能升。
6. **只读档禁止 shell 工具**（`shell` / `persistent_shell` 不暴露，直接拒绝而不是"执行了再被拒"）。理由：只读语义的核心是"不改任何东西"，shell 里的重定向/管道可以写文件，光靠沙箱策略在 Windows 下挡不住。

与 DSH 的差异是刻意的：DSH 的 `auto` 自动审查我们没有评审器，不做；DSH 的 `/permission` slash 命令我们没有 shell 命令通道（除非后续做）。换成 Tauri 命令 `permissions_set`。

## 2. 现状与证据

| 现状 | 位置 | 说明 |
| --- | --- | --- |
| 沙箱三档 | `apps/desktop/src/settings.rs:24-31`（`SandboxLevel`），解析在 `:36-46`，默认值在 `:117` | `read-only` / `workspace-write` / `danger-full-access`，默认 workspace-write；坏值回退并只告警一次 |
| 审批 | `apps/desktop/src/settings.rs:89-90`（`ask_shell: bool`）→ `crates/drust-headless/src/config.rs:22-31`（`ApprovalMode::{Allow, Deny, Ask}`） | 桌面只用到 Ask/Allow，`Deny` 没有入口；`Ask` 在无 approver 时 fail closed（`config.rs:28-30`） |
| 设置页「执行命令前需要确认」 | `apps/desktop/ui/src/components/SettingsDialog.tsx:505-515`（开关与 `:511` 说明） | 布尔；只覆盖「类 shell 工具」，且这层语义与沙箱档位有重叠 |
| 设置页「文件与命令权限」 | `apps/desktop/ui/src/components/SettingsDialog.tsx:518-531`（`SANDBOX_OPTIONS` 在 `:75-81`，默认 `:200`） | 三档 select + 说明；默认 `workspace-write` |
| 装配 | `apps/desktop/src/state.rs:211-221`（`build_config` 里 `approval: if settings.ask_shell`） | 全局 settings 快照 → `HeadlessConfig`；没有会话级覆盖 |
| 会话 header | `crates/drust-session/src/header.rs:35-64` | 没有 sandbox/approval 字段，权限目前完全在 settings 里 |
| 审批 UI | `apps/desktop/src/approval.rs` | 事件 `approval-requested` + `pending` map + `approval_decide` |
| 无会话级权限 | — | 会话 header 目前只有 preset/model/approval？`header.rs` 无权限字段 |

结论：能力都有，缺的是**语义收敛**（两轴 → 一档）、**作用域**（全局 → 会话）、**生效点**（header 写定 + 事件）和**提权确认**。

## 3. 目标与非目标

**目标**

- 会话创建时确定权限档位（新建会话弹窗 + 设置默认），写进 header。
- 输入框常驻档位 chip，可切换；提权必须二次确认，降低权限即时。
- 设置页只剩默认值与高级两轴；旧「执行命令前需要确认」开关并入档位映射。
- 事件化：`session.permission_changed`，为审计、恢复、子代理继承提供依据。
- 只读档禁用 shell 工具。

**非目标**

- 不做逐工具审批矩阵（工具级 allow/ask/deny 模板）——那是设置里的第二个大表，先不做；保留 `approval` 轴整体开关。
- 不做「按会话持久化临时提权」——关闭会话即消失。
- 不做 auto 自动审查（没有 reviewer 实现）。
- 不做 slash `/permission` 命令（无命令通道；Tauri 命令即可）。

## 4. 语义

### 4.1 档位表

| 对外档位 | sandbox | approval | shell 工具 | 说明 |
| --- | --- | --- | --- | --- |
| 只读 | `read-only` | `Deny` | 不暴露 | 只读工具；写文件/执行命令都不可用 |
| 工作区可写（需确认） | `workspace-write` | `Ask` | 暴露，执行前审批 | 默认档 |
| 工作区可写（免确认） | `workspace-write` | `Allow` | 暴露，不审批 | 用户自担风险 |
| 完全访问 | `danger-full-access` | `Allow` | 暴露，不审批 | 提权确认 + 红色 chip 提示 |

内部合法组合是两轴叉乘（`read-only|workspace-write|danger-full-access` × `Allow|Deny|Ask`），但 UI 只提供上表四档；设置里的高级两轴组合出表外组合时，chip 显示「自定义」。旧设置迁移（只有 `sandbox` 字符串 + `ask_shell` 布尔）：`sandbox=read-only` → 只读（忽略 `ask_shell`）；`sandbox=danger-full-access` → 完全访问；其余按 `ask_shell` 定「需确认 / 免确认」。旧文件里不可能出现 `Deny`（桌面从不写它），读取 headless 留下的日志时才需要按「只读」兜底并提示一次。

### 4.2 生效时机

- 沙箱：下一条命令执行时按当前档位判定（`ToolSpec.sandbox` 由工具执行层读取 `Config.sandbox`）。
- 审批：Ask 时审批回调读会话档位。审批发生在轮内，切换档位后**当前轮内已排队/已发起的工具调用按旧档位处理**，下一轮开始用新档位——与 DSH「每次变更由 Session 投影确认」一致，避免轮内状态撕裂。
- 文档里明确：chip 切换后 UI 立即显示新值，但会有一句「下一轮生效」。

### 4.3 来源与继承

| 场景 | 权限来源 |
| --- | --- |
| 新建会话（授权了弹窗） | 弹窗选择 → header 写定 |
| 新建会话（未显示弹窗） | `Settings.default_permissions` → header 写定 |
| 恢复会话 | 磁盘 header 为准（不信设置） |
| fork | 父会话 header 权限 |
| 子代理 | 父会话当前权限，**只能等于或更低**（实现里加断言，子代理升权忽略并记日志） |
| 定时任务 | 设置默认（无人可用对话框确认提权，必须从默认档开始，且默认档不含免确认） |

### 4.4 事件

`session.permission_changed`：
```json
{"sandbox": "workspace-write", "approval": "Allow", "previous": {"sandbox": "workspace-write", "approval": "Ask"}, "source": "user" | "new_session" | "fork" | "subagent_clamp"}
```
- 同时写 `header.permissions`（会话写定值），在 `create_session_log` 的种子 header 里就带上。
- 投影「当前权限」= header 写定值，除非有更高 seq 的 `session.permission_changed`（与现有 header 规则一致）。
- 事件里只放档位，不放理由；理由在 UI 上提示。

## 5. 设计

### 5.1 数据模型

1. `drust-session/src/header.rs`：`Header` 增加 `permissions: Option<Permissions>`（`{ sandbox: SandboxLevel, approval: ApprovalMode }`，serde 默认缺省；旧日志读取时为 `None` → 视为设置默认）。
2. 会话级命令：`permissions_set(session_id, sandbox, approval)`（Tauri 命令 + headless 侧函数），校验组合合法、提权需二次确认（UI 侧保证，命令侧只做合法性校验）、写事件、更新 `AppState` 内存快照。
3. `run.rs`：`build_config` 组装时，若 `session: Some` 且加载到 header.permissions，覆盖 settings 的 sandbox/approval（`RuntimeConfig` 加 `permissions` 字段，与 preset 同构）。

### 5.2 新建会话弹窗

- 三字段：预设（已有 T1 设计的 preset 下拉）、权限（四档下拉，默认 = 设置默认）、可选「工作目录」。
- 默认「显示弹窗」=`Settings.show_new_session_dialog`：`when_asked`（只在用户点「新建（自定义）」时显示）或 `always`；DSH 对齐的默认是 `when_asked`（普通「新建会话」直接用默认值），用户可切到 `always`。
- 弹窗里选完全访问 → 二次确认；确认后写 header。

### 5.3 输入框 chip（对齐 DSH）

DSH 证据（`dsh-client-ui-permission-presets`）：

- 注册点：`ctx.slots.register({ name: 'conversation.input.permission', ... }, PermissionSelect)` + 设置行 `settings.general.group.display.item`（`src/client/index.ts:169-184`）。
- 形态：`PermissionSelect.tsx:172-200`——`button.trigger` 内「图标 + 档位名 + chevron」，`Menu side="top"` 向上弹；当前档位 `active`；`locked || busy` 禁用。
- 确认：`choose` 只在选中 `FULL_ACCESS`/`AUTO_REVIEW` 时打开 `RiskConfirmation`（勾选 acknowledge 才能启用）；其余档位直接 `submit`（`PermissionSelect.tsx:118-129`）。
- 设置行：`PermissionRow.tsx:59-77` 同样只对完全访问弹确认；行文案说明「只影响之后创建的会话」（README.zh.md:38-40）。
- 数据：`/permission` 选择器与 composer chip 共享一个进程级目录（`catalog.ts`），当前值来自会话 `permissions` 投影（`index.ts:191`、`PermissionSelect.tsx:82`），每次切换提交 `/permission <preset>` 命令（`index.ts:133-142`），宿主确认。

DeepRusting 落地：

- 新组件 `apps/desktop/ui/src/components/PermissionChip.tsx`，挂在输入卡片底部工具栏，位于模型选择器右侧、发送按钮左侧。
- 点击弹 `Menu`（side top）：四个档位行，当前档打勾；选中后：
  - 降低或同档：立即 `permissions_set`；
  - 提权（→ 只读以外且 approval=Allow，或 → 完全访问）：先 `RiskConfirmation`，勾选后才能调用。
- chip 文案用档位名（完全访问时用 `text-danger` 色 + 图标警示）；tooltip 说明「下一轮生效」。
- 子代理会话（`origin=subagent`）展示父会话档位，只读展示，不可点。

### 5.4 设置页

- 「新会话默认权限」：四档单行下拉（替换旧「文件与命令权限」+「执行命令前需要确认」两行），说明「只影响新建会话；当前会话请在输入框切换」。
- 高级分组：「沙箱」「审批策略」两轴原样保留，给需要 `workspace-write + Deny` 这类少见组合的人；保存后只影响新建会话。
- 旧值迁移：读旧 settings 时按 4.1 的映射表映射一次，写回新字段，旧字段保留读取兼容。

### 5.5 与 preset 改动的关系

- 同一批会话创建链路：`turn_submit(session_id?, prompt, preset?, permissions?)`；preset 文档里的 `RuntimeConfig.preset/tool_preset` 与本文的 `RuntimeConfig.permissions` 一起加。
- 会话列表/头部的 pill：preset 标签 + 权限档位标签（完全访问红、只读灰、默认不显示）。
- 测试与验收合并跑：一次 `set_config` 覆盖两者。

## 6. 安全规则（写死）

1. **提权确认不可跳过**：完全访问与「免确认」方向必须弹确认对话框；对话框内容包含具体后果文案（「将允许读写工作区之外的文件」「将不再逐条审批命令」）。
2. **不继承临时提权**：任何会话的档位只从 header/设置来；运行中切换不写回设置。
3. **子代理只降不升**：创建子代理时 `effective = min(parent, requested)`；`requested` 高于父档位时取父档位并记 `source=subagent_clamp`。
4. **只读禁 shell**：只读档下 `shell`/`persistent_shell` 不暴露给模型（`base_tools` 过滤）；即使模型伪造调用，执行层再按 `Config.sandbox == ReadOnly` 直接拒绝（与 `Ask` 无 approver 时的 fail-closed 同思路，见 `crates/drust-headless/src/config.rs:28-30`）。
5. **审计**：`session.permission_changed` 是审计依据；审批结果事件已有（`approval_requested/decided`），在事件上加 `permission_snapshot` 便于还原「当时是什么档位」。
6. **定时任务**：无人可确认，永远从设置默认档启动；默认档若被设成「完全访问」，创建定时任务时警告。

## 7. UI 细节（对齐 DSH 布局）

- chip 尺寸与 composer 控件同基线（DSH：16px Medium 图标、描边 1.3px；行高 32px 中心线）。
- 菜单向上弹（`side="top"`），不遮挡发送按钮；菜单行 14px Regular 图标。
- 确认对话框复用现有 `RiskConfirmation`（DSH 同名组件，字段：title/description/acknowledgeLabel/cancelLabel/confirmLabel/acknowledged）。
- 完全访问生效后：chip 红色 + 输入框下方常驻一行浅红提示条「完全访问已开启，命令不再逐条确认」。
- 只读生效后：chip 灰色；输入框占位提示不变。

## 8. 测试计划

**单元**

- 档位 → (sandbox, approval) 映射全表；旧设置迁移映射。
- `permissions_set` 非法组合拒绝、提权无确认拒绝（命令侧校验 `requires_confirmation` 标志由 UI 传入？改为：命令侧只校验组合，确认在 UI；加测试「完全访问档位需 acknowledged=true 参数」，双保险）。
- 子代理 clamp 逻辑。
- 只读档 `base_tools` 过滤掉 shell。

**集成**

- 新建会话（always 弹窗）选完全访问 → 事件 + header 写定 → 下一轮命令执行不再出审批卡。
- 工作区可写（需确认）下 shell 命令触发审批卡；点批准后执行；点拒绝后模型收到拒绝结果。
- 运行中从「需确认」切「免确认」：当前轮已排队工具按旧档，下一轮新工具不弹审批。
- resume 一个 header 权限为只读的会话：设置里默认是完全访问，仍按只读执行。
- fork：父会话切到免确认，fork 出来的会话仍是免确认（继承），改父不影响子。

**桌面**

- 弹窗 + chip + 确认对话框的 e2e（手动清单亦可）。
- 审批卡显示会话名与档位。

## 9. 任务拆解（与预设文档合并执行）

| # | 任务 | 文件 | 估时 |
| --- | --- | --- | --- |
| T1 | header.permissions + 事件 + 迁移映射 | `drust-session/src/header.rs`、`event.rs`、`settings.rs` | 0.5 天 |
| T2 | `permissions_set` 命令 + 运行时覆盖（`RuntimeConfig.permissions`） | `drust-headless/src/run.rs`、`apps/desktop/src/state.rs`/`commands.rs`/`lib.rs` | 0.5 天 |
| T3 | 只读禁 shell + 子代理 clamp | `drust-runtime/src/plugin.rs`、`drust-agent/src/subagent*` | 0.5 天 |
| T4 | 设置页合并（默认权限单行 + 高级两轴） | `SettingsDialog.tsx`、`settings.rs` | 0.5 天 |
| T5 | chip + 确认对话框 + 新建会话弹窗 | `PermissionChip.tsx`、`NewSessionDialog.tsx`、`SettingsDialog.tsx` | 1 天 |
| T6 | 测试 + 文档 + e2e 清单 | 各处 | 0.5 天 |

合计约 3–3.5 人日；与预设 T1/T3 合并后约 4–4.5 人日。

## 10. 完成标准（DoD）

- [ ] 会话 header 写入 `permissions`；恢复/fork/子代理按规则继承，有集成测试。
- [ ] 设置页只剩「新会话默认权限」+ 高级两轴，旧值迁移有测试。
- [ ] 输入框 chip 常驻，四档切换；提权必确认，降低即时；只读 chip 灰、完全访问 chip 红 + 提示条。
- [ ] 只读档模型不可见 shell 工具，执行层拒绝伪造调用。
- [ ] 运行中切换在下一轮生效，有测试。
- [ ] `cargo fmt` / `clippy -D warnings` / `cargo test` 全过；桌面手动清单通过。

## 11. 风险与开放问题

1. **新建会话弹窗打断成本**：DSH 靠设置默认 + composer chip 不弹窗；如果用户问卷显示弹窗烦，可把默认改成 `when_asked`（普通新建用默认，只有「新建（自定义）」才弹）。
2. **只读禁 shell 是产品判断**：只读档如果仍允许 shell（沙箱挡住写），会牺牲「只读但可诊断」的场景；当前拍板为禁，若之后需要，改为「只读 + Ask」组合并重新评估。
3. **轮内审批与档位切换的边界**：当前轮已发起的工具按旧档；若用户期望「立即生效」，需要审批回调实时读取，代价是轮内状态撕裂，不建议。
4. **DSH 的 `auto` 档**：等未来有 reviewer 再考虑；当前四档够。

## 12. DSH 对齐记录（证据）

- 包：`@deepseek-ai/dsh-client-ui-permission-presets`（本轮从 `D:\deepseekharness\resources\app.asar` 抽取，见 `D:\dshworkspace\dsh-extract\node_modules\@deepseek-ai\dsh-client-ui-permission-presets`）。
- 行为：设置行只改未来会话默认；`conversation.input.permission` chip 切换当前会话；`/permission` 装饰选择器与 chip 共享目录；当前值来自会话 `permissions` 投影；提权（完全访问 / 自动审查）在可见选择时走 `RiskConfirmation` 勾选确认，直接键入 `/permission <preset>` 视为明确同意。
- 中文标签：仅可查看 / 工作区内修改 / 完全权限 / 自动审查（DSH 当前版本截图里 `workspace-write` 显示为「工作区可写（推荐）」；标签由宿主目录提供）。
- 布局：composer 底部工具栏 = 模型选择器 + `conversation.input.permission` chip + 发送区；下方上下文占用环；上方 queue/todo dock。我们照此把 chip 放在模型选择器右侧。

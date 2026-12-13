# 桌面 UI 对齐 DSH —— 实施工作单（A 批）

> 状态：待执行（2026-12-13）。设计依据是 `DESKTOP-UI-ALIGNMENT.md`（含附录 §11 T1 规格、§12 设置去留清单）。本工作单自包含：每个任务给出目标、改动文件、实现要点、验收与提交信息。**一次只做一个任务，一个任务一个提交。**

## 0. 交接说明（先读）

1. 读 `docs/DESKTOP-UI-ALIGNMENT.md` 全文（§5 尺寸、§6 任务、§7 DoD、§11 T1 附录、§12 设置清单），再读 `docs/DESKTOP-PERMISSIONS.md` 与 `docs/DESKTOP-SESSION-PRESET.md`（T4/T5 后续依赖）。
2. 仓库根 `AGENT.md` 是硬约束：日志即事实（先写日志再进下一步）、fold 纯函数、证据分离；**不引入** cordis fiber/JS 插件运行时/整行覆盖 patch/第二个 agent loop/第二份会话状态。
3. 前端改动**不碰 Rust 业务代码**；需要新数据时用现有命令（`settings_get/set`、`session_*`、`schedule_*`）。UI 没有前端单测框架，验收 = `npm run build` 通过 + 手动冒烟（§4）。
4. 中注释/中文案；不新增第三方依赖；不顺手重构无关代码；每个提交都能单独 `cargo test --workspace` 通过。
5. 改完一个任务先在自己本地跑 §3 门禁，再提交，提交信息用 §6 的模板。

## 1. 事实与锚点

| 项 | 值 |
| --- | --- |
| 前端根 | `apps/desktop/ui`（React 19 + TS 5.9 + Vite 7） |
| 构建 | `cd apps/desktop/ui && npm run build`（= `node setup.mjs && tsc -b && vite build`） |
| Rust 门禁 | 仓库根：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` |
| 外壳 | `styles/app.css:9-26`（`.app` 两列 grid、`--sb-w`、`--sb-h`） |
| App 骨架 | `App.tsx` 1247 行：imports(1-26)、组件状态、render（`.app` → Sidebar → main[Topbar、section.view(page-head + scroll + composer-seat[TaskPanel、ErrorBar、Composer])、Statusbar] → Inspector → 弹窗 → toast） |
| 侧栏 | `components/Sidebar.tsx:186-358`（WORKSPACE 标签、新会话、搜索、列表、底部设置） |
| 顶栏 | `components/Topbar.tsx:15-79`（品牌、模型 chip、状态 chip、主题/检查器/窗口按钮、拖拽区） |
| Composer | `components/Composer.tsx:41-93`（textarea + 提示行 + token + 停止/发送） |
| 检查器 | `components/Inspector.tsx:11`（覆盖层，6 小节） |
| 设置 | `components/SettingsDialog.tsx` 741 行（单页表单，§12 有字段清单） |
| 状态栏 | `components/Statusbar.tsx`（消息/工具/token/CWD/引擎点） |
| tokens | `styles/tokens.css`（现有 `--sb-w` 等；T0 统一色板/圆角/动效） |

## 2. 任务

### T0 视觉 tokens 统一（0.5d）

- **目标**：`tokens.css` 建立统一变量，后续任务不再写死颜色/圆角/动效。
- **改动**：`styles/tokens.css`、`styles/app.css`（只替换新样式用到的旧值，不全量重写）。
- **要点**：新增 `--dr-radius-card:10px`、`--dr-radius-input:8px`、`--dr-radius-chip:6px`、`--dr-radius-button:8px`、`--dr-dur:160ms`、`--dr-ease:cubic-bezier(0.4,0,0.2,1)`、`--dr-shadow-card`、`--dr-bg-panel`、`--dr-border`、`--dr-text`、`--dr-text-muted`、`--dr-accent`；暗色同步在 `[data-theme='dark']`（现有名字以实际 CSS 为准）。§5 的尺寸表进 tokens（侧栏/右栏 min/max、rail 56、composer 行 36、设置 824×800/212）。
- **验收**：`npm run build` 通过；深浅两主题手工看一遍无颜色异常；`styles/` 新增样式不再出现裸 hex（新代码）。
- **提交**：`style(desktop): 统一视觉 tokens`

### T1 壳三栏 + 宽度持久化（1d，规格见 §11）

- **目标**：`.app` 三列；侧栏收起 56 轨道；右栏占列 300–360；拖动 + 持久化 + 响应式。
- **改动**：`App.tsx`（状态与内联 CSS 变量）、`components/Inspector.tsx`（宽度交给 grid）、`styles/app.css`、`styles/tokens.css`、新增 `components/ResizeHandle.tsx`。
- **要点**：严格按附录 §11.2–§11.5 实现（grid 三列、`dr.sidebar.w`/`dr.panel.w`、收起丢弃宽度回 280、右栏首次 45% 视口钳制、`ResizeHandle` role=separator + 键盘、1024/768/1068/900 断点、删 `app.css:3440-3455` 两条规则）。§11.9 的坑逐条对照。
- **验收**：§11.8 全部条目；另：拖动时 60fps，松手前不写 localStorage。
- **提交**：`feat(desktop): 三栏壳与可调列宽`

### T2 顶栏降级（0.5d）

- **目标**：顶栏只留窗口 chrome + 主题切换；模型 chip、状态 chip 迁出。
- **改动**：`Topbar.tsx`、`App.tsx`、`app.css`。
- **要点**：品牌区留给 T3；删除模型 chip 与状态 chip（模型显示进 composer 控制行 T4、状态点进会话头部 T10/T7）；保留 `windowStartDrag` 拖拽区、最小化/最大化/关闭按钮、双击最大化、主题按钮。
- **验收**：页面上无模型 chip；窗口按钮/拖拽/双击最大化/主题切换全部正常（Windows 上手工验证）。
- **提交**：`refactor(desktop): 顶栏降级为窗口 chrome 与主题切换`

### T3 侧栏对齐（0.75d）

- **目标**：品牌行 + 新会话 + 32px 行/2px 间距 + 搜索 + 收起轨道 36px/12px + 底部设置。
- **改动**：`Sidebar.tsx`、`app.css`。
- **要点**：品牌行（DeepRusting + 新建按钮）；行高 32、间距 2；会话行 hover/选中底；改名/删除交互不变；收起时只露 36×36 图标按钮（新建/搜索/底部设置），`aria-hidden` 裁剪文字；搜索框在展开态可聚焦、收起态不可 tab 到。
- **验收**：§7 侧栏相关项；改名/删除/搜索/新建全部可用；收起态无文字溢出。
- **提交**：`feat(desktop): 侧栏对齐 DSH 行距与收起轨道`

### T4 composer 卡片化（1d）

- **目标**：输入卡片 + 单行控制行（模型位、token 数、停止/发送），Enter 提示进 placeholder。
- **改动**：`Composer.tsx`、`App.tsx`（传模型/token 数据）、`app.css`。
- **要点**：卡片圆角 10、内边距、聚焦态边框；控制行 36px：左侧模型 chip（读 `settings_get` 的模型显示，点击暂不打开菜单——选择器归 T5/后续）、右侧 token 数 + 停止/发送；token 数取最近一轮 usage（没有则隐藏）；上下文占比环：分母用设置里的压缩阈值（>0 时显示占比，否则只显示数字，不做假窗口）；`textarea` 自增高；粗指针（`@media (pointer:coarse)`）输入 16px；Enter/Shift+Enter 提示移入 placeholder。
- **验收**：980/900/768 三档宽度控制行不换行（窄档模型位收缩为图标+截断）；发送/停止/自增高/空输入禁用正常；无 React key 警告。
- **提交**：`feat(desktop): composer 卡片化与控制行`

### T7 右栏停靠化内容重构（0.75d）

- **目标**：T1 已把右栏变成 grid 列；本任务只做内容与开关（宽度/拖动已由 T1 完成）。
- **改动**：`Inspector.tsx`、`App.tsx`、`app.css`。
- **要点**：开关从顶栏移到会话头部（会话名右侧活动点/按钮）；6 小节卡片化（环境/会话/子智能体/文件/运行/后台），与 DSH 面板卡片一致（标题 13px 灰、内容 12–13px）；内容独立滚动；空小节自动隐藏；`aria-label="检查器"` 与 Esc 关闭保留。
- **验收**：开关可用；小节卡片视觉统一；300–360 拖动（T1）与内容滚动无冲突；`WorkspaceDiffCard` 浮动定位不回归。
- **提交**：`feat(desktop): 检查器停靠化与小节卡片`

### T6b 定时任务顶栏入口（0.5d，必须先于 T8 的删除）

- **目标**：定时任务从设置页移到顶栏时钟 popover，功能不丢。
- **改动**：`Topbar.tsx`、`App.tsx`、`components/SchedulePanel.tsx`（直接复用，可加容器样式）、`SettingsDialog.tsx`（本任务先移除内嵌）。
- **要点**：时钟按钮（有活动任务时 badge 数字）；popover 宽 380–440、向上/向下自适应、Esc/外部点击关闭；面板内建/开关/删除沿用现有回调（`onScheduleCreate` 等）；顶栏已有窗口按钮，注意层级与拖拽区。
- **验收**：创建/开关/删除可用；设置页不再出现定时面板；popover 不被窗口拖拽区吞事件。
- **提交**：`feat(desktop): 定时任务顶栏 popover`

### T8 设置模态重构（1.5d，按 §12）

- **目标**：824×800 + 212 nav + 五页（通用/模型/会话偏好/数据与扩展/插件）+ 行级即时保存；删除/合并/移动按 §12 清单。
- **改动**：拆 `components/SettingsDialog.tsx` → `components/settings/`（`SettingsShell.tsx`、`GeneralPage.tsx`、`ModelsPage.tsx`、`SessionPrefsPage.tsx`、`DataPage.tsx`、`PluginsPage.tsx`、`rows/*`）、`app.css`、`App.tsx`（传参）。
- **要点**：824×800 居中、nav 212；内容区独立滚动；行级保存 = 变更即调 `settings_set`（输入框失焦/回车），失败行内红字重试；无底部取消/保存；主题/版本/mock 提示进通用页底部；插件页承接原面板；定时任务页已由 T6b 移除；空页（通知/更新/账户）不渲染；`Mod+,` 打开、Esc 关闭、焦点回触发控件；<768 面板铺满 + 导航变横向条带。
- **验收**：§12.6 验收；每个旧字段仍可读写；五页键盘可达；行级保存后重开设置值仍在。
- **提交**：`refactor(desktop): 设置拆页与行级保存` + `feat(desktop): 设置去留清单落地`

### T2b 窗口 chrome 细化（0.5d）

- **目标**：Windows 标题栏高度变量、内容区左上 16px 圆角、`data-windows-titlebar` 标记与 `apps/desktop/src/lib.rs` 现有窗口状态同步。
- **改动**：`app.css`（变量 + 圆角 + 标记样式）；不新增 Rust 逻辑，只核对 `lib.rs` 事件/窗口状态是否已提供所需标记，缺失时用现有 CSS 手段降级。
- **验收**：Windows 下拖拽区、按钮、双击最大化、圆角正常；macOS/Linux 不回归（布局降级即可）。
- **提交**：`style(desktop): 窗口 chrome 对齐 DSH`

## 3. 门禁（每个提交前）

```powershell
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd apps/desktop/ui; npm run build
```

后三条任一失败不得提交；`cargo test` 必须看到 0 failed。

## 4. 冒烟清单（每个提交后手动）

1. 发送一条消息，流式输出、停止按钮、Markdown/代码块正常。
2. 审批弹窗（执行命令前确认开）出现并可允许/拒绝。
3. 提问弹窗（ask_user 类）出现并可回答。
4. 新建会话、切换、改名、删除、搜索。
5. 打开/关闭检查器，滚动内容；Sessions/运行/用量数据正常。
6. 定时任务：新建、开关、删除。
7. 设置：每个页签打开、每类控件修改后重开值保留。
8. 主题深/浅切换，刷新后保留。
9. 窗口最小化/最大化/关闭/拖拽/双击最大化。
10. 窄窗 900×700 与 768 以下：侧栏抽屉、右栏隐藏、设置铺满。
11. 侧栏收起 56 轨道，主列无溢出。
12. 无控制台报错/React 警告。

## 5. 交付物

每个任务：代码 + 一提交 + 一段手测记录（宽度档位、通过项）。全部完成后在任务回复里给：改了哪些文件、每任务的验收结果、遗留问题、下一步建议（B 批：T6 待办 dock、T9 对话流、T10 状态栏退役、T5 权限 chip——T5 依赖权限模型实现先合并）。

## 6. 提交模板

```
<type>(desktop): <中文摘要>

- <改了什么>
- <验收：命令/手测>
```

type 用 `feat` / `style` / `refactor`；一次提交只含一个任务的改动；不提交 `node_modules`、`dist`、临时截图。

## 7. 边界（不做）

- 不改 Rust 业务代码（除 T2b 核对不改）。
- 不引入 cordis fiber/JS 插件运行时/热装；不新增 npm 依赖。
- 不做 i18n、多窗口、队列 dock、过程折叠三模式（B 批 T9）、状态栏移除（B 批 T10）。
- 不重排 `Inspector` 数据的投影格式；不改会话事件 schema。

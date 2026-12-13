# 桌面 UI 全面对齐 DSH：布局与交互重构（设计稿）

> 状态：设计稿（未实现）。目标是把 DeepRusting 桌面端**已有功能**在外观、布局、交互上对齐 DSH Web 客户端的桌面形态；不新增业务能力，不改后端协议。
> 目标读者：实现桌面前端的 agent。行号以文档编写时的仓库状态为准。
> 关联：[DESKTOP-MULTI-SESSION.md](./DESKTOP-MULTI-SESSION.md)、[DESKTOP-PERMISSIONS.md](./DESKTOP-PERMISSIONS.md)、[DESKTOP-SESSION-PRESET.md](./DESKTOP-SESSION-PRESET.md)、[ARCHITECTURE.md](../ARCHITECTURE.md)。
> DSH 依据：`D:\dshworkspace\dsh-extract`（2026-12-13 从 app.asar 抽取的客户端包，对应 DSH 0.3.0-rc.1），关键结论来自各 `dsh-client-ui-*` 包的 README.zh.md。

## 1. 结论先行

1. **对齐的是"壳"和"控件形态"，不是功能**。DeepRusting 的业务面（会话、审批、定时、插件、用量、检查器）全部保留；DSH 的账户、夜间更新、轨迹视图、引用预览、多窗口不做。
2. **壳从两列改成三列**：DSH 是 sidebar + main + 右栏轨道三栏（右栏可停靠/浮层）；DeepRusting 目前是两列 + 检查器用 `padding-right: 316px` 覆盖正文（`app.css:3440-3454`），改动最大的是这里。
3. **收起态给回 56px 图标轨道**。DSH 侧栏收起后保留 56px 控制栏（`≥768px`）；DeepRusting 收起是 `--sb-w: 0px`（`app.css:24-26`），侧栏内容整体消失。
4. **输入框从"文本框 + 提示行"改成"卡片 + 卡片内控制行"**：DSH 的 composer 是输入卡片，控制行里依次是权限 chip、模型位（≤360px）、活动控件、发送；上下文占用环在卡片内。DeepRusting 现在是 textarea + Enter 提示 + token 数 + 停止/发送（`Composer.tsx:41-93`）。
5. **顶栏降级为窗口 chrome**。DSH 没有独立的"应用顶栏"：会话标题栏在 chat 里，模型/权限/状态都在 composer 控制行。DeepRusting 的 Topbar 承载品牌、模型 chip、状态 chip、主题/检查器/窗口按钮（`Topbar.tsx`），模型与状态应下移；**主题切换按钮保留在顶栏**（已拍板），顶栏只留窗口区 + 主题按钮。
6. **设置从单列表单改成 824×800 模态 + 212px 左侧分区导航**（DSH `ui-settings-general`），分区沿用 DSH 命名：通用 / 会话偏好 / 交互与快捷键 / 数据管理 / 插件 / 关于。
7. **状态栏退役**。DSH 没有底部状态栏，信息分散在 composer 的上下文环、会话面板"环境"分区、每轮页脚。DeepRusting 的 Statusbar（消息数/工具数/token/CWD/引擎点）迁入这三处，组件删除。
8. **分两批做**：A 批（壳、侧栏、顶栏、composer、右栏、设置、tokens）≈ 6.6 人日；B 批（待办 dock、对话流细节、状态栏退役、权限 chip 接入）≈ 2.2 人日。权限 chip 依赖 [DESKTOP-PERMISSIONS.md](./DESKTOP-PERMISSIONS.md) 的会话级权限模型先落地。

## 2. DSH 基线（证据）

| 面 | DSH 事实 | 出处 |
| --- | --- | --- |
| 三栏壳 | AppFrame 组合 `sidebar` / `main` / `rightbar`；右栏先让步保护中栏，全屏由占用方呈现 | `dsh-client-ui-layout/README.zh.md` |
| 侧栏宽度 | 264～420px，默认 280；≥768px 收起保留 56px 控制栏；<1024px 自动收起；<768px 无原生顶栏时用模态抽屉 | 同上 |
| 右栏宽度 | 首次打开 45% 视口，之后保留像素偏好，上限 70%；为保中栏 400px 先缩到 300px，再报空间不足 | 同上 |
| 窗口 chrome | Windows `data-windows-titlebar` 预留标题栏高度、内容区左上 16px 圆角；macOS hiddenInset 红绿灯旁挂 `shell.leading` 座；`--dsh-frame-top-clearance` 48px | 同上 |
| 侧栏结构 | 品牌行（mark+name 两个 slot）、New Session、导航 panellist（行高 32px/间距 2px）、收起 36px/12px、Settings 固定底部 | `dsh-client-ui-sidebar/README.zh.md` |
| 会话面板 | 会话标题栏第一个工具按钮控制；停靠时宽 300–360px、需 ≥348px 留白、距末端 8px、标题栏下 12px、止于输入框上方；窄时浮层 280px；停靠偏好存 localStorage | `dsh-client-ui-session-panel/README.zh.md` |
| 设置 | 824×800 模态（受视口约束），212px 导航；分区：常规/会话偏好/交互与快捷键/数据管理/通知/账户/更新/插件；<768 变横向条带 | `dsh-client-ui-settings-general/README.zh.md` |
| 设置行 | 分组 `settings.general.group`、行 slot；分组卡片自动分割线；未提供行的分组整体隐藏 | 同上 |
| composer | 输入卡片 + 控制行：模型位按内容宽（≤360px）、放不下退化为图标；上下文占用环用"统计控件圆角"；粗指针草稿字号 ≥16px；队列 dock 在输入卡上方 | `dsh-client-ui-conversation/README.zh.md` |
| 对话流 | 过程折叠三模式（精简/标准/详细）；轮次 token 用量；已完成轮次页脚（操作行）；继承历史分隔线 | `dsh-client-ui-chat/README.zh.md` |
| 审批 | 基于 `conversation.approval.card` Factory：允许为主按钮高亮、拒绝描边；可选"记住我的选择"复选；Enter 允许 / Esc 拒绝；warning 悬停卡片 | `dsh-client-ui-approval/README.zh.md` |
| 主题 | 主题快照投影到 document：`body[data-ds-dark-theme]`、别名 token、字号/字体列表；刷新保留侧栏与右栏宽度 | `dsh-client-ui-layout/README.zh.md`、`ui-theme` |

DSH 对齐里刻意**不抄**的部分：dockkit 的分裂树/浮窗引擎（它是 DSH 右栏与任务面板的底层，DeepRusting 用固定三栏就够）、队列 dock（DeepRusting 单轮模型没有排队消息）、账户与夜间更新（没有后端）、轨迹视图/引用预览/图片灯箱（没有对应功能）。

## 3. 现状（DeepRusting 桌面）

| 面 | 现状 | 位置 |
| --- | --- | --- |
| 壳 | `.app` 两列 grid：`var(--sb-w) minmax(0,1fr)`；收起时 `--sb-w: 0px` | `apps/desktop/ui/src/styles/app.css:9-26` |
| 右栏 | 检查器是覆盖层：`data-inspector-visible` 时正文 `padding-right: 316px`；<1080px 取消内缩 | `app.css:3440-3454`、`Inspector.tsx:1-90` |
| 侧栏 | WORKSPACE 标签 + 新会话 + 搜索 + 会话列表（时间/运行脉冲/行内改名/删除）+ 设置/版本底部；无品牌行 | `Sidebar.tsx:186-358` |
| 顶栏 | 品牌区、模型 chip、状态 chip（空闲/运行中/正在停止/已完成/出错）、主题/检查器/窗口按钮；自绘拖拽区 | `Topbar.tsx:1-70` |
| 中栏 | `page-head`（会话标题 + CWD + "日志即事实"）+ `scroll#scroll`（Hero / Flow）+ `composer-seat`（TaskPanel + ErrorBar + Composer）+ Statusbar | `App.tsx`（骨架见 b40 摘要）、`app.css:1749-1764` |
| 输入区 | textarea（36–336px 自增）+ 提示行（Enter 发送、Shift+Enter 换行、token 估算）+ 停止/发送 | `Composer.tsx:41-93` |
| 任务面板 | 待办 + 目标折叠卡片，位于 composer 上方 | `TaskPanel.tsx:1-45` |
| 检查器 | 6 个可折叠小节：环境/会话/子智能体/文件改动/运行中/后台任务；无内容时整体隐藏 | `Inspector.tsx:1-90` |
| 状态栏 | 消息数 / 工具数 / token 估算 / CWD / 引擎状态点 | `Statusbar.tsx:1-40` |
| 设置 | 单列滚动表单：API 地址、模型、Key、系统提示、执行前确认、文件与命令权限、异步委派、计划模式、定时任务、插件、主题、用量 | `SettingsDialog.tsx:419-560+` |
| 弹窗 | 审批（审批对话框）/提问（QuestionDialog）/确认（ConfirmDialog）/Toast/ErrorBar/Hero | `components/*` |

一句话：**功能齐、控件是"表单式"的**；DSH 的控件是"控件行 + 面板 + dock"式的。对齐主要是重排，不是重写业务。

## 4. 对齐矩阵

| # | 面 | DSH | DeepRusting 现状 | 对齐动作 |
| --- | --- | --- | --- | --- |
| 1 | 壳几何 | 三栏 + 右栏轨道，宽度规则见 §2 | 两列 + 覆盖式右栏 | 改三列 grid；侧栏 280（可拖 264–420）；右栏 300–360（默认 320，可拖）；收起侧栏 56px 图标轨 |
| 2 | 侧栏 | 品牌行 + New Session + 导航 + Settings 底部 | WORKSPACE 标签 + 新会话 + 搜索列表 | 顶部改品牌行（图标 + 产品名 + 版本小字）；行高统一 32/间距 2；收起态只留图标 + 底部设置图标 |
| 3 | 顶栏 | 无应用级顶栏；会话标题栏在 chat 内 | 品牌 + 模型 chip + 状态 chip + 窗口按钮 | 顶栏只留：拖拽区 + 窗口按钮（最小化/最大化/关闭）+ **主题切换按钮（保留不动）** + 可选菜单按钮；模型/状态迁移到 composer 控制行与会话头部 |
| 4 | 会话头部 | 标题栏 + 工具按钮（会话面板开关第一个） | page-head：标题 + CWD + 架构宣言 | 标题 + CWD 保留；右侧加工具按钮组：会话面板开关、（未来）任务/权限；"日志即事实"文案**移入检查器"环境"分区**（已拍板） |
| 5 | 对话流 | 分组 + 过程折叠三模式 + 轮页脚（用量/操作） | Flow/Step/Turn/ToolCard/Markdown 已有 | 加"工作步骤展示"设置项（精简/标准/详细）；已完成轮加页脚行：token 用量 + 复制 + fork（复用现有 fork 命令） |
| 6 | composer | 卡片 + 控制行（权限 chip、模型位、活动、发送）+ 上下文环 | textarea + 提示行 + 停止/发送 | 卡片化：border/圆角/内边距；控制行从上到下：权限 chip（先占位）、模型位、token/上下文环、停止/发送；Enter 提示收进 placeholder/tooltip |
| 7 | docks | 队列 dock + 待办 dock 在输入卡上方 | TaskPanel 卡片 | 位置不变，样式改 dock 卡片（圆角 8、边框、标题行 + 计数 badge + 折叠动画）；不加队列 |
| 8 | 右栏 | 停靠面板 300–360，标题栏开关，分栏可排序 | 覆盖式 316px 检查器，顶栏开关 | 改停靠列（占 grid 第三列）；开关移到会话头部；宽度持久化；小节改"卡片 + 标题"堆叠，内部滚动 |
| 9 | 设置 | 824×800 + 212 nav + 分区 + 分组行 | 单列表单 + 子视图 | 重构为模态两列：左 nav（通用/模型/会话偏好/权限/插件与定时/数据/关于），右侧滚动；表单控件样式沿用 tokens |
| 10 | 审批 | takeover 卡片：允许主按钮高亮、拒绝描边、记住选择、Enter/Esc | 居中模态对话框 | 改为 composer 接管卡片（或保留模态但用同款卡片视觉）：主按钮高亮、拒绝描边、记住选择由调用方给；键盘 Enter/Esc 语义对齐 |
| 11 | 状态栏 | 无 | 底部状态栏 | 删除组件；消息数/工具数/token 迁会话面板"环境"；CWD 已在 page-head；引擎点并入会话头部状态 |
| 12 | 主题 | 设置驱动 tokens；刷新保留宽度 | tokens.css + 顶栏切换按钮 | 保留快速切换；设置里补"外观/字号/字体"分组；圆角/颜色/阴影统一到 tokens（6/8/10/12/16） |
| 13 | 窄宽 | <768 抽屉、<1024 自动收侧栏、右栏空间不足自动收 | 无响应式规则 | 加 <1024 自动收起侧栏；<768 侧栏抽屉 + 右栏浮层；移除覆盖式 inspector 的 1080 特例 |
| 14 | 快捷键 | Mod+, 设置；Mod+B 侧栏；Esc 关闭最上层 | Mod+K 新会话、Mod+B 侧栏、Mod+J 检查器、Esc 分层 | 统一为：Mod+K 新会话、Mod+B 侧栏、Mod+J 会话面板、Mod+, 设置；保留 Esc 分层关闭 |

## 5. 目标规格

1280 宽窗口（可缩放）：

```
┌───────────────────────────────────────────────────────────────┐
│ [拖动区] 品牌/菜单                    –  □  ×   （窗口 chrome）│
├──────────┬────────────────────────────────────┬───────────────┤
│ 品牌行    │ 会话标题 · CWD        [面板] [⋯]   │ 会话面板       │
│ 新会话    │ ┌────────────────────────────────┐ │ 环境           │
│ 会话列表  │ │ 消息流（分组/折叠/轮页脚）      │ │ 会话           │
│ 搜索      │ │                                │ │ 子智能体       │
│ …        │ └────────────────────────────────┘ │ 工作区改动     │
│ 设置      │ ┌ 待办 dock（待办 N）────────────┐ │ 运行/后台      │
│          │ │                                │ │               │
│          │ └────────────────────────────────┘ │               │
│          │ ┌ 输入卡片 ─────────────────────┐  │               │
│          │ │ [权限] [模型]        [环] [发送]│  │               │
│          │ └────────────────────────────────┘  │               │
└──────────┴────────────────────────────────────┴───────────────┘
```

尺寸表：

| 项 | 值 |
| --- | --- |
| 侧栏宽 | 280px 默认，可拖 264–420；收起轨道 56px（<768 抽屉，不占列） |
| 右栏宽 | 320px 默认，可拖 300–360；首次打开按视口 45% 计算后钳制；<1068 窗口时先缩右栏再收 |
| 正文列 | 现有 `max-width: 620px` 保留（`app.css:827`），composer 卡片与正文同宽 |
| composer 控制行 | 单行高度 36px；模型位 ≤360px，放不下退化图标；粗指针输入字号 16px |
| 设置模态 | 824×800，视口不足时铺满；左 nav 212px |
| 圆角 | 卡片 10、输入/菜单 8、chip 6、按钮 8、窗口内容 16（左上） |
| 动效 | 宽度/折叠 160ms，`cubic-bezier(0.4,0,0.2,1)`；减少动态效果时禁用 |

## 6. 任务拆解

按批次串行；每项独立提交，提交信息沿用仓库风格（`feat(desktop): …` / `style(desktop): …`）。估时为一人日。

**A 批（布局骨架，≈ 6.6 人日）**

| id | 任务 | 改动 | 验收 |
| --- | --- | --- | --- |
| T0 | 视觉 tokens 统一 | `styles/tokens.css`、`app.css` 色板/圆角/阴影/字号；暗色同步 | 两种主题截图一致；无硬编码色值新增 |
| T1 | 壳三栏 + 宽度持久化 | `app.css`、`App.tsx`：grid 三列；`--sb-w` 280/56；`--panel-w` 320；localStorage `dr.sidebar.w`/`dr.panel.w`（附录 §11）；<1024 自动收侧栏 | 拖拽宽度、刷新保留；收起 56px 有图标；<1024 自动收起 |
| T2 | 顶栏降级 | `Topbar.tsx`、`App.tsx`、`app.css`：窗口 chrome + 拖拽区 + 窗口按钮 + 主题切换（保留）；模型/状态 chip 删除 | 窗口按钮/拖拽/双击最大化/主题切换不变；页面无模型 chip |
| T3 | 侧栏对齐 | `Sidebar.tsx`、`app.css`：品牌行、行高 32/2、收起轨道 36/12、搜索与列表样式、底部设置 | 品牌行/收起态/搜索/改名/删除全部可用 |
| T4 | composer 卡片化 | `Composer.tsx`、`App.tsx`、`app.css`：卡片 + 控制行（模型位、上下文环、token、停止/发送）；Enter 提示入 placeholder；16px 粗指针 | 单行控制行 ≥900 宽不换行；窄宽退化；发送/停止/自增高正常 |
| T7 | 右栏改停靠列 | `Inspector.tsx`、`App.tsx`、`app.css`：第三列；会话头部开关；宽度拖拽与持久化；小节卡片化 | 300–360 可拖；<1068 自动收；内容滚动；开关在会话头部 |
| T8 | 设置模态重构 | `SettingsDialog.tsx`、`app.css`：824×800、212 nav、五分区（通用/模型/会话偏好/数据与扩展/插件，附录 §12）、行级即时保存、Esc/焦点陷阱 | 所有现有字段可读写；窄视口铺满；键盘可达；无底部保存按钮 |
| T6b | 定时任务顶栏入口 | `Topbar.tsx`、`App.tsx`、`SchedulePanel.tsx`：时钟按钮 + popover（复用 SchedulePanel）、活动数 badge；从设置页删除定时面板（前置 T8 之前完成） | 新建/开关/删除可用；设置页无定时分区；Esc/外部点击关闭 |
| T2b | 窗口 chrome 细化 | `app.css`：Windows 标题栏高度变量、内容区左上 16px 圆角、`data-windows-titlebar` 标记对齐 DSH 行为 | Windows 下圆角/拖拽/菜单位置正常 |

**B 批（细节，≈ 2.2 人日）**

| id | 任务 | 改动 | 验收 |
| --- | --- | --- | --- |
| T6 | 待办 dock | `TaskPanel.tsx`、`app.css`：dock 卡片、计数 badge、折叠动画、max-height 滚动 | 无待办时整块不渲染；展开/折叠动画不跳 |
| T9 | 对话流对齐 | `components/transcript/*`、`app.css`：过程折叠设置项；轮页脚（token 用量/复制/fork）；分组间距；system/compaction 行样式 | 三模式切换生效；轮页脚数据来自 usage 投影；fork 可用 |
| T10 | 状态栏退役 | `App.tsx`、删除 `Statusbar.tsx`、`Inspector.tsx`：消息/工具/token 入"环境"；引擎点入会话头部 | 页面无状态栏；信息仍可查；无残留引用 |
| T5 | 权限 chip 接入 | `Composer.tsx`、`App.tsx`：读 `DESKTOP-PERMISSIONS.md` 的会话级权限；chip 菜单 + 提权确认 | 依赖权限模型落地；chip 状态与 header 一致 |

依赖顺序：T0 → T1 → (T3、T2、T4 可并行) → T7 → T6b → T8 → T2b → 冒烟 → B 批。T5 等权限文档实现合并后做。

## 7. 验收清单（DoD）

- [ ] 四种宽度截图对照：1280×800、1024×768、900×700、<768（侧栏抽屉、右栏浮层）。
- [ ] 侧栏：280 默认、264–420 可拖、收起 56 图标轨、<1024 自动收、刷新保留。
- [ ] 右栏：320 默认、300–360 可拖、<1068 先缩后收、开关在会话头部、内容独立滚动。
- [ ] composer：卡片视觉、控制行单行不换行、模型位 ≤360 退化、粗指针字号 16、Enter/Shift+Enter/停止/自增高。
- [ ] 设置：824×800、212 nav、所有现有字段功能不变、Esc 关闭、焦点陷阱。
- [ ] 对话流：过程折叠三模式、轮页脚（用量/复制/fork）、system/compaction 行不回归。
- [ ] 无回归：审批/提问/确认弹窗、定时任务、插件开关、用量摘要、窗口按钮、拖拽、双击最大化、搜索、改名、删除、**顶栏主题切换**。
- [ ] 性能：拖动侧栏/右栏 60fps（宽度仅走 CSS 变量与 grid 列）。
- [ ] `cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --check` 全绿（桌面 UI 无 Rust 改动也应过）。

## 8. 不做 / 延后

- dockkit 分裂树、浮窗、标签页拖拽（DSH 内部引擎，DeepRusting 不需要）。
- 队列 dock / steering 中途引导（单轮模型没有排队消息；要做得先改运行时语义）。
- 多窗口、浏览器式标签页。
- i18n（当前全中文硬编码；对齐 DSH 的双语超出本文范围）。
- 账户、夜间更新、产品埋点、轨迹视图、引用预览、图片灯箱、快捷键速查面板。
- 消息操作菜单全量（复制/引用/重试等）；轮页脚只做用量 + 复制 + fork。

## 9. 风险与开放问题

1. **CSS 大改回归**：`app.css` 3000+ 行，三栏化会动布局主干。对策：每任务独立提交 + 每提交跑一次冒烟清单（§7 的无回归项），不一次性重写。
2. **检查器从覆盖改占用列**：正文列宽变化，`scroll` 的 1080 特例（`app.css:3451-3455`）要删，需重新核对 `flow` 的 max-width 与 WorkspaceDiffCard 的浮动定位。
3. **状态栏信息迁移**：用户可能习惯底部数字。对策：会话面板"环境"里保留全部数值，并在会话头部显示运行状态点。
4. **DSH 版式会漂移**：本文依据 0.3.0-rc.1 的 asar 抽取（2026-12-13）。当作"参考基线"，不逐像素复刻；尺寸以 §5 为准。
5. **Tauri 窗口行为**：T2 只改渲染层，`windowStartDrag`/`windowControl` 等命令与事件保持不变；窗口 chrome 的 CSS 标记（`data-windows-titlebar`）需与 `lib.rs` 现有窗口状态同步，避免拖拽区覆盖按钮。
6. **已拍板（2026-12-13）**：①"日志即事实 · append-only · 单写者"文案移到检查器"环境"分区，不删除；②设置里**不新增**"外观/字号/字体"分区，保留现有暗色切换即可；③顶栏**主题切换按钮保留原位**，只把模型 chip 与状态 chip 迁到 composer 控制行与会话头部。

## 10. 证据来源

- DSH 客户端包：`D:\dshworkspace\dsh-extract\node_modules\@deepseek-ai\dsh-client-ui-{layout,sidebar,session-panel,settings-general,conversation,chat,approval,dockkit}/README.zh.md`（2026-12-13 从 `D:\deepseekharness\resources\app.asar` 抽取）。
- DSH 运行实例：Web GUI `http://127.0.0.1:49385`（本机返回 401，未能直接截图，尺寸以 README 为准）。
- DeepRusting 现状：`apps/desktop/ui/src/`（行号见 §3）、`apps/desktop/src/{lib,commands,state}.rs`、`apps/desktop/tauri.conf.json`。
- 前置文档：[DESKTOP-PERMISSIONS.md](./DESKTOP-PERMISSIONS.md)（权限 chip 的来源）、[DESKTOP-SESSION-PRESET.md](./DESKTOP-SESSION-PRESET.md)（新建会话弹窗里的预设选择）。

## 11. 附录：T1 实现规格（三栏壳与宽度）

> 只描述 T1（三栏壳 + 收起轨道 + 右栏停靠列 + 宽度持久化 + 响应式）。T0 的 tokens、T3 的侧栏内容、T7/T8 的组件重排不在本附录；但 T1 交付后这些任务都应在新的三列骨架上做，避免二次返工。

### 11.1 目标产物

- `.app` 从 `--sb-w + 1fr` 两列改为三列：侧栏 / 主列 / 右栏，右栏列宽可 0（关闭）。
- 侧栏收起宽度从 `0px` 改为 `56px` 图标轨道（内容裁剪由 T3 完善，T1 只需不溢出）。
- 右栏从"覆盖式 `padding-right: 316px`"改为 grid 第三列，宽度 300–360（默认 320）。
- 两处宽度均可用拖动柄调整、可用键盘调整，刷新后保留。
- 响应式：<1024 自动收起侧栏，<768 侧栏抽屉，<900 自动关闭右栏。
- page-head 的"日志即事实 · append-only · 单写者"文案迁入检查器"环境"分区（已拍板）。

### 11.2 CSS 变量与结构

`styles/tokens.css` 新增（值与 §5 一致）：

```css
:root {
  --dr-rail-w: 56px;
  --dr-sidebar-min: 264px;
  --dr-sidebar-max: 420px;
  --dr-panel-w: 320px;
  --dr-panel-min: 300px;
  --dr-panel-max: 360px;
}
```

`styles/app.css` 外壳段（替换现有 `:9-26`）：

```css
.app {
  --sb-w: var(--dr-sidebar-w);
  --pn-w: var(--dr-panel-w);
  display: grid;
  grid-template-columns: var(--sb-w) minmax(0, 1fr) var(--pn-w);
  transition: grid-template-columns var(--dr-dur) var(--dr-ease);
}
.app[data-collapsed='true'] { --sb-w: var(--dr-rail-w); }
.app[data-inspector-visible='false'] { --pn-w: 0px; }
.app.dragging { transition: none; user-select: none; cursor: col-resize; }
```

- 删除 `app.css:3440-3455` 的 `padding-right: 316px` 与 `max-width:1080px` 两条规则；`.flow { width:auto; box-sizing:border-box }` 可保留。
- `.inspector` 改为 `width: 100%; min-width: 0;`，宽度由 grid 列控制；`[data-open='false']` 的淡出逻辑删除（显隐改由 `data-inspector-visible` + 列宽 0 控制）。
- 侧栏收起时用 `aria-hidden` + `visibility: hidden` 裁剪内容（现有做法保留），但 56px 轨道内侧栏容器本身要 `overflow: hidden` 且不参与列宽动画的内容重排。

### 11.3 状态与持久化

`App.tsx` 现状相关状态：`inspectorOpen`/`inspectorVisible`、`collapsed`；新增 `sidebarW`、`panelW` 用 `useState` 并初始化为读取函数：

```ts
const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));
const readW = (key: string, def: number, lo: number, hi: number) => {
  const raw = Number(localStorage.getItem(key));
  return Number.isFinite(raw) && raw > 0 ? clamp(raw, lo, hi) : def;
};
const [sidebarW, setSidebarW] = useState(() => readW('dr.sidebar.w', 280, 264, 420));
const [panelW, setPanelW] = useState(() => readW('dr.panel.w', 320, 300, 360));
```

- 写入：拖动结束（pointerup）写 `dr.sidebar.w` / `dr.panel.w`；不逐帧写。
- 收起侧栏时**丢弃侧栏宽度**（再次展开回 280，对齐 DSH 行为）：`toggleSidebar` 里 `setSidebarW(280)`。
- 右栏首次打开按视口 45% 计算后钳制：`clamp(Math.round(innerWidth * 0.45), 300, 360)`；之后保留像素偏好。
- 侧栏宽度只经内联样式写到 `.app`：`style={{ '--dr-sidebar-w': sidebarW + 'px', '--dr-panel-w': panelW + 'px' }}`（React 需要 `as CSSProperties` 断言）。

### 11.4 拖动柄

新增组件 `components/ResizeHandle.tsx`（约 70 行），渲染在 `.app` 内、主列左缘与右栏左缘：

```tsx
export function ResizeHandle(props: {
  side: 'sidebar' | 'panel';
  value: number;
  min: number; max: number;
  onChange(v: number): void;
  onCommit(v: number): void;
}) { /* div role="separator" aria-orientation="vertical" tabIndex={0} */ }
```

- 指针：`pointerdown` → `setPointerCapture`，`.app` 加 `dragging` 类；`pointermove` 按 `event.clientX` 相对起点换算并 clamp；`pointerup` → 移除类并 `onCommit`。
- 键盘：`ArrowLeft/ArrowRight` 每次 ±8px，`Home` 到 min，`End` 到 max，`onCommit` 在 keyup 时写盘。
- 几何：6px 宽热区，`position:absolute; top:0; bottom:0`；侧栏柄贴 `main` 左缘（`left:0`），右栏柄贴 `inspector` 左缘（`left:0`）。视觉只在 hover/focus/dragging 时显示 1px 高亮线。
- 拖动期间禁用 grid 过渡（`.app.dragging { transition: none }`），松手恢复。
- 无障碍：`role="separator"`、`aria-valuenow`、`aria-valuemin/max`、`aria-label="调整侧栏宽度"`；屏幕阅读器不需要额外 live region。

### 11.5 响应式

| 断点 | 行为 | 实现 |
| --- | --- | --- |
| `< 1024px` | 自动收起侧栏；窗口回到 ≥1024 时恢复用户手动状态 | `matchMedia('(max-width:1023px)')` change 监听；分离 `userCollapsed` 与 `autoCollapsed`，生效值 `collapsed = userCollapsed \|\| autoCollapsed`；自动收不写 `dr.collapsed` |
| `< 768px` | 侧栏变抽屉：固定定位 280px、左侧滑入、遮罩、`Esc`/点遮罩关闭；不占列宽 | `.app[data-narrow] .sidebar { position:fixed; inset:0 auto 0 0; width:280px; z-index:40; transform:translateX(-100%); }` + `.app[data-drawer-open] .sidebar { transform:none }` + `.drawer-backdrop`；选会话/新建后关闭 |
| `< 1068px` | 右栏打开时宽度钳到 300px | CSS `@media (max-width:1067px){ .app { --pn-w: 300px; } }`（仅当可见列） |
| `< 900px` | 右栏自动关闭（不写偏好；回到 ≥900 恢复上次 `inspectorOpen`） | 同上 matchMedia 监听，`inspectorOpen` 与 `panelVisible` 分离 |

窄屏下 `scroll` 不再需要任何 `padding-right`，正文始终占主列全宽。

### 11.6 文案迁移

- `page-head` 删除 `日志即事实 · append-only · 单写者` 那行 `p.session-meta`（`App.tsx`）里对应的 `span`；CWD 保留。
- `Inspector.tsx` "环境"小节新增一行等宽灰色文本，内容原文照搬；样式复用现有 `inspector` 行样式（T0 统一后可用 tokens）。

### 11.7 提交拆分

1. `feat(desktop): 三栏壳与可调列宽` — tokens 变量、grid 三列、拖动柄、持久化、文案迁移（T1a）。
2. `feat(desktop): 窄窗响应式` — <1024 自动收、<768 抽屉、<1068/900 右栏规则（T1b）。
3. `style(desktop): 清理覆盖式检查器残留` — 删 `padding-right`/1080 规则、`.inspector` 宽度（T1c）。

每个提交单独通过 `cargo fmt/clippy/test`（无 Rust 改动也跑）与 §7 冒烟；T1 全部完成后再开 T3。

### 11.8 T1 验收清单

- [ ] 1280 宽：侧栏 280 / 主列自适应 / 右栏 320；三列都有 1px 分隔线。
- [ ] 拖动侧栏柄 264↔420、右栏柄 300↔360，实时跟手、松手后刷新仍保持。
- [ ] 侧栏收起为 56px 轨道，主列右移；再次展开回 280；`aria-hidden` 生效。
- [ ] 右栏关闭时列宽 0，正文无右侧留白；打开时列宽 320，正文不重叠、不覆盖。
- [ ] 1024→900 缩窗：侧栏自动收起再展开；<768 侧栏变抽屉，Esc/遮罩可关闭。
- [ ] 右栏打开时缩窗到 1067 宽 → 300px；缩到 899 → 右栏隐藏，回到 ≥900 恢复。
- [ ] 键盘：Tab 到分隔条，←/→ 调整 8px，Home/End 到边界。
- [ ] page-head 只剩标题 + CWD；检查器"环境"能看到架构宣言。
- [ ] 无回归：审批/提问/定时/插件/用量/搜索/改名/删除/窗口按钮/拖拽/双击最大化/主题切换。

### 11.9 已知坑

- `app.css` 末尾 `3440-3455` 的两条 `data-inspector-visible` 规则必须删干净，否则三列下正文会二次内缩。
- 现有 `.app[data-collapsed='true'] .sidebar` 与抽屉样式会冲突：抽屉用 `position: fixed`，收起轨道用 grid 列 0→56，需用互斥的 `data-narrow` 属性区分。
- React 内联 CSS 变量需要 `style={{ '--dr-sidebar-w': ... } as CSSProperties}`；不要用 `setProperty` 写在 documentElement 上，否则多窗口/多实例会串。
- `Topbar` 的拖拽区覆盖窗口顶部；分隔条只出现在主列与右栏的纵向边界，不与 `windowStartDrag` 冲突，但 `pointerdown` 要 `stopPropagation`。
- 窗口最大化时 `.app` 圆角归 0 的规则保留；三列不影响该规则。

## 12. 附录：设置项去留清单（T7 规格）

> 依据：DSH 设置外壳（824×800 模态 + 212px 导航；`dsh-client-ui-settings-general` README）与 DeepRusting 现有 `SettingsDialog.tsx`（741 行，单页表单）。目标结构：**左侧导航 + 右侧分页**，页面为「通用 / 模型 / 会话偏好 / 数据与扩展 / 插件」；通知、更新、账户在无贡献方前不显示（对齐 DSH 空分组隐藏行为）。

### 12.1 现在有什么（SettingsDialog.tsx 全部字段）

| 字段 | 位置 | 性质 |
| --- | --- | --- |
| 数据目录 | `settings-list` 只读行 | 信息，非设置 |
| API 地址 / 模型 / API Key | 模型字段 | 模型 |
| 系统提示 | 模型字段 | 模型/会话 |
| 执行命令前需要确认 | 开关 | 权限（旧模型） |
| 文件与命令权限 | 3 档 select | 权限 |
| 异步委派 / 计划模式 / 自动起标题 | 开关 | 会话行为 |
| 上下文压缩（阈值/保留条数/最少条数） | 三输入 | 上下文 |
| 定时任务（SchedulePanel） | 内嵌面板 | 独立功能入口 |
| 预设插件（plugin-list） | 内嵌面板 | 独立功能入口 |
| 主题（深/浅） | 底部 segmented | 外观 |
| 取消 / 保存 | 底部操作 | 交互 |
| 累计用量 | 底部面板 | 数据 |
| mock / tauri 提示 | 底部小字 | 信息 |

### 12.2 删掉（3 项，全部有替代去处）

| 项 | 结论 | 前置条件 | 去处 |
| --- | --- | --- | --- |
| 数据目录只读行 | 删 | 无 | 「数据与扩展」页只读行 + 「打开目录」按钮（可选） |
| 主题 segmented | 删（不删功能） | 无 | 「通用」页"外观"分组；顶栏主题按钮保留（已拍板） |
| 定时任务面板 | 删 | **先**有顶栏时钟 popover（T6）承接创建/开关/删除；中间态不得丢失功能 | 顶栏时钟按钮 popover（T6） |

### 12.3 合并/删除（1 项，语义吸收）

| 项 | 结论 | 说明 |
| --- | --- | --- |
| 执行命令前需要确认 | 删 | 语义由"会话默认权限"4 档吸收（只读 / 工作区可写 / 扩展可写 / 完全访问+免确认）；「风险设置」文档的"高级"分组里可留隐藏开关，默认不出现 |

### 12.4 移动（8 项）

| 项 | 现位置 | 新位置 |
| --- | --- | --- |
| API 地址、模型、API Key、系统提示 | 模型字段 | 「模型」页（系统提示放页底"高级"子区） |
| 上下文压缩三输入 | 模型字段 | 「模型」页（"上下文"分组） |
| 文件与命令权限 | 权限 select | 「会话偏好」页"会话默认权限"4 档（见 DESKTOP-PERMISSIONS.md） |
| 异步委派、计划模式、自动起标题 | 开关 | 「会话偏好」页"会话行为"分组 |
| 预设插件 | 内嵌面板 | 「插件」页（保留"新建会话选择预设"时按会话预设读写的语义） |
| 累计用量 | 底部面板 | 「数据与扩展」页（用量 + 每日明细） |
| 版本号 / mock 提示 | 侧栏 + 底部小字 | 「通用」页底部（侧栏版本保留不冲突） |
| 数据目录 | 只读行 | 「数据与扩展」页只读行 |

### 12.5 交互模型（对齐 DSH）

- **行级即时保存**：DSH 每个设置行保存即生效，没有底部"保存"按钮。T7 改为：开关/select/输入在变更时写 `settings_set`（输入框失焦/回车提交），失败时行内红字重试；删除底部 `取消 / 保存` 行。
- 模型凭据（API Key）例外：沿用"已配置，留空保持不变"语义，失焦提交。
- `Mod+,`（桌面）打开设置、`Esc` 关闭；打开时焦点落在当前页导航项（T7 验收）。
- 面板 824×800、导航 212px、内容区独立滚动、最后一项底部自动分割线（T0 tokens 统一后实现）。

### 12.6 顺序与验收

1. T0（tokens）→ T6b（定时顶栏入口）→ T7（设置重构）。
2. T7 提交拆两个：`refactor(desktop): 设置拆页与行级保存`（结构 + 保存模型）与 `feat(desktop): 设置页去留清单落地`（删除/合并/移动，含迁移旧值测试）。
3. 验收：五个页面逐个字段可达；旧 `Settings` 字段全部仍可读写（Rust 侧不改，UI 重排）；定时任务在设置页不可见、顶栏可用；主题唯一入口在顶栏 + 通用页外观；`cargo test` 与 UI build 通过。

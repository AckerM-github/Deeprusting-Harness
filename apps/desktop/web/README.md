# DeepRusting 桌面端前端（零构建）

纯静态前端：没有 npm、没有打包器、没有 CDN、没有网络请求。直接用浏览器打开
`index.html` 就能跑，放进 Tauri 里也跑同一套代码。

## 预览

```powershell
# 直接双击，或用 Edge/Chrome 打开
start D:\Code\deeprusting\apps\desktop\web\index.html

# 有对话内容的状态（mock 直接选中历史会话）
start "file:///D:/Code/deeprusting/apps/desktop/web/index.html?mock=chat"
```

- 默认打开（无参数）：进入“新会话”草稿态，展示空状态 hero（mock 列表里没有空会话，`newSession()` 会造草稿）。
- `?mock=chat`：mock 直接选中那个带 3 轮历史的会话（含工具调用、压缩提示、用量）。
- 浏览器里没有 `window.__TAURI__`，所以自动走 mock bridge；在 Tauri 窗口里自动走真实 IPC。
  页面代码里没有任何 `if (window.__TAURI__)` 分支，差异全部封在 `js/bridge.js` 的两个实现里。
- 想试流式输出：随便发一句话，mock 按 20–40ms 的节奏吐 `text_delta`，中途插一次工具调用，最后补用量与
  “上下文已压缩”。发一条含“失败”或“error”的消息可以看错误条与失败卡片。

## mock 与真实模式的差别

| | mock（`file://`） | 真实（Tauri） |
|---|---|---|
| 会话来源 | 内存里 2 个会话（1 个空、1 个 3 轮历史），列表只列有消息的那个 | `session_list` / `session_load` |
| 流式事件 | 定时器伪造的 Channel 事件 | Rust 侧 `Channel` 真实推送 |
| 持久化 | 无，刷新即重置 | 由 Rust 侧落盘 |
| 设置 | 假数据（`apiKeySet` 之类） | `settings_get` 返回真实配置 |
| 删除/更多 | 只有视觉占位 toast | 契约里暂无删除命令，同样只做视觉 |

`newSession()` 在两种模式下都返回本地草稿（`draft-<timestamp>`），因为命令契约里没有
`session_create`；第一次 `turn_submit` 之后用返回的 `sessionId` 接管（`session/adopt`）。

## IPC 契约摘要

全部通过 `window.__TAURI__.core.invoke` 与 `window.__TAURI__.core.Channel`（`withGlobalTauri: true`）。

| 命令 | 入参 | 返回 |
|---|---|---|
| `settings_get` | — | `{ dataDir, baseUrl, model, apiKeySet }` |
| `session_list` | — | `[{ id, title, createdAt, messageCount, lastSeq }]` |
| `session_load` | `{ sessionId }` | `{ id, title, cwd, createdAt, lastSeq, messages }` |
| `turn_submit` | `{ sessionId, prompt, onEvent: Channel }` | `{ sessionId, runId, status, finalText }` |
| `turn_abort` | — | 无（中断进行中的 turn） |

`UiMessage`：`{ role, text, reasoning?, toolCalls?, toolCallId?, isError?, createdAt }`，
role 取 `user / assistant / tool / system / developer`，`toolCalls[].arguments` 是**原始 JSON 字符串**。

Channel 事件按 `type` 分发：`turn_started`、`text_delta`、`reasoning_delta`、
`assistant_message`、`tool_call_started`、`tool_finished`、`usage`、`compacted`、
`turn_finished`（`reason.kind` = `completed | aborted | error | max_steps | max_tokens | blocked`）、
`error`。**未知 `type` 一律忽略**（`state.js` 的 reducer 返回原 state）。

## 文件

| 文件 | 职责 |
|---|---|
| `index.html` | 结构、内联 SVG sprite、样式与脚本加载顺序（普通 `<script defer>`） |
| `styles/tokens.css` | 从 DSH `design-platform.css` 原样复制的语义 token（light/dark 两套） |
| `styles/base.css` | reset、排版、字体栈、滚动条、focus ring、本地补的 radius/elevation/时长 |
| `styles/app.css` | 全部布局与组件样式（只用 token 与 `calc()`，无魔法色值） |
| `js/bridge.js` | 统一 bridge 接口：Tauri 真实 IPC + mock 两套实现 |
| `js/markdown.js` | 约 200 行安全 markdown 渲染（先转义再拼标签）+ 极简高亮 |
| `js/state.js` | 状态树与 reducer（会话、消息块、run/segment、错误条、折叠、主题） |
| `js/render.js` | DOM 渲染与增量更新（消息流、工具卡片、侧栏、顶栏、输入区） |
| `js/app.js` | 装配、事件委托、键盘快捷键、主题与折叠持久化 |

## 快捷键

`Enter` 发送、`Shift+Enter` 换行、`Ctrl/Cmd+K` 新会话、`Ctrl/Cmd+B` 折叠侧栏、
`Esc` 停止运行中的 turn（设置弹窗打开时由 `<dialog>` 自己处理）。

主题与侧栏折叠存在 `localStorage`（`dr.theme` / `dr.collapsed`）。深色为默认：
`<body data-ds-dark-theme>`，切浅色时移除该属性，token 层自动换另一套值。

## 约束自查

- 颜色全部走 `--dsw-*` / `--dr-*` token，`styles/app.css` 中无 `#hex` 字面量。
- 无 `node_modules`、无外链 `<link>` / `<script src>`、无字体文件，全部系统字体栈。
- 非 ES module：全部挂 `window.DR`，普通 `defer` 按顺序加载，`file://` 下不会被 CORS 拦。
- 动效（消息淡入、工具卡片展开、呼吸光标）全部包在 `prefers-reduced-motion` 的关闭分支里。

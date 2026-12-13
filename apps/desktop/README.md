# DeepRusting 桌面端（Tauri v2）

窗口是 Tauri 壳，界面是 `ui/` 里的 React 前端（Vite 8 + React 19 + TypeScript，
构建产物在 `ui/dist`）。本目录是**独立的 Cargo workspace**（自带 `Cargo.toml`、
`Cargo.lock`、`target/`），所有命令都要在 `apps/desktop` 里执行；在仓库根跑
`cargo build -p drust-desktop` 找不到这个包。

## 构建与运行

```powershell
cd apps/desktop/ui
npm install            # node_modules 不入库，首次或依赖变更后执行
npm run build          # tsc -b && vite build -> ui/dist

cd ..
cargo build            # target/debug/drust-desktop.exe
cargo clippy --offline --all-targets -- -D warnings
```

`tauri.conf.json` 的 `frontendDist` 指向 **`ui/dist`**，而 Tauri 在**编译期**把它嵌进 exe：
只改 `ui/src/**` 不会改变窗口。正确顺序是 `npm run build` → `cargo build`；如果二进制没
重新链接，`touch src/lib.rs` 或 `cargo clean -p drust-desktop`。Windows 上要先关掉正在
运行的 `drust-desktop.exe`，否则链接器报 `failed to remove file ...`。

前端开发可以用 `npm run dev`（Vite 5273 端口）与 `npm run typecheck`；浏览器里走的是
同一套 mock bridge。字体是构建时拷贝的子集，换字体后跑 `npm run fonts`。

## 数据与设置

数据目录：设了 `DRUST_HOME` 就用它，否则用 `drust_session` 的平台默认值。设置文件是
`<data_dir>/settings.json`，窗口里的设置弹窗直接编辑它。

`DRUST_BASE_URL` / `DRUST_MODEL` / `DRUST_API_KEY` 优先于设置文件：`settings_get` 回的是
**本轮实际生效的值**，来自环境的那几行带「环境变量」标记；在弹窗里保存不会覆盖环境。

## Tauri 命令（共 26 个，均返回 `Result<_, String>`）

| 分组 | 命令 |
|---|---|
| 设置 | `settings_get` / `settings_set` |
| 会话 | `session_list` / `session_load` / `session_delete` / `session_rename` |
| 回合 | `turn_submit`（经 `Channel` 流式回推）/ `turn_abort` / `turn_status` / `turn_running`（多会话运行中列表） |
| 交互 | `approval_decide` / `question_answer` |
| 查询 | `usage_summary` / `session_search` / `workspace_diff`（点开工作区改动时按需取补丁） |
| 计划任务 | `schedule_list` / `schedule_create` / `schedule_toggle` / `schedule_delete` / `schedule_update` / `schedule_cancel` |
| 插件 | `plugins_get` / `plugins_set`（读预设清单、写用户层 `plugins.toml`） |
| 窗口 | `window_control` / `window_is_maximized` / `window_start_drag` |

## 窗口与外观

窗口无边框且透明（`decorations: false`、`transparent: true`、`theme: "Dark"`、
`backgroundColor: "#07080A"`）。页面自己画 12 px 圆角外壳和 1 px 描边，所以四角能看到
桌面；最大化时 `html.window-maximized` 去掉圆角。拖动靠顶栏的
`data-tauri-drag-region` 与 `window_start_drag`，双击顶栏空白处切换最大化，最小化/最大化/
关闭按钮是 HTML 画的，调 `window_control` / `window_is_maximized`。

视觉沿用 SglyBot：单色深底（`#0a0b0d` 加 `surface-1/2/3` 三级）、1 px 低对比描边、
204 px 侧栏（10 px 大写 `WORKSPACE` 小标签）、48 px 顶栏、30 px 状态栏。
`ui/src/styles/tokens.css` 是一套自洽的 `--dr-*` 变量，浅色模式只是换值。

字体只有一套阶梯：`ui/src/styles/fonts.css` 打包 **Inter Variable** 与
**JetBrains Mono Variable** 的 latin 子集（`npm run fonts` 从 `@fontsource-variable` 抽出，
约 90 KB，而不是全子集的 700 KB）。因为是 latin-only，中文落到系统自带的
**Noto Sans SC**，它排在 `Microsoft YaHei UI` **前面**——否则 YaHei 连拉丁文和数字也一起接管，
数字会显得不齐。`base.css` 定义阶梯（`--dr-fs-micro` 9.5 → `--dr-fs-display` 19，
外加 `--dr-ws-caps` / `--dr-ws-tight`），`app.css` 里每个 `font-size` 都引用它；
所有数字用 `tabular-nums`，状态栏与检查器的计数才对得齐。

`icons/` 放单线图标：`mark.svg` 是应用内 20 px 标志（右上 26° 缺口 + 左下到右上一条斜线），
`icon.svg` / `icon.png`（1024²）/ 多尺寸 PNG / 7 帧 `icon.ico` 是桌面图标。
改几何后跑 `python icons/build-icons.py` 一次生成全部产物。

## 审批与提问

「执行命令前需要确认」默认开：循环用 `ApprovalPolicy::Ask` 加 `TauriApprover`。声明了
`requires_approval` 的工具（目前是 `shell`）会发 `approval-requested`，弹窗经
`approval_decide` 回答。按 Esc、超时（300 s）、前端丢失都算**拒绝**——fail-closed。
这要求 `capabilities/default.json` 里有 `core:event:default`，否则 webview 收不到事件。

模型调用 `ask_user_question` 时弹问题框（选项按钮 + 自由输入），经 `question_answer` 回答；
没有界面时同样按 fail-closed 处理（跳过或拒绝，不会假装答过）。

## 转录区

对话按**轮**分组（`ui/src/components/transcript/{Flow,Turn,Step}.tsx`）。`Flow` 在每条 user
消息处切轮，第一条 user 之前的内容作为前言渲染。每轮头部 `.turn-head` 显示状态
（`正在处理` / `已中止` / `已处理 N 步`）、工具调用数、耗时与 token；点一下折叠整轮
（`.turn-body` 高度归零、箭头转 -90°）。默认展开——e2e 靠 `#flow.innerText` 变长判断
回合结束，自动折叠会破坏这个约定。

轮内每个块是一步：`<li class="step">` 左侧带编号轨道。助手步依次渲染思考（默认折叠、带
耗时）→ 工具卡（单次直接展示，两次以上合成 `工具调用 ×N`）→ markdown → 用量小条；
独立的 tool/system/compaction 块各占一步；失败的工具步编号标红（`data-step-state="warn"`）。

检查器可见时为它留出沟槽：`.app[data-inspector-visible='true'] .scroll { padding-right: 316px }`
配 `.flow { width: auto; box-sizing: border-box }`；第二条不能省——`.flow` 是 content-box 且
`width: 100%`，只加 padding 会整块滑到浮动卡片下面。

## 检查器

对话右侧的浮动卡片（`#inspector`，300 px，`position: absolute`，不挤压转录区）。顶栏按钮
或 **Ctrl+J** 开关，选择记在 `localStorage["dr.inspector"]`。

它**有内容才出现**（`open && (hasEnv || hasSession || hasSubagents || hasFiles || hasJobs)`），
五节都是可折叠行（`<button class="inspector-heading">`，带箭头、右对齐值、计数徽标），默认全展开：

* **环境** — 标题右侧是工作目录（点击复制）；正文有模型、接口、数据目录、执行模式
  （审批开着时显示 `shell 调用需确认`）、界面（`Tauri` / `Mock`）。
* **会话** — 回合状态、会话 id、消息数、工具调用数、上一轮上下文用量（`输入 … · 输出 …`，
  未知时 `—`）、待办进度。
* **子智能体** — `projections.tasks` 每条一行（标题、短会话 id、`运行中`/`已完成`/`失败`/`已取消`，
  外加 handoff 说明与结果）；徽标是本轮委派数量。点一行打开那个子会话——子会话不进侧栏，
  这里是回到委派树的唯一入口。
* **工作区改动** — `projections.workspace`：文件数、逐文件状态（新增/修改/删除/重命名/未跟踪）
  与增删行，底部合计。
* **后台任务** — 正在运行的工具（转圈、实时耗时）与最近四条已完成的调用（`完成` / `失败 N ms`）。

面板高度留出顶栏、状态栏与输入区（`max-height: calc(100% - topbar - statusbar - 140px)`），
内容自己滚动。前四节来自与转录区相同的内存块，不额外发 IPC；点值即复制。

## 输入区上方的任务面板

输入框上方只有一个紧凑面板（`#taskPanel`），只带两样东西：

* **待办** — `todos` 投影，一行一条，三态标记（`completed` / `in_progress` / `pending`）
  加 `完成数/总数`。
* **目标** — 日志里有 `goal` 时展示目标文本与 `进行中 · 第 N 轮`（或 `已暂停` / `受阻` / `已完成`）。

交付物与子智能体刻意放在检查器里，输入区保持成一个输入框而不是仪表盘。两者都空时面板隐藏。

## 设置弹窗

API 地址、模型、系统提示、API Key（只显示「已配置/未配置」，不回填明文）、文件与命令权限
（只读 / 工作区可写 / 完全访问）、执行命令前是否确认、异步委派、计划模式、自动起标题、
上下文压缩三个阈值（阈值 0 = 关闭）、计划任务面板，以及累计用量（模型不在价目表内时提示
「其中 N 次运行未计价，成本按 0 计」）。

最底下一节是**预设插件**：`plugins_get` 返回合并后的每一行（id、plugin、工具/运行时、是否必选、
当前配置、JSON Schema）与一次装配的 applied/skipped/failed；工具行按 schema 渲染布尔/数字/文本/
枚举/数组字段，没有 schema 的行退到 JSON 文本框。保存只把改过的行写成用户层补丁，内置预设不动，
下一轮对话才生效。刻意不提供「立刻重载」按钮：装配是整轮的，热替换会让依赖方拿到旧 `Arc`。

计划任务存在 `<data>/schedules.json`（原子写），ticker 每 30 秒检查；到点用
`origin=schedule` 开新会话后台跑，并向该会话追加 `schedule.fired`。窗口关闭即停，停机期间
错过多次只补跑一次（记录里的 `missed` 说明少跑了几次）。

## 不开 Tauri 的页面

`ui/dist` 是普通静态页（`base: "./"`），可以直接 `file://` 打开。此时 bridge 落到内存 mock：
用 `file:///.../apps/desktop/ui/dist/index.html?mock=chat` 能直接看一段示例对话。mock 实现了
bridge 暴露的全部命令，停止、设置、重命名/删除、用量、搜索离线都能点。

mock 分支不只有 tsc：`mock-e2e.mjs` 用 Edge headless + CDP 真开一遍页面（`?mock=chat`），
发一轮、开设置、读插件页/计划任务面板，断言没有 JS 错误并截图。

```powershell
cd apps/desktop/ui; npm run preview -- --port 5181 --strictPort   # 另一个窗口
cd apps/desktop; node mock-e2e.mjs                                 # 退出码 0 才算过
```

纯函数有单元测试（vitest）：投影解析、markdown 边界、切轮规则，`cd apps/desktop/ui && npm test`。

## 本地假 provider

`fake-provider.mjs` 是不带依赖的 OpenAI 兼容 SSE 服务，没有真端点时给 e2e 用：

```powershell
node fake-provider.mjs --port 8123 --delay-ms 800 --tools
```

* `--delay-ms` 拉开流式帧间隔，方便测「跑到一半按停止」。
* `--tools` 第一轮回一个 `list_dir` 工具调用，后续（最后一条消息是 `role: "tool"`）回文本；
  提示词决定用哪个工具：含「任务清单/todo」回 `todo_write`（三条待办），含「审批/命令/shell」
  回 `shell`（触发审批），含「团队/team」回 `team`（两个子任务），含「问题/question」回
  `ask_user_question`，其余回 `list_dir`。每个子任务有自己的子会话，父轮为每个写
  `task.state` / `task.handoff` / `task.handoff.result`。
* 取消是每 `CANCEL_POLL`（100 ms）轮询出来的：provider 卡住也能停，已到达的文本照样落盘
  （`finish_reason = "aborted"`）。
* `GET /v1/models` 回一个 `fake-chat`，方便探活。

把应用指过去：写 `<data_dir>/settings.json`（UTF-8 **不要 BOM**；PowerShell 5.1 的
`Set-Content -Encoding utf8` 会加 BOM，应用会忽略该文件）：

```json
{"baseUrl":"http://127.0.0.1:8123/v1","model":"fake-chat"}
```

## 用 CDP 做端到端检查

合成键鼠打不进 WebView2，所以 `e2e.mjs` 用 Chrome DevTools Protocol 直接驱动真实 DOM：

```powershell
# 1. 假 provider（单独开一个窗口）
node fake-provider.mjs --port 8123 --delay-ms 800 --tools

# 2. 一次性数据目录（UTF-8，无 BOM）
$dir = "$PWD\.e2e-data"
New-Item -ItemType Directory -Force $dir | Out-Null
[System.IO.File]::WriteAllText("$dir\settings.json",
  '{"baseUrl":"http://127.0.0.1:8123/v1","model":"fake-chat"}',
  (New-Object System.Text.UTF8Encoding($false)))

# 3. 带 CDP 启动应用
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = '--remote-debugging-port=9222'
$env:DRUST_HOME = $dir
Start-Process target\debug\drust-desktop.exe -RedirectStandardError app-e2e.log

# 4. 跑全部场景（截图写到 ./shots）
node e2e.mjs
node e2e.mjs --scenario normal,abort --out D:/tmp/shots
```

默认十三个场景：`normal`、`approval`、`abort`、`rename`、`search`、`settings`、`usage`、`tasks`、
`team`、`question`、`workspace`、`delete`、`parallel`。几条值得知道的断言：

* `approval` 等到 `#approvalDialog.open`（`shell` 调用）截图，然后**拒绝**，要求本轮仍然正常结束且
  拒绝记录落盘。
* `abort` 发出提示词约 800 ms 后点 `#stopBtn`，要求界面离开运行态并显示「已停止」，再读会话文件
  要求 `run.finished` 是 `{"status":"cancelled","reason":{"kind":"aborted","by":"user"}}`；
  随后再发一轮，证明单轮槽位已释放。
* `settings` 在弹窗里改模型，通过 Tauri IPC `settings_get` 确认已生效，再还原。
* `search` 输入查询，等 `#searchResults .search-hit`，检查 `<mark>` 高亮并打开第一条。
* `delete` 先要求未知 id 报 `unknown session`、有写锁（`<id>.jsonl.lock`）时报
  `session is being written`，再从侧栏删除并确认弹窗，要求侧栏、对话区与磁盘文件都消失。
* `usage` 等设置弹窗里的累计用量块。
* `tasks` 用 `todo_write` 造出三条待办，打开 `#taskPanel[data-open="true"]`，要求三种状态都在。
* `team` 走真实 `team` 工具，要求检查器出现两个子智能体行，并点开其中一个子会话。
* `parallel` 点两次「新会话」，在第一个 turn 还在跑时提交第二个，要求检查器运行中列表同时出现两行、
  侧栏有运行脉冲，最后两个会话都落盘、状态点回到空闲。
* `workspace` 先开新会话（工作区快照的根是会话创建时的 cwd），让假 provider 调 `write_file`，
  再点开「工作区改动」里的未跟踪文件，要求 `git diff --no-index` 兜底的补丁渲染出来。

截图写到 `--out`（默认 `apps/desktop/shots`）：`e2e-normal.png`、`e2e-approval.png`、
`e2e-approval-deny.png`、`e2e-d1-abort.png`、`e2e-d3-rename.png`、`e2e-l3-search.png`、
`e2e-d2-settings.png`、`e2e-s4-usage.png`、`e2e-task-panel.png`、`e2e-team.png`、
`e2e-team-child.png`、`e2e-question.png` 等；`e2e-turns.png` 需手动折叠第一轮后另拍。
仓库里的 `shots/e2e-*.png` 就是用 release 二进制、按上面这批场景拍出来的。

另外三个参数：`--port`（CDP 端口，默认 9222）、`--prompt`、`--data-dir`（默认 `$env:DRUST_HOME`
或 `apps/desktop/.e2e-data`，用来读已落盘的事件日志）。

跑完清理：停掉 `drust-desktop` 与 provider，删掉 `.e2e-data` 与 `app-e2e.log`。

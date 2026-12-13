# DeepRusting 待办（backlog）

> 这里只记**还没做**和**做了一半**的事，以及为什么还没做。做完就删掉这一条，
> 历史留在会话日志、`ARCHITECTURE.md` 与 `docs/DSH-ALIGNMENT.md` 里。编号只是引用锚点，不表示顺序。
>
> 状态：`待做` / `占位`（有 UI 或接口但没有真实实现）/ `待定`（需要先拍板）。
>
> 与 DSH 的取舍结论（抄了什么、刻意不抄什么、两轮对齐记录）见
> [`docs/DSH-ALIGNMENT.md`](docs/DSH-ALIGNMENT.md)。

## 已清空的批次（留作索引，不再是待办）

| 批次 | 内容 | 实现说明 |
|---|---|---|
| D1–D4 / S1–S4 / L1–L3 | 停止本轮、设置可编辑、删除与重命名、压缩参数；标题事件、审批、presets、usage 汇总；子代理、MCP、搜索 | `ARCHITECTURE.md` §2.5–§2.20 |
| A1–A8 | edit_file、提问、稳定系统提示、工具结果剪枝、运行时插件化、持久 shell、异步委派、权限默认 | `docs/DSH-ALIGNMENT.md` §4.1 |
| B1–B10 | 多 provider、插件化收尾、插件契约、事件 veto、MCP 管理面、子代理进度、fork、web_fetch、工作区 diff、计划任务 | `docs/DSH-ALIGNMENT.md` §4.2 |
| m05412 四步 | 成本计价 + 子代理账本、非 Windows 沙箱 fail-closed、计划模式与目标轮、安装包与 CI | `ARCHITECTURE.md` §2.21–§2.24、`scripts/package.ps1`、`.github/workflows/ci.yml` |

## 运行时

### N2 中止发生在工具步时的观感 · 待做
用户在工具执行中按停止，日志会留一条未配对的 `tool.call`，fold 派生 `is_error = true` 的修复消息
（"tool result was never recorded…"），桌面端因此显示一张**红色失败**工具卡。语义正确，但用户的心智是
「我停了」而不是「工具坏了」。可在渲染层把 `source.kind == "repair"` 且原因为中止的卡片画成中性「已停止」，
不要改日志（日志不能撒谎）。

### N3 起标题的默认值 · 待定
`auto_title` 默认关（`HeadlessConfig`），桌面端在 `build_config` 里打开，所以桌面端每个新会话首次 run
会多一次模型调用。是否要在设置里给一个开关？标题只在首次 run 且日志无 `session.title` 时才起，
手工改名后不会被覆盖，这点已符合预期。

### N4 mock 分支没有 e2e · 待做
`file://?mock=chat` 的 mock bridge 实现了全部命令（设置保存、删除、重命名、用量、搜索），但只有
`npm run build`（tsc）验证过类型，没在浏览器里真跑过。Tauri 真 IPC 那条路径已由
`apps/desktop/e2e.mjs` 全量覆盖。

## 桌面（Tauri）

### N5 压缩参数不可编辑 · 待做
`build_config` 现在固定 `CompactionPolicy::default()`（阈值 6000、保留 6 条、至少 4 条）。CLI 有三个
flag，桌面端没有 UI。要在设置里加三个数字，还是保持固定默认，取决于用户是否真要调——先记着。

### N6 删除/重命名只在桌面端 · 待做
`session_delete` / `session_rename` 是 `apps/desktop/src/commands.rs` 里的 Tauri 命令，headless 层没有
对应函数，所以 CLI 没有 `drust delete` / `drust rename`。如果 CLI 也要，应把逻辑下沉到
`crates/drust-headless`（带锁检查与事件追加），桌面端只剩转发。

### P1 插件设置页 · 待做
`Kernel::plugin_schemas()` 已经能按执行顺序给出每个插件的 JSON Schema，但还没有消费者。
桌面设置里加一页「插件」，用 schema 渲染表单、显示 `BuildReport` 的 applied/skipped/failed，
改完写回 `<data>/plugins.toml` 并重建配置。

### P2 单插件热更 · 待定
`Kernel::dispose()` 是整内核粒度（一次 build 共用一个 Scope）。要做到只重载一个插件，需要 per-plugin
Scope 与「替换服务表里某一项」的语义；在真有插件需要热更之前先不做。

### P3 第二个存储后端 · 待定
`SessionStore` 是 trait（`FsSessionStore` 是唯一实现），但日志格式、锁、fork 都假设本地文件。
云形态要做的是租约 + 对象存储 + 跨设备同步，不是给现有 trait 加一个实现。

### P4 PTC 执行器 · 待定
`ToolExecutor` 是 seam，`NativeExecutor` 是唯一实现。PTC（只给模型一个 `run_code`）需要内嵌 JS 运行时
与新的审批/沙箱模型；没有真实 token 成本压力前不写第二个实现。

### P5 桌面 UI 没有单元测试 · 待做
`ui/src` 只有类型检查与端到端（CDP）覆盖，没有组件级测试。值得补的是纯函数：`projections.ts` 的
投影解析、`markdown` 的渲染边界、`transcript` 的切轮规则。需要先决定用 vitest 还是 node:test。

## 已定的技术债（不是待办，是纪律）

- `agent-core` 不许依赖 tauri / axum / clap；`ui/` 不许出现 Tailwind 类名。
- 日志是唯一事实：任何 UI 状态都必须是日志的纯函数投影，不许"另存一份"。
- 流式事件不是事实：进程崩了只留那条 `assistant.message`，重放不会再产生 delta。
- 合成键鼠打不进 WebView2，端到端只走 CDP（`apps/desktop/e2e.mjs`）。
- 取消是轮询出来的：provider 不出事件时也要能停（`CANCEL_POLL` = 100ms），但**已到达的文本要落盘**，空回复不写消息。
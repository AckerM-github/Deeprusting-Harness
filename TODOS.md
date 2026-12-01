# DeepRusting 待办（backlog）

> 这里只记**还没做**和**做了一半**的事，以及为什么还没做。做完就删掉这一条，
> 历史留在会话日志和 `ARCHITECTURE.md` 里。编号只是引用锚点，不表示顺序。
>
> 状态：`待做` / `占位`（有 UI 或接口但没有真实实现）/ `待定`（需要先拍板）

## 桌面（Tauri）

### D1 停止本轮：端到端测试 · 待做
`turn_abort` → `CancelToken` → loop 写 `turn.ended { reason: aborted, by: user }` 这条链路，
代码都通了，但没有一个测试端到端证明它：桌面端点了停止，日志里真的多一条 aborted，
UI 回到 idle，且**没有** `run.finished` 之外的新 delta。
验收：`e2e.mjs` 增加一条「发送后 800ms 点停止」的分支，断言 `e2e-app.log` 与日志里
出现 `turn.ended`、`reason.kind == "aborted"`，且 `run.finished` 状态为 cancelled。
涉及：`apps/desktop/e2e.mjs`、`crates/drust-agent/src/runner.rs`、`crates/drust-headless/src/stream.rs`。

### D2 设置可编辑 · 待做
`settings_set` 命令已经在 Rust 侧实现（写 `settings.json` 并重建配置），前端设置弹窗却是只读的。
验收：弹窗里能改 API 地址 / 模型 / API Key / 系统提示词，保存后立刻生效（不用重启），
且「环境变量」来源的字段要明确提示"改这里不会覆盖环境变量"。
涉及：`apps/desktop/web/js/render.js`、`apps/desktop/src/commands.rs`。

### D3 删除 / 重命名会话 · 占位
侧栏的删除按钮点下去只弹一句"还没接上 Rust 侧"。缺的是两个窄命令
（`session_delete` / `session_title`），不是通用能力——仍然不许暴露 `fs` 之类。
注意：重命名应该**写一条 `session.title` 事件**（事实），而不是改 header。
删除要处理"正在被运行中的 turn 占用"（`SessionWriter` 的锁文件还在）。

### D4 压缩参数进桌面 · 待做
CLI 有 `--compact-threshold` 等三个参数，桌面端 `build_config` 里写死 `compaction: None`。
要么在设置里给三个数字，要么固定一个合理默认——现在等于桌面端**不压缩**，长会话会一直涨。

## 会话与运行时

### S1 `session.title` 事件真正写入 · 待做
现在标题是投影推导出来的（`derive_title`：首条 user 消息首行，见 `ARCHITECTURE.md` 2.5）。
事实层的标题事件（`session.title { title, source }`）已经能 fold，但没人写。
计划：一个 optional 的"起标题"步骤，模型产出一句短标题后写事件；事件存在时**优先**于推导。

### S2 审批策略 · 待定
`Tool::requires_approval` 与 `approval.requested / approval.decided` 事件都已定义，
但 loop 里没有策略：现在所有工具无条件执行。需要先拍板三件事：
默认策略（allow / ask / deny 哪个）、哪些工具默认要审批（`shell` 至少是）、
以及桌面端弹审批框的时机（阻塞 step 还是排队）。
涉及：`crates/drust-agent/src/runner.rs`、`apps/desktop/src/commands.rs`。

### S3 presets / bundle 运行时 · 待做
`drust-kernel` 的 `Bundle` / `assemble` / `order_hint` 已实现并有 19 个测试，
但还没有任何真实入口用它——headless 与 CLI 都是硬写 `AgentLoop::new(...)`。
缺：内置 `bundles/standard.toml`、`plugins.toml` 的读取、以及"插件工厂注册表"接到真实工具上。

### S4 usage 汇总 · 待做
`usage/usage.jsonl` 每 run 一行，但没有任何汇总视图。桌面端右下角只能显示"上一轮 1.6k tokens"。
需要：按会话/按天聚合、成本累计，以及给 UI 的窄命令（`usage_summary`）。

## 更大块

### L1 子代理 / team · 待定
deeppyro 有 `subagent` / `team` / `task` 三套，dsh 有 subagent 树。Rust 版目前完全没有。
这是最值得抄的一块（并行探索 + 独立上下文），但要先定进程模型：同进程多 actor，还是子进程。

### L2 MCP 接入 · 待定
deeppyro 有 `mcp` 插件。好处是工具生态直接复用；代价是多一个传输层（stdio / SSE）与生命周期管理。
建议排在 S3（插件运行时）之后，因为 MCP 客户端本身就该是个插件。

### L3 会话搜索 · 待做
日志是纯文本 JSONL，`grep` 就能用，但没有面向用户的搜索。可以先做一条
"按关键词扫 sessions/*.jsonl 并返回命中的会话 + 片段"的窄命令，别急着上索引。

## 已定的技术债（不是待办，是纪律）

- `agent-core` 不许依赖 tauri / axum / clap；`ui/` 不许出现 Tailwind 类名。
- 日志是唯一事实：任何 UI 状态都必须是日志的纯函数投影，不许"另存一份"。
- 流式事件不是事实：进程崩了只留那条 `assistant.message`，重放不会再产生 delta。
- 合成键鼠打不进 WebView2，端到端只走 CDP（`apps/desktop/e2e.mjs`）。

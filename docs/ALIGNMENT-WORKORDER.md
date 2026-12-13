# DeepRusting × DSH 对齐工作单

> 本文件是给执行 agent 的唯一工作依据。
> `TODOS.md` 的「对齐 DSH 下一批」一节是索引；`docs/ALIGNMENT-LATEST.md` 是差距分析；本文件是可直接开工的详细任务书。
> 一次只认领一个任务，按任务内的验收标准交付。

## 0. 给执行 agent 的协议

### 0.1 每次开工前

1. `git status` 必须干净；当前分支基于 `master`。若存在未提交的 docs 改动，先单独提交：
   `docs(alignment): add work order for the DSH alignment backlog`
2. 跑一次基线：`cargo test --workspace --offline`（应全绿，56 个测试套件，0 失败）。
3. 认领任务：在本文件顶部记录 `Task: Bx` + `Owner: <agent>`（或直接开分支 `work/bx-<短名>`）。
4. 每个任务一个分支，禁止在同一分支混做两个任务。

### 0.2 每个任务的完成定义（DoD）

- 代码 + 测试 + 文档三者同时提交；不给后续任务留编译错误、不给 CI 留红。
- 本地必须通过（与 CI 等价，见 README「持续集成」一节）：
  ```powershell
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace --offline
  ```
- 涉及桌面端改动时，额外：`cargo test -p drust-desktop`；UI 改动需 `cd apps/desktop/ui && npm run build` 通过。
- 每个任务结束：更新 `TODOS.md`（完成项打勾/删除并注明 commit）、更新 `docs/ARCHITECTURE.md` 对应小节（新服务、新事件、新依赖）。
- 提交信息用仓库既有风格：`feat(scope): ...`、`fix(scope): ...`、`docs(...)`、`test(...)`；正文写「为什么」，不要罗列文件。
- 一个任务拆 1–3 个提交；禁止「顺便」夹带无关重构。

### 0.3 红线（本单范围外，禁止做）

- 不把 kernel 改写成 cordis 的 fiber 树（不做服务级依赖传播、热重载上下文链）。
- 不引入 JS/TS 插件运行时、不做 dylib 热重载。
- 不改变追加式 JSONL 日志模型；不删旧事件；不重排事件 schema。
- 不新增 `unsafe`（Windows 沙箱 crate 除外）；不把 `agent` 层依赖 tauri/axum/clap。
- UI 不引入 Tailwind；桌面端错误信息不吞错。
- 不为本单引入 Web 框架、数据库或异步任务队列。

## 1. 基线与现状

### 1.1 仓库基线（2026-12-13）

- HEAD：`74a6228 cost, sandbox, plan mode, packaging`；工作区干净（提交本单前）。
- 20 个 crate + `apps/desktop`；约 2.78 万行 Rust；493 个测试属性，全部通过。
- 每次 turn 的日志：`<data>/sessions/<id>.jsonl`，追加 + fsync；`drust-session` 的 `fold` 从日志做纯投影。
- 已有对齐 A1–A8：`edit_file`、`ask_user`（桌面 QuestionAsker）、系统提示稳定区、`drust-runtime`
  四插件、权限/沙箱/压缩/自动标题、`persistent_shell`、异步委派（`team` + `list_agents`/`wait_agent`）、
  `env`/`usage`/`plan_mode`。

### 1.2 当前仍缺的清单（本单任务映射）

| 缺口 | DSH 的做法 | 现状证据 | 任务 |
|---|---|---|---|
| 只支持一种模型 wire | 模型 adapter 注册表，换模型不重编 | `drust-llm` 只导出 `LlmProvider` trait；`drust-llm-openai` 是唯一实现；`HeadlessConfig::provider()` 硬编码 `OpenAiConfig::deepseek`（`crates/drust-headless/src/config.rs:166-177`） | B1 |
| 能力仍是「四个插件 + 一堆手写」 | 插件图 + 调用方只做装配 | `Runtime::assemble` 手挂四个插件（`crates/drust-runtime/src/runtime.rs:114-129`）；session、投影、压缩、审批、沙箱、MCP、遥测仍由 headless 直接构造（`crates/drust-headless/src/run.rs:284-335`）；headless 直接依赖 `drust-session`/`drust-telemetry`/`drust-projection`/`drust-sandbox`/`drust-llm-openai`（`crates/drust-headless/Cargo.toml`） | B2 |
| 插件契约只有「requires + config Value + 一个 upsert」 | `inject`/`inject.optional`、schema 校验、任意服务、装载隔离 | `crates/drust-kernel/src/plugin.rs` 仅 46 行；`schema()` 只被 `plugin_schemas()` 读出（`crates/drust-kernel/src/kernel.rs:175`），没有消费者；服务只能类型化 `Ctx::provide<T>` | B3 |
| 没有 hook/veto，只有旁路通知 | 工具调用可被插件否决（waterfall） | `RunHooks`（`crates/drust-agent/src/hooks.rs:13-56`）只有 `notify` 旁路；工具调用直接执行；没有 `hook.denied` 事件 | B4 |
| MCP 无管理面 | 资源/状态/进程句柄/重连 | `crates/drust-mcp/src/lib.rs:62-113` 的 `connect_all` 一次性握手，失败只 `warn` 跳过；无状态、无句柄、无重连 | B5 |
| 子代理无进行中进度 | 运行期事件转发（text/tool 进度） | `AgentHandle` 只有状态快照（`crates/drust-team/src/runtime.rs:56`）；终端状态才写 `task.state` | B6 |
| 无会话 fork/revert | fork 分支 / 回退 | `session_store` 只有 resume/rename/delete；没有 fork 或 revert 命令 | B7 |
| 无抓取工具 | `web_fetch`（带缓存/重定向控制） | 工具集只有 fs/agent/shell/goal/plan/ask_user/todo/present | B8 |
| 无 workspace diff 卡 | turn 结束展示改动 | 渲染层只有 `deliverable.presented`，无 diff 投影 | B9 |
| 无 schedule | 定时任务 | `TODOS.md` N8 | B10 |

## 2. 全局约束与验收口径

### 2.1 四条总体验收（来自 `docs/ALIGNMENT-LATEST.md` §6）

1. **插件化**：`Runtime::build(config)` 是唯一装配入口；删掉 `presets/standard.toml` 里任意一行
   非 key 插件，运行仍能降级工作（明确报出缺哪个服务）。
2. **契约**：第三方 hook 插件能否决一次工具调用并留下 `hook.denied` 事件；坏配置行在装配期报错，
   带行号与插件 id。
3. **能力**：换模型只改 `presets/standard.toml`；加 MCP server 不重启进程（下一轮生效）。
4. **观测**：桌面插件页展示装载状态；`Kernel::plugin_schemas()` 有真实消费者（设置页/校验）。

### 2.2 工程纪律

- 日志即事实：任何跨轮状态必须由事件重建；投影是 `EventKind → ViewEvent` 的纯函数。
- 新增事件必须同时：加 `EventKind` 变体、加 `name()`、加 `correlation()`、在
  `crates/drust-projection` 做折叠（或明确声明不参与渲染），并补黄金测试样本。
- 新增配置字段一律 `#[serde(default)]`，保证旧配置/旧日志可读。
- 新依赖：优先复用 workspace 已有依赖（`reqwest`、`wiremock`、`tokio`、`serde`、
  `schemars`、`toml`、`uuid`、`tempfile`）；引入新 crate 必须在提交信息里写明理由与替代方案。

## 3. 任务地图

```
B1 多 provider（独立）
B2 插件化收尾（独立，建议 B1 之后做，因为会动 ProviderPlugin）
B3 契约补全（依赖 B2 的服务表）
B4 事件总线 + hook veto（依赖 B2；B3 的 optional_requires 有用）
B5 MCP 管理面（依赖 B2）
B6 子代理进度（依赖 B4 的事件模型；可先做 B6a 广播通道）
B7 fork/revert（独立）
B8 web_fetch（独立）
B9 workspace diff（独立；桌面渲染可与 B6 并行）
B10 schedule（依赖 B6/B7 的会话能力）
```

里程碑：

- **M1（可插拔骨架）**：B1 + B2 + B3，四条验收的 1、3 落地。
- **M2（平台能力）**：B4 + B5 + B6，验收 2、4 落地。
- **M3（体验与生态）**：B7 + B8 + B9 + B10。

## 4. 任务详单

### B1 — 多 provider 注册表

**目标**：新增 provider 注册表与至少两个 wire adapter；换模型/供应商只改配置，不重编译、不改 headless 代码。

**为什么**：DSH 的模型是插件服务（`llm` 服务按 provider 名查找），Codex 是 `ModelProviderInfo` 注册表 +
`wire_api` 字段；DeepRusting 目前唯一的 `LlmProvider` 实现写死在 headless 的 `provider()` 里（`crates/drust-headless/src/config.rs:166-177`）。

**现状证据**：
- `LlmProvider` trait：`crates/drust-llm/src/provider.rs:13-24`（`name()` + `stream()`）。
- `RuntimeConfig.provider: Option<Arc<dyn LlmProvider>>` 由调用方构造好传入（`crates/drust-runtime/src/config.rs`）；
  `ProviderPlugin` 只负责放进服务表（`crates/drust-runtime/src/plugin.rs:72-93`）。
- 预设里没有 provider 行（`presets/standard.toml` 只有 tool-fs/tool-agent/tool-shell）。

**设计（建议签名，语义不可变）**：

```rust
// crates/drust-llm/src/registry.rs
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderSpec {
    pub kind: String,                  // "openai" | "deepseek" | "anthropic"
    pub model: String,
    #[serde(default)] pub base_url: Option<String>,
    #[serde(default)] pub api_key: Option<String>,
    #[serde(default)] pub options: serde_json::Map<String, serde_json::Value>,
}

pub trait ProviderFactory: Send + Sync {
    fn kind(&self) -> &'static str;
    fn build(&self, spec: &ProviderSpec) -> Result<Arc<dyn LlmProvider>, LlmError>;
    fn default_base_url(&self) -> Option<&'static str> { None }
}

pub struct ProviderRegistry { /* BTreeMap<String, Arc<dyn ProviderFactory>> */ }
impl ProviderRegistry {
    pub fn with_defaults() -> Self;               // 内置 openai + deepseek + anthropic
    pub fn register(&mut self, factory: Arc<dyn ProviderFactory>);
    pub fn build(&self, spec: &ProviderSpec) -> Result<Arc<dyn LlmProvider>, LlmError>;
    pub fn kinds(&self) -> Vec<&str>;
}
```

- `LlmError` 增加 `UnknownProvider { kind: String, known: Vec<String> }`。
- 适配器：
  - `drust-llm-deepseek`：复用 `drust-llm-openai`（DeepSeek 兼容 OpenAI wire），
    `default_base_url = https://api.deepseek.com`，环境变量 `DRUST_API_KEY`。
  - `drust-llm-anthropic`：原生 Messages API（SSE：`content_block_delta` 的
    `text_delta`/`input_json_delta`/`thinking_delta`；`message_delta` 带 stop_reason 与 usage）。
    tool_use 的消息形状与 OpenAI 不同，适配层负责 `Role`/`Part` 映射。
  - `drust-llm-openai` 保持现状作为第三个 kind。
- `RuntimeConfig`：
  - 保留 `provider: Option<Arc<dyn LlmProvider>>`（桌面注入实例的场景）；
  - 新增 `provider_spec: Option<ProviderSpec>`；`ProviderPlugin::new` 改为
    `ProviderPlugin::from_spec(spec, &registry)`（或 `build(spec, registry)`），
    实例优先于 spec。
- headless：`provider()` 改为返回 `ProviderSpec`（读 `--provider`/`DRUST_PROVIDER`、
  `--model`、`--base-url`、`--api-key`）；`build_agent` 把 spec 交给 runtime。
- CLI：`--provider <kind>`（默认 `deepseek`），未知 kind 的错误信息列出 `kinds()`。
- 事件：`model.selected` 已存在（`crates/drust-session/src/event.rs:631`），写入 kind+model+base_url（不含 key）。

**步骤**：
1. `drust-llm` 加 `registry.rs` + `ProviderSpec` + `ProviderRegistry`；单元测试：注册/查找/未知 kind。
2. `drust-llm-deepseek` 新 crate（薄封装）+ wiremock 测试：请求路径/鉴权头/流式解析。
3. `drust-llm-anthropic` 新 crate：wire 类型 + provider + wiremock 测试（含 tool_use 回合）。
4. `drust-runtime` 的 `ProviderPlugin` 接受 spec；`RuntimeConfig` 加字段。
5. `drust-headless`：`provider()` → `provider_spec()`；`build_agent` 传 spec。
6. `drust-cli` 加 `--provider`；README 的用法段落更新（`--base-url` 例子保留）。

**验收**：
- `cargo test -p drust-llm -p drust-llm-openai -p drust-llm-deepseek -p drust-llm-anthropic` 全绿。
- 用两个本地 mock server（wiremock stand-alone 或测试内起）跑 headless：只改 `--provider`/`--base-url`
  即切换，日志 `model.selected` 的 kind 正确。
- 未知 kind：报错包含已知 kinds 列表；不 panic。
- 桌面对 provider 的既有注入路径不回归（`cargo test -p drust-desktop`）。

**测试清单**：registry 单元；每 adapter 的 wiremock 流式测试（text/tool/usage/错误码）；
headless e2e（mock server）；CLI 帮助文本快照。

**风险**：api_key 泄露进日志（禁止）；anthropic 的 SSE 事件名/字段与 OpenAI 不同（先写 wire 层再适配）；
DeepSeek 与 OpenAI 共用 crate 时不要把 `default_base_url` 硬编码进 wire 层。

**工作量**：1.5–2 人日。**涉及文件**：`Cargo.toml`（members）、`crates/drust-llm/`、新 `crates/drust-llm-deepseek/`、
新 `crates/drust-llm-anthropic/`、`crates/drust-runtime/src/{plugin,config}.rs`、`crates/drust-headless/src/{config,run}.rs`、
`crates/drust-cli/src/main.rs`、`README.md`。

**提交建议**：① `feat(llm): provider registry and spec`；② `feat(llm): deepseek and anthropic adapters`；
③ `feat(cli): --provider flag`。

---

### B2 — 插件化收尾：runtime 预设 + 唯一装配入口

**目标**：`drust-runtime::assemble` 从预设层读出全部能力行（provider/tools/policy/prompt/session/
telemetry/projection/mcp），headless 不再自己构造任何能力；`drust-headless` 只依赖
`drust-core`/`drust-agent`/`drust-runtime`。

**为什么**：DSH 把「加载哪些能力」放在 bundle/patch 里，宿主只组装；DeepRusting 的 `Runtime::assemble`
目前手挂四个插件（`crates/drust-runtime/src/runtime.rs:114-129`），其余能力在 headless 手写
（`crates/drust-headless/src/run.rs:284-335` 的 `build_agent`），对齐文档要求的「删一行即少一个能力」还不成立。

**现状证据**：
- `BundleEntry` 字段：id/plugin/config/before/after/critical（`crates/drust-kernel/src/bundle.rs:39-55`），没有 kind。
- 预设加载：`drust_presets::load` 用 `factory_registry()` 组装 tool 行并挂 `HostPlugin`
  （`crates/drust-presets/src/preset.rs:126-155`）；runtime 行无法进入。
- headless 的 `build_agent` 直接 `config.provider()`、`TelemetryHooks::new`、`FanoutHooks::new`、
  `AgentLoop::new(...).with_*`（`run.rs:284-335`）；`Cargo.toml` 直连 session/telemetry/projection/sandbox/llm-openai。

**设计**：
1. **行类型**：给 `BundleEntry` 加
   ```rust
   #[derive(Default, Deserialize, PartialEq, Eq)]
   #[serde(rename_all = "snake_case")]
   pub enum PluginKind { #[default] Tool, Runtime }
   ```
   `kind` 字段默认 `tool`，旧预设/plugins.toml 不受影响。`drust-presets::load` 只组装 `kind == Tool`
   的行（runtime 行忽略）；`assemble()` 的定位逻辑同样过滤。
2. **runtime 层 API**：`drust-presets` 新增
   ```rust
   pub fn layers(data_dir: Option<&Path>, name: &str) -> Result<Vec<Bundle>, PresetError>;
   ```
   返回按 apply 顺序合成好的层（内置层 + `<data>/presets/<name>.toml` + `<data>/plugins.toml`）。
3. **runtime 工厂表**（`drust-runtime/src/factory.rs`）：
   ```rust
   #[async_trait::async_trait]
   pub trait RuntimeFactory: Send + Sync {
       fn id(&self) -> &'static str;
       async fn build(&self, env: &BuildEnv, config: &serde_json::Value) -> Result<Box<dyn Plugin>, RuntimeError>;
   }
   pub struct FactoryRegistry { /* BTreeMap<String, Arc<dyn RuntimeFactory>> */ }
   pub fn default_registry() -> FactoryRegistry; // runtime-provider / runtime-tools / runtime-policy /
                                                 // runtime-prompt / runtime-session / runtime-telemetry /
                                                 // runtime-projection / runtime-mcp
   ```
   `BuildEnv` 携带 `RuntimeConfig`、`ProviderRegistry`、已构造的 provider（如桌面注入）。
4. **组装顺序**：`assemble()` 读 `layers()` → 过滤 `kind == Runtime` → 按 before/after 拓扑序（复用
   kernel 的排序逻辑，或先 mount 由 kernel 再排）→ 逐个 `factory.build`（async）→
   `Mounted::with_config(plugin, config)` → `Kernel::builder().mount_all(...).build()` →
   `Runtime::from_kernel` 读服务。
   内置 `presets/standard.toml` 追加 runtime 行（顺序：provider → tools → policy → prompt → session →
   telemetry → projection → mcp）；用户层按 id 覆盖 config。
5. **服务**（`drust-runtime/src/plugin.rs`）新增：
   - `SessionService(Arc<dyn SessionStore>)`：`open(data_dir, Option<&str>) -> SessionWriter`，读/折叠也走它；
   - `TelemetryService(Arc<dyn RunHooks>)`：统一 telemetry + observer 的 fanout；
   - `ProjectionService`：折叠函数集合（`fold(&header, &events) -> View`）；
   - `McpService(Arc<McpHost>)`：B5 的宿主（先占位，B5 填实）。
6. **headless 收缩**：`build_agent` 只做 `runtime = Runtime::build(config)` 与把 runtime 字段落到
   `AgentLoop`；`run_turn_with` 里的 `open_writer`/`drive_goal` 通过 `SessionService`。完成后
   `cargo tree -p drust-headless` 不应再出现 `drust-session`/`drust-telemetry`/`drust-projection`/
   `drust-sandbox`/`drust-llm-openai`（用 re-export 消除直连依赖；若类型必须暴露，经 `drust-runtime`
   重导出）。
   若时间不足，可拆两段：**B2a 必须**（预设行 + 工厂表 + headless 只调 `Runtime::build`）；
   **B2b 可选**（把 turn driver 整体搬进 runtime，headless 变纯 CLI 门面）。

**验收**：
- `cargo test -p drust-runtime -p drust-headless` 全绿；`drust run` 对 mock server 跑通一轮。
- `cargo tree -p drust-headless --offline` 不再列出上述 5 个 crate（B2a 的硬指标）。
- 删掉 `presets/standard.toml` 的 `runtime-telemetry` 行后：构建成功，运行时不打印流式输出但日志完整；
  删掉 `runtime-session` 行：运行时报 `MissingService("SessionService")`，错误信息指出缺哪一行。
- 用户层 `<data>/plugins.toml` 覆盖 `runtime-policy` 的 config（如 `approval = "deny"`）生效。
- 事件 `session.started` 的 preset 名与 `model.selected` 不回归。

**测试清单**：层合成单测（顺序/覆盖/critical）；工厂未知 id 报错；缺行降级（上面两例）；
headless e2e；桌面启动回归（`cargo test -p drust-desktop`）。

**风险**：kernel 排序需在 async build 之后（先 build 再 mount，顺序由 kernel 决定）；用户旧
`plugins.toml` 里若有 runtime 行（不太可能）需兼容；`presets/standard.toml` 的 tool 行走
`drust_presets::load` 不变，runtime 行不得触发工具侧 `UnknownFactory`。

**工作量**：3–4 人日（B2b 再 +2）。**涉及文件**：`crates/drust-kernel/src/bundle.rs`、`crates/drust-presets/src/preset.rs`、
新 `crates/drust-runtime/src/{factory,session,telemetry,projection}.rs`、`crates/drust-runtime/src/{plugin,runtime,config}.rs`、
`presets/standard.toml`、`crates/drust-headless/src/{run,config}.rs`、`crates/drust-headless/Cargo.toml`、
`docs/ARCHITECTURE.md`。

**提交建议**：① `feat(kernel): plugin kind and optional mounting`；② `feat(presets): expose composed layers`；
③ `refactor(runtime): preset-driven assembly`；④ `refactor(headless): assemble everything through runtime`。

---

### B3 — 插件契约补全

**目标**：插件契约支持可选依赖、schema 校验、任意（非类型化）服务、单插件失败可恢复。

**为什么**：DSH 的 `inject` 分必需/可选，配置 schema 在加载期校验；DeepRusting 的 `Plugin`
（`crates/drust-kernel/src/plugin.rs:13-29`）只有 `id/requires/schema/apply`，`schema()` 没有消费者，
`Ctx::provide` 只能按具体类型注入，失败只能全量回滚。

**现状证据**：
- `requires` 缺失 → `KernelError::UnknownRequirement`（`crates/drust-kernel/src/kernel.rs` 的 build；
  拓扑排序在 `kernel.rs` 的 `resolve_order`，环→`Cycle`）。
- `schema()` 仅在 `plugin_schemas()` 被读出（`kernel.rs:175`）。
- `Ctx::provide<T>`/`Ctx::require<T>` 走 TypeId 服务表（`crates/drust-kernel/src/ctx.rs`）。
- `kernel.rs:76-80` 的 `dispose()` 全部回滚；没有「跳过坏插件继续」的路径。

**设计**：
1. `Plugin` 增加：
   ```rust
   fn optional_requires(&self) -> &'static [&'static str] { &[] }
   fn provides(&self) -> &'static [&'static str] { &[] }   // 供诊断/桌面展示，可选
   ```
   kernel 语义：`requires` 缺失 = 错误（现状）；`optional_requires` 缺失 = 不注入，插件照常 apply
   （插件自己用 `ctx.get::<T>()` 判断）。`Applied` 记录 `missing_optional: Vec<&'static str>`。
2. **配置校验**：`Kernel::builder().validate_config(true)`（默认开）。mount 前对
   `schema: Some(v)` 的 entry 的 config 做 JSON-Schema 子集校验：`type`、`required`、
   `properties`、`additionalProperties:false`、`enum`、`minimum`（够覆盖现有插件即可；不引第三方
   jsonschema crate，写 ~120 行的 `validate.rs`，错误带 `plugin id` 与 JSON Pointer 路径）。
   坏配置在 `KernelError::Config` 里报出 pointer，`drust-presets` 再定位到文件行。
3. **任意服务**：`Ctx::provide_raw(&'static str, Arc<dyn Any + Send + Sync>)` /
   `Ctx::get_raw<T>(&'static str)`，与类型化服务共用同一张表（key = 名字）。第三方插件不必导出
   具体类型就能协作；`Kernel::services()` 列出名字。
4. **失败隔离**：`Kernel::builder().fail_fast(false)`；非 critical 行失败时记
   `failed: Vec<PluginFailure { id, error }>`，继续 apply 其余；依赖它的插件在 apply 时得到
   `ServiceError::NotProvided { service }`（来自 `ctx.require`），内核把它当作该插件失败处理（同样按
   critical 决定是否中止）。`Kernel::build_report()` 暴露 `applied/skipped/failed` 三张表给桌面插件页。
5. `presets/standard.toml` 的 `critical=false` 行（如 telemetry/mcp）走失败隔离；`critical=true` 仍然中止。

**验收**：
- 单测：可选依赖插件在依赖缺失时跳过且 `get()` 返回 None；非 critical 插件抛错时 kernel 构建成功，
  `build_report().failed` 含该 id；坏 config（如 `approval="maybe"`）在 build 前报 `Config`，
  错误含 pointer `/approval` 与插件 id。
- 第三方示例测试（放在 `crates/drust-kernel/tests/`）：两个第三方插件用 `provide_raw`/`get_raw` 交换
  一个 `Arc<Counter>`，不导出任何具体类型。
- 桌面：`cargo test -p drust-desktop`；插件页（B2 后的 `/plugins` 数据）能显示 skipped/failed 原因。

**风险**：`Applied`/`Kernel::applied()` 的签名变化影响 `drust-presets` 与桌面；raw 服务与类型化服务
同名冲突要报错而不是覆盖。

**工作量**：1.5–2 人日。**涉及文件**：`crates/drust-kernel/src/{plugin,kernel,ctx,error,bundle}.rs`、
新 `crates/drust-kernel/src/validate.rs`、`crates/drust-presets/src/preset.rs`、`crates/drust-runtime/src/plugin.rs`、
`apps/desktop/src-tauri/src/lib.rs`（插件页数据，若已暴露）。

**提交建议**：① `feat(kernel): optional requirements and config validation`；② `feat(kernel): named raw services`；
③ `feat(kernel): recoverable failures for non-critical plugins`。

---

### B4 — 事件总线与 hook veto

**目标**：插件可以观察并否决工具调用、模型调用前后的关键事件；否决记录为 `hook.denied` 事件。

**为什么**：DSH 有 `ctx.waterfall`（可拦截/改写）与 `ctx.on`（旁路）；Codex 有 `PreToolUse/PostToolUse`
hooks（可阻断）。DeepRusting 的 `RunHooks`（`crates/drust-agent/src/hooks.rs:13-56`）只能旁路通知，
无法否决工具调用——「拦截 sudo/rm」这类需求目前只能改代码。

**现状证据**：
- `RunHooks` 的 `tool_call_started`（hooks.rs:35）在 `runner.rs` 的 `notify(|| ...)` 里调用
  （`runner.rs:909` 附近是 `tool_call_finished`）。
- 工具执行无前置检查；`ToolOutcome` 直接落 `tool.result`。
- `EventKind`（`crates/drust-session/src/event.rs:579-676`）没有 `hook.denied`。

**设计**：
1. `drust-agent/src/events.rs`：
   ```rust
   pub struct ToolCallEvent<'a> {
       pub session: SessionId,
       pub call: CallId,
       pub name: &'a str,
       pub arguments: &'a str,
   }
   pub enum Verdict { Allow, Deny { reason: String } }
   pub trait EventBus: Send + Sync {
       fn tool_call(&self, _event: &ToolCallEvent<'_>) -> Verdict { Verdict::Allow }
   }
   ```
   （模型调用前后同理加 `model_call`/`model_result`，默认 Allow，v1 只实现 `tool_call`。）
2. `AgentLoop::with_event_bus(Arc<dyn EventBus>)`；`runner.rs` 在构造 `ToolCall` 之后、执行之前调用；
   `Deny` 时：跳过执行 → 写 `tool.result`（`is_error=true`，内容 `denied by hook: <reason>`，带
   `hook.denied` 关联）→ 追加 `EventKind::HookDenied(HookDeniedData { hook: String, call, tool, reason })`。
   同一工具连续 Deny 不重试。
3. `EventKind::HookDenied`：`correlation = StepOnly`；`drust-projection` 不折叠（只给日志与 `usage`
   报告用），补一条「未知事件不参与渲染」的黄金测试。
4. runtime：`EventBusService(Arc<dyn EventBus>)`，`RuntimeConfig.event_bus: Option<Arc<dyn EventBus>>`；
   headless/desktop 不传时 default = Allow。
5. 示例：`crates/drust-tools-builtin/tests/`（或 `examples/`）里一个 `PolicyHook`——拒绝所有
   `shell` 命令含 `rm -rf` 的调用；测试里直接构造。

**验收**：
- e2e（wiremock 模型 + 真实工具）：配置 `PolicyHook` 后，`shell` 的 `rm -rf` 请求返回错误结果
  （模型看到 `denied by hook`），JSONL 里有 `hook.denied`，`tool.result.is_error == true`。
- 不配置 hook 时行为与现状完全一致（既有测试全绿）。
- `hook.denied` 事件在旧版本桌面（不认识该事件）读日志时不崩溃（序列化兼容测试）。
- clippy `-D warnings`。

**风险**：veto 必须发生在 `approval` 之前还是之后？（决定：approval 之后、执行之前，理由：审批是
人确认，hook 是策略拒绝；两者都通过才执行。）异步执行器里同步调用 hook（保持同步签名，避免
Send 复杂度）。

**工作量**：1.5–2 人日。**涉及文件**：新 `crates/drust-agent/src/events.rs`、`crates/drust-agent/src/{lib,runner,hooks}.rs`、
`crates/drust-session/src/event.rs`、`crates/drust-projection/src/`、`crates/drust-runtime/src/{plugin,config}.rs`、
`docs/ARCHITECTURE.md`。

**提交建议**：① `feat(agent): event bus with tool-call veto`；② `feat(session): hook.denied event`；
③ `feat(runtime): event bus service and example hook`。

---

### B5 — MCP 管理面（进程句柄 + 状态 + 重连）

**目标**：MCP server 从「启动时一次性握手」升级为有生命周期的宿主：状态可见、失败带 stderr 尾部、
`mcp.toml` 改动下一轮生效、可手动重连。

**为什么**：DSH 有 MCP 服务管理与资源/提示暴露；Codex 有 `McpConnectionPool`、`McpStartupPolicy`、
`ElicitationLifecycle`。DeepRusting 的 `connect_all`（`crates/drust-mcp/src/lib.rs:62-113`）失败只 warning
跳过，没有状态、没有句柄、没有重连。

**现状证据**：
- `McpServerConfig { name, command, args, env }`、`McpSettings::parse`（lib.rs:27-56）。
- `connect_all` 逐个 spawn → handshake → list → register；任何一步失败 `continue`。
- `StdioTransport::spawn`（`crates/drust-mcp/src/transport.rs`）为子进程；无 stderr 捕获规格。

**设计**：
1. `drust-mcp/src/host.rs`：
   ```rust
   pub enum ServerState { Starting, Ready, Failed { reason: String, stderr_tail: String } }
   pub struct McpServerStatus { pub name: String, pub state: ServerState, pub tool_count: usize,
                                pub started_at: i64, pub last_error_at: Option<i64> }
   pub struct McpHost { /* RwLock<BTreeMap<String, Entry>> */ }
   impl McpHost {
       pub async fn start(settings: &McpSettings, startup: McpStartupPolicy) -> McpHost;
       pub async fn add(&self, config: McpServerConfig) -> Result<(), McpError>;
       pub async fn remove(&self, name: &str) -> Result<(), McpError>;
       pub async fn restart(&self, name: &str) -> Result<(), McpError>;
       pub fn status(&self) -> Vec<McpServerStatus>;
       pub async fn register_tools(&self, registry: &mut Registry) -> Result<Vec<String>, McpError>;
   }
   pub enum McpStartupPolicy { Warn, Fail }
   ```
   - 握手超时 5s、list 超时 5s、`stderr` 捕获最近 8 KiB（环形缓冲）；
   - 子进程死亡 → 状态 `Failed`，`restart` 重新 spawn；
   - `register_tools` 保留现有 `connect_all` 语义（失败的跳过），但状态改成结构化。
2. runtime：`McpService(Arc<McpHost>)` 作为插件行 `runtime-mcp`；`ToolsPlugin` 改为从 `McpService`
   取工具（B2 之后 `tools` 行依赖 `runtime-mcp`）。
3. 事件：`EventKind::McpServer(McpServerData { server, state, detail })`（free correlation），
   `run.started` 前由 `McpHost` 记一次（`Adding` 时记 `Starting`）。
4. 配置：`mcp.toml` 的 `[[servers]]` 不变；新增可选项 `startup = "warn" | "fail"`（`McpSettings` 顶层）。
5. CLI：`drust mcp status`（表格）/`drust mcp restart <name>`；桌面设置页调用 runtime 的 `mcps()`。

**验收**：
- 单测（mock transport）：握手失败 → `Failed{reason}` 且 `stderr_tail` 含子进程输出；`restart` 后 Ready。
- 集成：`mcp.toml` 加一个 server，**不重启进程**、下一轮 `drust run` 工具可用；删掉后下一轮消失。
- `drust mcp status` 输出包含状态与 tool_count。
- 事件 `mcp.server` 在 JSONL 里可读；旧日志无该事件时 fold 不报错。

**风险**：stderr 捕获需要 `StdioTransport` 把 stderr 设为 piped 并持续读；异步注册到 `&mut Registry`
意味着工具表在装配期一次性快照（B2 后每轮重建，可接受）；重连等待需 `tokio::time::timeout`。
in-turn 动态增删（不重建 AgentLoop）明确**不做**，记入「未来」。

**工作量**：2 人日。**涉及文件**：新 `crates/drust-mcp/src/host.rs`、`crates/drust-mcp/src/{lib,transport,client}.rs`、
`crates/drust-runtime/src/{plugin,mcp,runtime}.rs`、`crates/drust-session/src/event.rs`、
`crates/drust-cli/src/main.rs`、`apps/desktop/src-tauri/src/lib.rs`、`mcp.toml` 文档。

**提交建议**：① `feat(mcp): server host with status and stderr tail`；② `feat(runtime): mcp service plugin`；
③ `feat(cli): mcp status and restart`。

---

### B6 — 子代理进行中进度

**目标**：父会话在子代理运行期间就能看到它的工具调用/文本流，而不是等 `wait_agent` 才看到最终结果。

**为什么**：DSH 的 subagent 事件直接进父会话事件流（可观测、可中断）；DeepRusting 的 `AgentHandle`
只有状态快照（`crates/drust-team/src/runtime.rs:56`），进度只在终端状态写 `task.state`，长任务期间
用户只能看到「running」。

**现状证据**：
- `TeamRuntime` 的 `spawn/list/wait/interrupt`（runtime.rs:201-318）；子代理用 `SubagentHost` +
  `AgentLoop` 跑，hooks 由 `subagent_hooks` 工厂提供（`crates/drust-runtime/src/plugin.rs:131-134`）。
- 子代理的流式事件当前只进 telemetry，不转发。

**设计**：
1. `drust-team/src/progress.rs`：
   ```rust
   pub enum AgentProgress {
       ToolStarted { agent: String, call: CallId, tool: String },
       ToolFinished { agent: String, call: CallId, tool: String, ok: bool },
       TextDelta { agent: String, delta: String },
       Finished { agent: String, status: String, reason: String },
   }
   pub type ProgressTx = tokio::sync::broadcast::Sender<AgentProgress>;
   ```
   `AgentHandle` 增加 `progress: broadcast::Receiver<AgentProgress>`（或 `subscribe()` 返回 receiver）。
2. `SubagentHost::with_hooks_factory` 的工厂在子会话 hooks 里再 fanout 一个 `ProgressHooks`，把
   `tool_call_started`/`tool_call_finished`/`text_delta` 转成 `AgentProgress` 发到该子代理的 sender。
   注意：sender 的 `send` 在无接收者时失败，忽略即可；不要阻塞 run。
3. 父会话可见性：
   - headless：`TurnEvent` 增加 `SubagentProgress { agent: String, progress: AgentProgress }`，
     `run_turn_streaming` 把 `TeamRuntime` 的广播接到 `tx`（同一 channel，带 agent 字段）。
   - 桌面：Tauri 事件 `subagent_progress` 透传（`apps/desktop/src-tauri/src/lib.rs` 已有事件通道）。
4. 持久化：进度**不写 JSONL**（避免日志膨胀）；只有终端状态仍写 `task.state`（现状）。
   在 `docs/ARCHITECTURE.md` 写明「进度是瞬时的，日志只留终态」。
5. `list_agents` 增加 `progress_count`（自上次观察以来收到的事件数），让非流式宿主也能看到活跃度。

**验收**：
- 测试：`TeamRuntime` 里起一个 sleep 300ms 的工具再结束；断言父侧在 1s 内收到 ≥1 条 `ToolStarted`。
- headless e2e：`--json` 模式输出包含 `subagent_progress` 行（schema 与 `TurnEvent` 一致）。
- 回归：`task.state` 事件数量不变；`wait_agent` 语义不变。

**风险**：broadcast 缓冲（容量 128，`RecvError::Lagged` 时丢弃并记一条 `progress_lagged` 计数）；
子代理 hooks 工厂在 runtime 里按会话缓存，注意 sender 生命周期（随 handle）。

**工作量**：1–1.5 人日。**涉及文件**：新 `crates/drust-team/src/progress.rs`、`crates/drust-team/src/{runtime,lib}.rs`、
`crates/drust-headless/src/{stream,run}.rs`、`apps/desktop/src-tauri/src/lib.rs`、`apps/desktop/ui/src/`（若加进度展示）、
`docs/ARCHITECTURE.md`。

**提交建议**：① `feat(team): subagent progress broadcast`；② `feat(headless): stream subagent progress`；
③ `feat(desktop): show subagent progress`（UI 可选，若不做则文档记录）。

---

### B7 — 会话 fork / revert

**目标**：`drust fork <session> --at <event-index>` 生成一个从该点分叉的新会话（前缀复制），
`revert` 用 fork + 继续表达；旧日志永不修改。

**为什么**：Codex 有 fork 会话；DSH 用「回到某轮」重建会话。DeepRusting 只有 resume/rename/delete，
用户想「从第 3 轮换条路走」只能新开会话并手动重述上下文。

**现状证据**：
- `SessionHeader` 字段：session_id/created_at/cwd/preset/origin，无 parent（`crates/drust-session/src/event.rs` 顶部）。
- `session_store` 只有 open/create/rename/delete（`crates/drust-session/src/store.rs`）。
- CLI 会话命令无 fork（`crates/drust-cli/src/main.rs` 的 sessions 子命令）。

**设计**：
1. `SessionHeader` 增加 `#[serde(default)] pub parent: Option<String>`、`fork_at: Option<u64>`
   （事件序号）；旧日志读为 None。
2. `EventKind::SessionForked(SessionForkedData { from: String, at_event: u64, new_session: String })`，
   free correlation；写入新会话的**第一条**事件（在复制的前缀之后追加？决定：不追加，新会话 header
   带 parent/fork_at 即可，避免污染投影；`session.forked` 只在**源会话**追加一条「分支被创建」记录，
   便于审计）。
3. `drust-session/src/fork.rs`：
   ```rust
   pub fn fork(data_dir: &Path, id: &SessionId, at: Option<u64>) -> Result<SessionId, ForkError>;
   ```
   规则：`at` 缺省 = 当前最后一个 turn 边界；必须是 `turn.ended`（或 `run.finished` 且其后无 turn）
   之后的完整事件；复制 header 与 `events[..=at]` 到新文件（同一 fsync 纪律），返回新 id。
   拒绝：会话不存在、`at` 不是 turn 边界、`at` 越界、目标会话已存在。
4. CLI：`drust fork <id> [--at <n>]` → 打印新 id 与 `drust run --session <new-id>` 提示；`drust sessions`
   显示 `parent` 关系。
5. 桌面：会话列表加「从此处分支」按钮（调用同一命令；UI 若排期不足，先只做 CLI，文档记录）。

**验收**：
- 单测：fork 后 `fold(new)` 的 `message/usage/todo` 投影与 `fold(prefix)` 逐项相等；`at` 非边界报错；
  源会话不被修改（哈希不变）。
- 集成：`drust fork` → `drust run --session <new>` 继续；`session.forked` 在源日志里可见。
- 旧日志（无 parent 字段）读入正常。

**风险**：turn 边界定义要精确（`turn.ended` 之后到下一个 `turn.started` 之前都是边界内的「轮间」）；
fork 出的事件 trace/run/turn/step 关联 id 原样复制，新 run 追加时不冲突（现有 `run_id` 新生成）。

**工作量**：1 人日。**涉及文件**：`crates/drust-session/src/{event,store}.rs`、新 `crates/drust-session/src/fork.rs`、
`crates/drust-cli/src/main.rs`、`apps/desktop/src-tauri/src/lib.rs`（若做 UI）、`docs/ARCHITECTURE.md`。

**提交建议**：① `feat(session): forked headers and session.forked event`；② `feat(cli): fork command`。

---

### B8 — web_fetch 工具

**目标**：新增 `web_fetch` 工具：抓 URL → 提取正文 → 截断返回；有重定向/大小/超时限制。

**为什么**：DSH 有 `web_fetch` 与 `web_search`；DeepRusting 没有联网读文档的能力，长任务要外部资料只能靠 shell + curl（不可控、无截断）。

**现状证据**：`crates/drust-tools-builtin/src/` 的工具（fs/agent/shell/goal/plan/ask_user/todo/present）；
无 HTTP 工具；workspace 已有 `reqwest`（Cargo.toml）。

**设计**：
1. `crates/drust-tools-builtin/src/web_fetch.rs`：
   ```rust
   pub struct WebFetch;
   // name: "web_fetch"
   // schema: { "url": string, "max_chars": integer? }  (max_chars 默认 20000)
   ```
   - 仅 `http/https`；`reqwest::Client` 复用（timeout 30s，redirect 最多 5 次，UA 固定
     `DeepRusting/<version>`）；
   - 响应体上限 512 KiB（超过即截断并标注 `truncated: true`）；
   - `text/html` → 正文提取：去 `script/style/nav/header/footer/aside`，标签剥离 + 空白归一化 +
     实体解码（`&amp;` 等常见 8 个），不做完整 HTML 解析；
   - 返回 JSON：`{ "url": …, "status": 200, "content_type": "…", "text": "…", "truncated": false }`；
   - 错误分类：`bad_url` / `http_error` / `timeout` / `too_large` / `unsupported_scheme`。
2. 注册进 `builtin_registry()`（与 fs 并列）；预设 `standard` 里加一行 `tool-web`（`plugin="web_fetch"`），
   `critical=false`（无需默认开启，但用户可显式开）。
3. 安全说明（写进 tool description 与 ARCHITECTURE）：网络访问不经过沙箱；仅 GET；不跟随 `file://`；
   不自动发 POST。
4. 桌面：工具 chip 显示域名；WebFetch 结果在消息里截断展示。

**验收**：
- wiremock：200 HTML → 正文含关键文本、无 `<script>`；302 跟随；404 → `http_error`；超大 body →
  `truncated`；`file://` → `unsupported_scheme`；`http://127.0.0.1:1` → 连接错误信息。
- 工具 schema 出现在 `ToolSpecs`，预设加载后 `tools.names()` 含 `web_fetch`。
- 既有一切测试通过（无网络依赖的单测：mock server 在测试内起）。

**风险**：正文提取质量（够用即可，别追求 Readability 级）；http2 下载器在 Windows 上偶发卡死
（README 提到），用默认 rustls + `pool_max_idle_per_host(2)`。

**工作量**：0.5–1 人日。**涉及文件**：新 `crates/drust-tools-builtin/src/web_fetch.rs`、`crates/drust-tools-builtin/src/{lib,builtin}.rs`、
`presets/standard.toml`、`Cargo.toml`（若加 `html-escape` 之类依赖需说明）。

**提交建议**：① `feat(tools): web_fetch`；② `feat(presets): tool-web row`。

---

### B9 — workspace diff 卡

**目标**：每轮结束，日志里有一条 `workspace.changed` 事件列出本轮改动的文件（路径/新增/删除行数），
桌面在消息流里渲染 diff 卡；点开看 git diff。

**为什么**：Codex/DSH 的 turn 结束都有「改了什么」的汇总；DeepRusting 目前只有 `present` 的交付物，
用户要自己 `git status`。

**现状证据**：渲染层 `ViewEvent` 无 diff 类型；`deliverable.presented` 只指交付文件；`drust-session`
没有 git 依赖。

**设计**：
1. 新 crate `drust-workspace`（薄）：
   ```rust
   pub struct WorkspaceTracker { root: PathBuf }
   impl WorkspaceTracker {
       pub fn snapshot(&self) -> Snapshot;           // 内存：path → (entry hash? size+mtime)
       pub fn changed_since(&self, before: &Snapshot) -> Vec<FileChange>; // 对比 git status + diff --numstat
   }
   pub struct FileChange { pub path: String, pub status: ChangeStatus, pub additions: u64, pub deletions: u64 }
   ```
   实现用 `git` CLI（不引 git2）：`git status --porcelain=v2 -z`、`git diff --numstat -z HEAD`；
   非 git 仓库 → `Ok(None)`，宿主跳过该事件并 `tracing::debug!`。
   性能预算：小仓库 < 100ms/轮（`git status` 一次 + `git diff --numstat` 一次）。
2. 接线：headless `run_turn_with` 在 `agent.run` 前 `snapshot()`，结束后 `changed_since()` →
   `EventKind::WorkspaceChanged(WorkspaceChangedData { files: Vec<FileChange> })`（free correlation）。
   桌面同样的 turn 驱动路径（`apps/desktop/src-tauri` 的 run 入口）。
3. 投影：`drust-projection` 把 `workspace.changed` 折成 `ViewEvent::WorkspaceDiff`；渲染层新卡片
   （`apps/desktop/ui/src/components/`），点击打开 `git diff -- <path>`（在 Tauri command 里跑）。
4. 不记录完整 patch（体积），只记统计；`--verbose` 时不额外。

**验收**：
- 集成：mock 模型 + 一个 edit_file 工具调用，跑完断言 JSONL 里 `workspace.changed.files` 含该文件、
  additions>0；无 git 仓库时无该事件、无报错。
- 单测：`changed_since` 对新增/修改/删除/重命名（`R` 状态）各一条；快照与 git 输出不一致时以 git 为准。
- 桌面：`cargo test -p drust-desktop`；手动跑一轮看卡片（截图放 `docs/`）。

**风险**：`git` 不在 PATH（返回 None，不阻塞）；大仓库 `git status` 慢（加 1s 超时，超时跳过并
`tracing::warn!`）；桌面 ui 打包（`npm run build` 先于 tauri build）。

**工作量**：1.5 人日。**涉及文件**：新 `crates/drust-workspace/`、`Cargo.toml`、`crates/drust-session/src/event.rs`、
`crates/drust-projection/src/`、`crates/drust-headless/src/run.rs`、`apps/desktop/src-tauri/src/lib.rs`、
`apps/desktop/ui/src/components/…`、`docs/ARCHITECTURE.md`。

**提交建议**：① `feat(workspace): git snapshot tracker`；② `feat(session): workspace.changed event`；
③ `feat(desktop): workspace diff card`。

---

### B10 — 定时任务（schedule）

**目标**：桌面端可以创建定时任务（「每天早上 9 点跑一次这个 prompt」）；到点自动开新会话运行，
记录 fired 事件，支持暂停/删除。

**为什么**：`TODOS.md` N8；DSH 有 crontab 式任务（`ctx.timer` 之上）；DeepRusting 目前只能手动开跑。

**现状证据**：桌面 backend 无调度模块；`TODOS.md` N8 只写了一行；`team` 有 timer 用法但无调度表。

**设计**：
1. `apps/desktop/src-tauri/src/schedule.rs`：
   ```rust
   pub struct ScheduleEntry { pub id: String, pub prompt: String, pub preset: String,
                              pub cwd: String, pub every: Option<u64 /*secs*/>, pub at: Option<String /*"09:00"*/>,
                              pub paused: bool, pub last_fired: Option<i64>, pub next_at: Option<i64> }
   ```
   存储 `<data>/schedules.json`（原子写）；ticker 每 30s：读表 → 到点 → 开新会话（`Origin::Schedule`）→
   后台 `run_turn_with`（不得阻塞 ticker）→ 写 `schedule.fired` 事件 → 更新 `last_fired/next_at`。
   错过多次：只补一次（记录 `missed: n`）。
2. `Origin` 增加 `Schedule`（`crates/drust-session` 的 origin 枚举）；`session.started` 带来源。
3. Tauri commands：`schedule_list/create/update/delete/pause`；UI 在设置页加「定时任务」面板
   （列表 + 新建表单 + 暂停/删除）。
4. 事件：`EventKind::ScheduleFired(ScheduleFiredData { schedule, session, missed })`（free correlation）。
5. 时区：全部 UTC 存储与计算；UI 显示本地时间。时间解析用 `chrono`（workspace 已有？没有则加，需说明）。

**验收**：
- 单测：`next_at` 计算（every 与 at 两种）；暂停不触发；missed 计数；
- 集成：把 `every` 设为 2s、ticker 设 100ms（测试注入），跑 5s 断言恰好 2 次 fired、每次一个新会话。
- 桌面 UI 可增删改；重启后 `schedules.json` 恢复。

**风险**：桌面后台运行（窗口关闭时是否继续？决定：仅应用运行时调度，退出即停，文档写明）；
ticker 与长任务并发（tokio::spawn，独立任务）；重复触发（fired 前先写 `last_fired` 防抖）。

**工作量**：1.5 人日。**涉及文件**：`apps/desktop/src-tauri/src/{lib,schedule}.rs`、`crates/drust-session/src/event.rs`（Origin/ScheduleFired）、
`apps/desktop/ui/src/`（设置页）、`docs/ARCHITECTURE.md`。

**提交建议**：① `feat(schedule): persisted schedules and ticker`；② `feat(desktop): schedule panel`。

---

## 5. 建议执行顺序

1. **B1**（2d）：provider 注册表先到位，后面 B2 的 factory 表能直接复用 `ProviderRegistry`。
2. **B2a**（3d）：预设行 + runtime 工厂 + headless 收缩。这步做完，四条验收的 1、3 成立。
3. **B3**（1.5d）：契约补全；B2 的 factory 表需要 `BuildEnv` 与错误分类，正好一起打磨。
4. **B4**（1.5d）：事件总线；B3 的 `optional_requires` 让「没有 hook 插件也能跑」自然成立。
5. **B5**（2d）：MCP 管理面；依赖 B2 的 `McpService` 行。
6. **B6**（1d）：子代理进度；依赖 B4 的事件模型（也可独立先做 B6a 广播）。
7. **B7**（1d）：fork/revert；无强依赖，可插队。
8. **B8**（0.5d）：web_fetch；独立。
9. **B9**（1.5d）：workspace diff；依赖 B2 之后的 turn 驱动位置（headless 与桌面各一处）。
10. **B10**（1.5d）：schedule；依赖 B9 的事件/会话惯例。

并行建议：B1 与 B7 可并行；B8 与 B9 可并行；B4 与 B5 可并行（不同 crate）。

## 6. 待拍板决策（默认值，agent 默认按此执行）

| 决策点 | 默认 | 备选 |
|---|---|---|
| B1 anthropic 原生 vs 通用 OpenAI 兼容 | 原生 Messages API（证明 wire 差异真实） | 通用 `openai-compatible`（省 0.5d） |
| B2 runtime 行与 tool 行同文件 | 同文件 + `kind` 字段 | 拆 `presets/runtime.toml`（记为债） |
| B2 headless 是否保留 turn driver | 保留（B2a），B2b 可选 | 整体搬进 runtime |
| B3 schema 校验器 | 自研 120 行（type/required/enum） | 引 `jsonschema` crate |
| B4 veto 同步 vs 异步 | 同步 | 异步（需要 trait 改造） |
| B4 veto 与审批先后 | 审批之后、执行之前 | 审批之前 |
| B5 in-turn 动态增删 MCP | 不做，只做「下一轮生效」 | 共享 `Arc<RwLock<Registry>>`（大改） |
| B6 进度入日志 | 不入（瞬时） | 入（日志膨胀，不推荐） |
| B7 fork 后是否删源 | 不删 | 删（不可接受，日志即事实） |
| B9 git CLI vs git2 | CLI | git2（重依赖） |
| B10 关闭窗口是否继续调度 | 停止（仅运行时） | 常驻后台（需要托盘） |

遇到表中未列的歧义：**先按 DSH 的语义拍板，其次按 Codex，最后按「日志即事实」优先级**；仍不确定
就在任务文档里写 `TODO(agent):` 并停在验收不通过处，不要猜。

## 7. 附录

### 7.1 文件地图

| 关注点 | 位置 |
|---|---|
| kernel 插件契约 | `crates/drust-kernel/src/{plugin,kernel,ctx,bundle}.rs` |
| 预设/层合成 | `crates/drust-presets/src/{preset,tools}.rs`、`presets/standard.toml` |
| runtime 装配 | `crates/drust-runtime/src/{runtime,plugin,config,mcp,prompt}.rs` |
| agent 循环与 hooks | `crates/drust-agent/src/{runner,executor,hooks}.rs` |
| 会话与事件 | `crates/drust-session/src/{event,store}.rs` |
| 投影 | `crates/drust-projection/src/` |
| 工具 | `crates/drust-tools*/`、`crates/drust-tools-builtin/src/` |
| MCP | `crates/drust-mcp/src/` |
| 团队/子代理 | `crates/drust-team/src/` |
| headless | `crates/drust-headless/src/{run,config,stream,hooks,telemetry}.rs` |
| 桌面 | `apps/desktop/src-tauri/src/lib.rs`、`apps/desktop/ui/src/` |

### 7.2 现有服务与事件（写代码前先查）

- 类型化服务：`LlmService`、`ToolsService`、`PolicyService`、`PromptService`（`crates/drust-runtime/src/plugin.rs:32-70`）。
- 事件种类：`crates/drust-session/src/event.rs:579-676`（`name()` 与 `correlation()` 在下方，新增事件三处都要改）。
- 工具结果：`ToolOutcome`（`crates/drust-tools/src/`），`is_error` 字段是渲染依据。

### 7.3 常用命令

```powershell
# 基线
cargo test --workspace --offline
# CI 等价
cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace --offline
# headless 手动跑（mock server 或真 API）
cargo run -p drust-cli -- --base-url http://127.0.0.1:8000/v1 --model my-model run "列一下当前目录的文件"
# 桌面
cd apps/desktop/ui; npm run build; cd ..\..\..; cargo build -p drust-desktop
```

### 7.4 交付节奏

- 每个任务结束在 `TODOS.md` 写一行 `- [x] Bx <一句话> (commit <sha>)`，并删除对应未完成条目。
- 全部 B1–B10 完成后，另起一个 docs 提交：把 `docs/ALIGNMENT-LATEST.md` 的 §3/§4 状态改为
  「已对齐」，并在 README 的能力表加一行链接到本工作单。

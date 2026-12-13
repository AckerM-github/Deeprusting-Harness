/** DeepRusting — Bridge 的 Mock 实现：纯内存会话 + timer 驱动的假流式事件。
 * 用途是浏览器/file:// 预览与 e2e，不读写磁盘、不发网络请求。
 * 与 Tauri 实现同接口；行为上故意保留缺口（审批无法真正放行、窗口操作无效），
 * 预览就能看到这些分支的真实表现。URL 带 ?mock=chat 时默认打开内置示例会话。
 */

import type {
  ApprovalRequestPayload,
  Bridge,
  CompactionMarker,
  PluginInventory,
  PluginPatch,
  PluginRow,
  QuestionAnswerPayload,
  QuestionAsked,
  RunInfo,
  ScheduleChange,
  ScheduleEntry,
  ScheduleInput,
  SearchHit,
  SearchResults,
  SessionLoad,
  SessionSummary,
  SettingsPatch,
  SettingsView,
  TurnEvent,
  TurnEventEnvelope,
  TurnReason,
  TurnResult,
  TurnSubmitOptions,
  UsageSummary,
  WireMessage,
} from "../types";

/** 内存会话；hidden 的子会话（agent team 成员）不列进侧栏，但可以 sessionLoad。 */
type MockSession = SessionSummary & { cwd: string; hidden?: boolean };
type DraftSession = SessionSummary & { draft: true; cwd: string };

/** 假回复里那次工具调用的形态。 */
interface MockReplyTool {
  name: string;
  arguments: string;
  content: string;
  isError: boolean;
  durationMs: number;
}

/** 一次假回复的脚本：思考、开场、一次工具调用、收尾。 */
interface MockReply {
  reasoning: string;
  intro: string;
  tool: MockReplyTool;
  outro: string;
}

/** Mock 的全部持久数据；键是 sessionId。 */
interface MockStore {
  sessions: MockSession[];
  messages: Record<string, WireMessage[]>;
  compactions: Record<string, CompactionMarker[]>;
  projections: Record<string, Record<string, unknown>>;
}

/** 流式脚本的一步；delay 是执行后到下一步的等待毫秒。 */
interface MockStep {
  fn: () => void;
  delay?: number;
}

/** 正在跑的一轮；cancel 会立刻收尾并发 turn_finished。 */
interface MockRun {
  runId: string;
  startedAt: number;
  title?: string;
  kind: "user" | "schedule";
  scheduleId?: string;
  cancel: () => void;
}

/* 旧页面避免在字符串里写反引号，用 fromCharCode 拼代码围栏；保持一致。 */
const BT3 = String.fromCharCode(96, 96, 96);
const BT1 = String.fromCharCode(96);

/** 行内代码；用 BT1 拼出来保持和旧页面一致。 */
function q(text: string): string {
  return BT1 + text + BT1;
}

/** 代码围栏；body 传数组时按行拼接。 */
function fence(lang: string, body: string | string[]): string {
  const text = Array.isArray(body) ? body.join("\n") : body;
  return BT3 + lang + "\n" + text + "\n" + BT3;
}

function draftSession(id?: string): DraftSession {
  return {
    id: id || "draft-" + Date.now(),
    title: null,
    cwd: "",
    createdAt: Math.floor(Date.now() / 1000),
    messageCount: 0,
    lastSeq: 0,
    draft: true,
  };
}

function mockNowSeconds(): number {
  return Math.floor(Date.now() / 1000);
}

/* 当前窗口相对 UTC 的偏移秒数（东正西负），与 Rust 侧 utcOffsetSecs 同口径。 */
function mockLocalOffsetSecs(): number {
  return -new Date().getTimezoneOffset() * 60;
}

/* 下一次触发：有 at 就按记录时区找最近的墙上时刻，否则从现在起算一个间隔。 */
function mockNextAt(
  everySecs: number | null,
  at: string | null,
  base: number,
  utcOffsetSecs?: number | null,
): number {
  if (at) {
    const parts = at.split(":");
    const hour = Math.min(23, Math.max(0, Number(parts[0]) || 0));
    const minute = Math.min(59, Math.max(0, Number(parts[1]) || 0));
    const offset = hour * 3600 + minute * 60;
    /* at 是「该偏移时区下的墙上时间」：先把 now 换算到那个时区的墙上秒数，对齐当天再换回 epoch。 */
    const tz = utcOffsetSecs ?? 0;
    const wall = base + tz;
    const dayStart = wall - (((wall % 86400) + 86400) % 86400);
    const candidate = dayStart + offset - tz;
    return candidate > base ? candidate : candidate + 86400;
  }
  return base + (everySecs && everySecs > 0 ? everySecs : 3600);
}

/* 与 Rust 侧的 checked_cadence 同口径：prompt 必填、间隔与每日时刻二选一；间隔型不记偏移。 */
function mockCadence(input: ScheduleInput): {
  prompt: string;
  everySecs: number | null;
  at: string | null;
  utcOffsetSecs: number | null;
} {
  const prompt = String(input.prompt ?? "").trim();
  if (!prompt) throw new Error("a schedule needs a prompt");
  const everySecs = input.everySecs == null ? null : Number(input.everySecs);
  const at = input.at == null || String(input.at).trim() === "" ? null : String(input.at).trim();
  if (everySecs == null && at == null) {
    throw new Error("a schedule needs an interval or a time of day");
  }
  if (everySecs != null && (!Number.isFinite(everySecs) || everySecs <= 0)) {
    throw new Error("the interval must be a positive number of seconds");
  }
  if (at != null && !/^([01][0-9]|2[0-3]):[0-5][0-9]$/.test(at)) {
    throw new Error("a time of day must look like HH:MM");
  }
  return {
    prompt,
    everySecs,
    at,
    /* 缺省按 UTC 解释；间隔型忽略带进来的偏移。 */
    utcOffsetSecs: everySecs == null && at != null ? input.utcOffsetSecs ?? null : null,
  };
}

/** 搜索片段：命中处前后各留 40 字，超出部分用省略号。 */
function mockSnippet(text: string, query: string): string {
  const source = String(text || "");
  const needle = String(query || "");
  const at = source.toLowerCase().indexOf(needle.toLowerCase());
  if (at < 0) return source.slice(0, 90);
  const from = Math.max(0, at - 40);
  const to = Math.min(source.length, at + needle.length + 40);
  return (from > 0 ? "…" : "") + source.slice(from, to) + (to < source.length ? "…" : "");
}

function mockDay(offsetDays: number): string {
  const date = new Date(Date.now() - offsetDays * 86400000);
  return date.toISOString().slice(0, 10);
}

/** 把文本切成 size 个字符一片，模拟流式 delta。 */
function chunks(text: string, size: number): string[] {
  const chars = Array.from(String(text));
  const step = size || 4;
  const out: string[] = [];
  for (let i = 0; i < chars.length; i += step) {
    out.push(chars.slice(i, i + step).join(""));
  }
  return out;
}

/** 构造内置演示数据：一个空会话、一个多轮技术对话、三个 agent team 子会话。 */
/** 预览用的插件清单。行顺序与 standard 预设一致，config 形状与 Rust 侧 schema 对齐。 */
const mockPlugins: PluginRow[] = [
  {
    id: "tool-fs",
    plugin: "fs",
    kind: "tool",
    critical: true,
    config: { allowed_paths: [] },
    schema: {
      type: "object",
      properties: { allowed_paths: { type: "array", items: { type: "string" } } },
      additionalProperties: false,
    },
  },
  {
    id: "tool-shell",
    plugin: "shell",
    kind: "tool",
    critical: true,
    config: { require_approval: true, timeout_secs: 120 },
    schema: {
      type: "object",
      properties: {
        require_approval: { type: "boolean" },
        timeout_secs: { type: "integer", minimum: 1, maximum: 600 },
      },
      additionalProperties: false,
    },
  },
  {
    id: "runtime-provider",
    plugin: "provider",
    kind: "runtime",
    critical: true,
    config: null,
    schema: null,
  },
  {
    id: "runtime-telemetry",
    plugin: "telemetry",
    kind: "runtime",
    critical: false,
    config: null,
    schema: null,
  },
];

/** 每次调用都返回新对象，避免调用方改到 fixture 本身。 */
function mockPluginInventory(): PluginInventory {
  return {
    preset: "standard",
    rows: mockPlugins.map((row) => ({ ...row })),
    report: { applied: mockPlugins.map((row) => row.id), skipped: [], error: null },
  };
}
function buildMockStore(): MockStore {
  const base = mockNowSeconds();
  const sessions: MockSession[] = [];
  const messages: Record<string, WireMessage[]> = {};

  function record(id: string, list: WireMessage[]): void {
    messages[id] = list;
    const last = list.length ? list[list.length - 1] : null;
    sessions.push({
      id,
      title: list.length ? list[0].text.slice(0, 24) : null,
      createdAt: list.length ? list[0].createdAt ?? base - 3600 : base - 3600,
      messageCount: list.length,
      lastSeq: last ? last.seq ?? 0 : 0,
      cwd: "D:/Code/deeprusting",
    });
  }

  record("mock-empty", []);
  sessions[0].title = null;
  sessions[0].createdAt = base - 120;

  const chat: WireMessage[] = [
    {
      role: "user",
      text: "我在 apps/desktop/src/commands.rs 里加了 " + q("session_list") + "，前端 invoke 一直报 command not found。是我漏了什么？",
      createdAt: base - 26 * 3600,
    },
    {
      role: "assistant",
      reasoning: "先按常见顺序排查：注册、命名转换、初始化开关。不要一上来就怀疑路由层。",
      text: [
        "先排查三件事：命令是否注册进 " + q("invoke_handler") + "、参数名是否和前端一致、以及页面里是否真的拿到了 " + q("core.invoke") + "。",
        "",
        "按这个顺序看：",
        "",
        "1. **注册**：" + q("tauri::generate_handler!") + " 里必须出现命令名，拼错一个字母就只会得到 not found。",
        "2. **命名**：Tauri 默认做 camelCase 转换，" + q("sessionId") + " 对应 Rust 侧的 " + q("session_id") + "。",
        "3. **初始化**：" + q("tauri.conf.json") + " 需要 " + q("withGlobalTauri: true") + "，否则 " + q("window.__TAURI__") + " 是 undefined。",
        "",
        "一个能跑通的最小写法：",
        "",
        fence("rust", [
          "#[tauri::command]",
          "async fn session_list(state: State<'_, AppState>) -> Result<Vec<SessionSummary>, String> {",
          "    state.sessions.list().map_err(|e| e.to_string())",
          "}",
        ]),
        "",
        "把它加进 " + q("generate_handler!") + "，重启 dev 进程即可。",
      ].join("\n"),
      createdAt: base - 26 * 3600 + 20,
      usage: { inputTokens: 1180, outputTokens: 342 },
      durationMs: 4400,
    },
    {
      role: "user",
      text: "那 " + q("Channel") + " 的事件顺序呢？会不会和 " + q("turn_submit") + " 的返回值打架？",
      createdAt: base - 25 * 3600,
    },
    {
      role: "assistant",
      text: "先看一眼现在的实现，再回答顺序问题。",
      toolCalls: [
        {
          id: "call-read-1",
          name: "read_file",
          arguments: '{"path":"apps/desktop/src/commands.rs","offset":1,"limit":40}',
        },
        {
          id: "call-grep-1",
          name: "grep",
          arguments: '{"pattern":"Channel<","path":"crates/"}',
        },
      ],
      createdAt: base - 25 * 3600 + 12,
    },
    {
      role: "tool",
      toolCallId: "call-read-1",
      text: [
        "  1  use tauri::ipc::Channel;",
        "  2  use tauri::State;",
        "  3",
        "  4  #[tauri::command]",
        "  5  pub async fn turn_submit(",
        "  6      state: State<'_, AppState>,",
        "  7      session_id: String,",
        "  8      prompt: String,",
        "  9      on_event: Channel<TurnEvent>,",
        " 10  ) -> Result<TurnResult, String> {",
        " 11      state.agent.run(session_id, prompt, on_event).await",
        " 12  }",
      ].join("\n"),
      isError: false,
      createdAt: base - 25 * 3600 + 14,
    },
    {
      role: "tool",
      toolCallId: "call-grep-1",
      text: "crates/deeprusting-core/src/agent/event.rs:42: pub fn channel(&self) -> Channel<TurnEvent> {\ncrates/deeprusting-core/src/agent/event.rs:58: type EventSink = Channel<TurnEvent>;",
      isError: false,
      createdAt: base - 25 * 3600 + 15,
    },
    {
      role: "assistant",
      reasoning: "确认了 channel 是单向有界队列，turn_submit 的 future 在回合结束时才 resolve，两者不冲突。",
      text: [
        "不会打架，但要按事件流建模：",
        "",
        "- " + q("turn_started") + " 一定先到，" + q("turn_finished") + " 一定最后到，中间的事件顺序就是模型产出的顺序。",
        "- " + q("turn_submit") + " 返回的 Promise 在回合结束后才 resolve，它的 " + q("finalText") + " 是兜底用的，不是用来驱动 UI 的。",
        "- 只以事件为准更新界面，Promise 只用来处理传输层异常。",
        "",
        "所以建议是：**事件流负责渲染，返回值负责收尾**。",
      ].join("\n"),
      createdAt: base - 25 * 3600 + 40,
      usage: { inputTokens: 2043, outputTokens: 168 },
      durationMs: 2900,
    },
    {
      role: "user",
      text: "继续。顺便把 abort 的交互也补上。",
      createdAt: base - 24 * 3600,
    },
    {
      role: "assistant",
      reasoning: "中止要两边配合：前端进入 aborting 并禁用输入，后端在被取消时补发 turn_finished，否则前端会一直转圈。",
      text: [
        "中止要从两个方向同时做，否则会留下半截流：",
        "",
        "1. 前端：发送按钮切成「停止」，调用 " + q("turn_abort") + "，本地进入 aborting 状态，直到收到 " + q("turn_finished") + " 且 " + q("reason.kind === 'aborted'") + " 才复位。",
        "2. Rust：" + q("turn_abort") + " 里把本次 run 的取消令牌置位，流循环在下一个 " + q("select!") + " 分支退出，并补发一条 " + q("turn_finished") + "。",
        "",
        fence("js", [
          "async function submit(prompt) {",
          "  const ch = new Channel();",
          "  ch.onmessage = (ev) => handleTurnEvent(ev);",
          '  return invoke("turn_submit", { sessionId, prompt, onEvent: ch });',
          "}",
        ]),
        "",
        "注意 " + q("onEvent") + " 必须是真正的 " + q("Channel") + " 实例，传函数会被序列化失败。",
      ].join("\n"),
      createdAt: base - 24 * 3600 + 30,
      usage: { inputTokens: 2410, outputTokens: 296 },
      durationMs: 3600,
    },
  ];

  chat.forEach((message, index) => {
    message.seq = index + 1;
  });
  record("mock-chat", chat);
  sessions[1].title = "Tauri 命令没有被调用";

  /* agent team 演示：taskId 就是子会话 id。子会话不列进侧栏，但 sessionLoad
   * 能找到它们，所以 mock 里点击「子代理」行也走完整的会话加载流程。 */
  const teamIds = {
    contract: "session-1f4c8b2e-6a3d-4f5b-9c0e-7d2a4b6c8e01",
    inspector: "session-9b7d3c5a-2e8f-4a6b-b1c4-5d9e0f2a3b02",
    panel: "session-4e2a6c8f-1b3d-4c5e-a7f9-0b2d4f6a8c03",
  };
  const teamTasks = [
    {
      taskId: teamIds.contract,
      title: "梳理 projections 数据契约",
      status: "completed",
      assignee: "sub-arch",
      detail: null,
      handoffs: [
        {
          from: "mock-chat",
          to: teamIds.contract,
          note: "把 todos / deliverables / tasks 三份投影整理成同一套字段约定",
          result: true,
          resultDetail: "契约已合入：taskId 即子会话 id",
        },
      ],
    },
    {
      taskId: teamIds.inspector,
      title: "实现 Inspector 子代理 section",
      status: "completed",
      assignee: "sub-ui",
      detail: null,
      handoffs: [
        {
          from: "mock-chat",
          to: teamIds.inspector,
          note: "状态点、handoff 文案与点击打开子会话",
          result: true,
          resultDetail: null,
        },
      ],
    },
    {
      taskId: teamIds.panel,
      title: "补齐 TaskPanel 子代理 section",
      status: "running",
      assignee: "sub-ui",
      detail: "正在按待办 / 交付文件的头样式对齐",
      handoffs: [
        {
          from: "mock-chat",
          to: teamIds.panel,
          note: "正在对齐头部样式与行高，完成后回传截图",
          result: null,
          resultDetail: null,
        },
      ],
    },
  ];
  const childSessions: Array<{ id: string; title: string; messages: WireMessage[] }> = [
    {
      id: teamIds.contract,
      title: "梳理 projections 数据契约",
      messages: [
        { role: "user", text: "把 todos / deliverables / tasks 三份投影整理成同一套字段约定，输出给主会话。" },
        {
          role: "assistant",
          text: "已整理：taskId 即子会话 id，handoffs[].from 是父会话、to 是子会话；resultDetail 用于回传失败原因。字段全部保持 camelCase。",
          usage: { inputTokens: 862, outputTokens: 128 },
        },
      ],
    },
    {
      id: teamIds.inspector,
      title: "实现 Inspector 子代理 section",
      messages: [
        { role: "user", text: "在检查器里加一个「子代理」section，只在 tasks 非空时渲染。" },
        {
          role: "assistant",
          text: "已完成：状态点是 running 蓝/脉冲、completed 绿、failed 红、cancelled / pending 灰；运行中的行带 spinner，handoff 的 note 单行省略、resultDetail 失败时标红。点击整行走 dr:open-session。",
          usage: { inputTokens: 1324, outputTokens: 256 },
        },
      ],
    },
    {
      id: teamIds.panel,
      title: "补齐 TaskPanel 子代理 section",
      messages: [
        { role: "user", text: "任务面板也加「子代理」section，头样式和待办 / 交付文件一致。" },
        {
          role: "assistant",
          text: "正在做：复用 task-section-title + meta 的写法，行只留状态点、标题和缩短的会话 id；点行同样打开子会话。",
          usage: { inputTokens: 946, outputTokens: 132 },
        },
      ],
    },
  ];
  childSessions.forEach((child) => {
    child.messages.forEach((message, index) => {
      message.seq = index + 1;
    });
    record(child.id, child.messages);
    const added = sessions[sessions.length - 1];
    added.title = child.title;
    added.hidden = true;
  });

  return {
    sessions,
    messages,
    compactions: {
      "mock-chat": [{ id: "cmp-1", covered: 9, summaryTokens: 1843, afterSeq: 6 }],
    },
    projections: {
      "mock-chat": { tasks: teamTasks },
    },
  };
}

/** 按用户输入拼一段看起来合理的假回复；只取前 24 字做引用，避免脚本太长。 */
function buildReply(prompt: string): MockReply {
  const trimmed = String(prompt || "").replace(/\s+/g, " ").trim();
  const short = trimmed.length > 24 ? trimmed.slice(0, 24) + "……" : trimmed;
  return {
    reasoning:
      "用户的问题是关于「" + short + "」。先确认上下文在哪一层，能读文件就先读一个最小片段，然后再给结论；不需要读太多，减少来回。",
    intro:
      "收到。关于「" + short + "」，我会先定位再动手，避免改到不该改的地方。",
    tool: {
      name: "read_file",
      arguments: '{"path":"crates/deeprusting-core/src/agent/turn.rs","offset":1,"limit":36}',
      content: [
        "  1  pub struct TurnRunner {",
        "  2      session: Arc<Session>,",
        "  3      cancel: CancellationToken,",
        "  4  }",
        "  5",
        "  6  impl TurnRunner {",
        "  7      pub async fn run(&self, prompt: String) -> Result<TurnOutput> {",
        "  8          let mut stream = self.session.messages(prompt).await?;",
        "  9          while let Some(delta) = stream.next().await {",
        " 10              self.emit(delta)?;",
        " 11          }",
        " 12          Ok(stream.finish())",
        " 13      }",
        " 14  }",
      ].join("\n"),
      isError: false,
      durationMs: 412,
    },
    outro: [
      "",
      "看完了，结论有三条：",
      "",
      "- 事件推送应该在 " + q("emit") + " 里做一次，不要在 UI 层再补一遍，否则会出现重复气泡。",
      "- 取消令牌要在每次 " + q("run") + " 开始时新建，不能复用上一轮的。",
      "- 失败时优先补 " + q("turn_finished") + "，让前端从运行态退出，再展示错误条。",
      "",
      "需要我直接把这三处改动写进 " + q("turn.rs") + " 吗？",
    ].join("\n"),
  };
}

/**
 * 创建内存版 Bridge。
 * 所有状态活在闭包里；每次 createBridge 得到独立的一份，刷新页面即重置。
 * @returns 与 Tauri 桥同接口、kind 为 mock 的实现
 */
export function createMockBridge(): Bridge {
  const store = buildMockStore();
  /* 并行轮次：key 是 sessionId；不同会话可以同时跑，同一会话只允许一轮。 */
  const active = new Map<string, MockRun>();
  /* 全局事件总线：turnSubmit 产生的每条事件同时以 { sessionId, event } 广播，
   * 与 Tauri 后端的 turn-event 对齐；App 靠它更新非当前会话的视图。 */
  const turnEventListeners = new Set<(envelope: TurnEventEnvelope) => void>();
  const approvalListeners = new Set<(payload: ApprovalRequestPayload) => void>();
  const questionListeners = new Set<(payload: QuestionAsked) => void>();
  /* 演示审批/提问的等待表：id -> 回传决定后继续脚本。 */
  const pendingApprovals = new Map<string, (allowed: boolean) => void>();
  const pendingQuestions = new Map<string, (answer: QuestionAnswerPayload) => void>();
  let runCounter = 0;
  let seqCounter = 1000;

  /* mock 设置镜像 Rust SettingsView，包括「来自环境变量」标记，预览里能看到同样的 UI。 */
  const settings: SettingsView = {
    dataDir: 'C:\\Users\\you\\.deeprusting',
    baseUrl: "https://api.deepseek.com",
    model: "deepseek-chat",
    apiKeySet: true,
    system: "",
    askShell: true,
    sandbox: "workspace-write",
   asyncAgents: true,
    planMode: false,
    autoTitle: true,
    compactThreshold: 6000,
    compactKeepRecent: 6,
    compactMinMessages: 4,
   baseUrlFromEnv: false,
    modelFromEnv: false,
  };

  function settingsCopy(): SettingsView {
    return {
      dataDir: settings.dataDir,
      baseUrl: settings.baseUrl,
      model: settings.model,
      apiKeySet: settings.apiKeySet,
      system: settings.system,
      askShell: settings.askShell,
      sandbox: settings.sandbox,
     asyncAgents: settings.asyncAgents,
      planMode: settings.planMode,
      autoTitle: settings.autoTitle,
      compactThreshold: settings.compactThreshold,
      compactKeepRecent: settings.compactKeepRecent,
      compactMinMessages: settings.compactMinMessages,
     baseUrlFromEnv: settings.baseUrlFromEnv,
      modelFromEnv: settings.modelFromEnv,
    };
  }

  /* 预览里的定时任务表：与 Rust 侧一样存 UTC 秒，给一个新的每日任务和一个已暂停的间隔任务。 */
  let scheduleCounter = 0;
  const localOffset = mockLocalOffsetSecs();
  let schedules: ScheduleEntry[] = [
    {
      id: "sch-mock-daily",
      prompt: "总结昨天的工作区改动，并列出今天要跟进的三件事。",
      everySecs: null,
      at: "21:30",
      utcOffsetSecs: localOffset,
      paused: false,
      lastFired: null,
      nextAt: mockNextAt(null, "21:30", mockNowSeconds(), localOffset),
    },
    {
      id: "sch-mock-hourly",
      prompt: "检查后台测试是否全部通过，失败就报告失败用例。",
      everySecs: 3600,
      at: null,
      paused: true,
      lastFired: mockNowSeconds() - 3600,
      nextAt: null,
    },
  ];

  function findSession(id: string): MockSession | null {
    for (const session of store.sessions) {
      if (session.id === id) return session;
    }
    return null;
  }

  /** 找到会话，不存在就建一个草稿占位：允许先提交再落会话。 */
  function ensureSession(id: string): MockSession {
    const found = findSession(id);
    if (found) return found;
    const session = draftSession(id);
    session.cwd = "D:/Code/deeprusting";
    store.sessions.unshift(session);
    if (!store.messages[id]) store.messages[id] = [];
    return session;
  }

  /** 追加消息并维护 seq/messageCount/lastSeq；首条用户消息顺便当标题。 */
  function pushMessage(sessionId: string, message: WireMessage): MockSession {
    const session = ensureSession(sessionId);
    const list = store.messages[sessionId] || (store.messages[sessionId] = []);
    seqCounter += 1;
    message.seq = seqCounter;
    list.push(message);
    session.messageCount = list.length;
    session.lastSeq = seqCounter;
    if (!session.title) {
      const firstUser = list.find((item) => item.role === "user");
      if (firstUser) session.title = firstUser.text.slice(0, 24);
    }
    return session;
  }

  /** 广播一条 turn 事件；回调抛错不能打断 mock 自己。 */
  function publishTurn(sessionId: string, event: TurnEvent): void {
    const envelope: TurnEventEnvelope = { sessionId, event };
    for (const listener of Array.from(turnEventListeners)) {
      try {
        listener(envelope);
      } catch (err) {
        console.error("[mock] turn-event listener threw", err);
      }
    }
  }

  /** 广播演示审批请求；返回是否有 UI 在听（没听就按“拒绝”继续，避免死等）。 */
  function publishApproval(payload: ApprovalRequestPayload): boolean {
    if (approvalListeners.size === 0) return false;
    for (const listener of Array.from(approvalListeners)) {
      try {
        listener(payload);
      } catch (err) {
        console.error("[mock] approval listener threw", err);
      }
    }
    return true;
  }

  /** 广播演示提问；没 UI 在听时按“跳过”继续。 */
  function publishQuestion(payload: QuestionAsked): boolean {
    if (questionListeners.size === 0) return false;
    for (const listener of Array.from(questionListeners)) {
      try {
        listener(payload);
      } catch (err) {
        console.error("[mock] question listener threw", err);
      }
    }
    return true;
  }

  /**
   * 跑一轮假 turn：按脚本逐步 emit 事件，最后 resolve Promise。
   * 关键点：只能有一个 active run；取消时也必须补发 turn_finished，否则 UI 会一直转圈。
   */
  function submit(
    sessionId: string | null,
    prompt: string,
    onEvent: (event: TurnEvent) => void,
  ): Promise<TurnResult> {
    runCounter += 1;
    const targetId = sessionId || "mock-session-" + runCounter;
    const session = ensureSession(targetId);
    const runId = "mock-run-" + runCounter;
    const callId = "mock-call-" + runCounter;
    const reply = buildReply(prompt);
    /* 输入里带“失败/报错/error”时走错误分支，方便预览错误条与 429 提示。 */
    const shouldFail = /失败|报错|error/i.test(String(prompt || ""));
    /* 演示多会话下的审批/提问：提示词里带关键字时先停住，等 UI 回传决定再继续。 */
    const wantsApproval = /审批|approval/i.test(String(prompt || ""));
    const wantsQuestion = /提问|question/i.test(String(prompt || ""));
    let timers: number[] = [];
    let cancelled = false;
    let done = false;
    let waiting = false;
    let text = "";
    let reasoning = "";
    /* 当前这一轮的登记项；finalize 时按引用删除，避免误删同会话的新一轮。 */
    let run: MockRun | null = null;
    let resolveFinish: ((result: TurnResult) => void) | null = null;
    const promise = new Promise<TurnResult>((resolve) => {
      resolveFinish = resolve;
    });

    /** 统一出口：done 之后不再发事件，回调抛错也不能打断 mock 自己。 */
    function emit(event: TurnEvent): void {
      if (done) return;
      try {
        onEvent(event);
      } catch (err) {
        console.error("[mock] onEvent threw", err);
      }
      publishTurn(session.id, event);
    }

    /** 记下 timer，取消时统一清理，避免取消后仍有步骤在跑。 */
    function later(fn: () => void, ms: number): void {
      timers.push(setTimeout(fn, ms));
    }

    function clearTimers(): void {
      timers.forEach((id) => clearTimeout(id));
      timers = [];
    }

    /** 收尾：清 timer、发 turn_finished、resolve Promise；重复调用是 no-op。 */
    function finalize(status: string, reason: TurnReason, finalText?: string): void {
      if (done) return;
      clearTimers();
      if (run && active.get(session.id) === run) active.delete(session.id);
      const body = finalText || text;
      emit({ type: "turn_finished", status, finalText: body, reason });
      done = true;
      if (resolveFinish) resolveFinish({ sessionId: session.id, runId, status, finalText: body });
    }

    /** 成功收尾前把 assistant + tool 两条消息写进内存会话，模拟落盘。 */
    function persist(): void {
      pushMessage(session.id, {
        role: "assistant",
        text,
        reasoning,
        toolCalls: [{ id: callId, name: reply.tool.name, arguments: reply.tool.arguments }],
        createdAt: mockNowSeconds(),
      });
      pushMessage(session.id, {
        role: "tool",
        toolCallId: callId,
        name: reply.tool.name,
        text: reply.tool.content,
        isError: reply.tool.isError,
        createdAt: mockNowSeconds(),
      });
    }

    const steps: MockStep[] = [];

    steps.push({
      fn: () => {
        emit({ type: "turn_started", sessionId: session.id, runId });
      },
    });

    for (const part of chunks(reply.reasoning, 9)) {
      steps.push({
        fn: () => {
          reasoning += part;
          emit({ type: "reasoning_delta", text: part });
        },
      });
    }

    for (const part of chunks(reply.intro, 4)) {
      steps.push({
        fn: () => {
          text += part;
          emit({ type: "text_delta", text: part });
        },
      });
    }

    if (wantsApproval) {
      steps.push({
        fn: () => {
          const approvalId = "mock-approval-" + runCounter;
          const sessionTitle = session.title || String(prompt || "").slice(0, 24) || "新会话";
          const accepted = publishApproval({
            approvalId,
            toolName: "shell",
            arguments: JSON.stringify({ command: "echo mock-approval" }),
            reason: "mock：这是一次演示审批，允许或拒绝都只影响预览。",
            sessionId: session.id,
            sessionTitle,
          });
          if (!accepted) {
            const note = "（预览没有审批 UI，已按拒绝处理。）";
            text += note;
            emit({ type: "text_delta", text: note });
            finalize("aborted", { kind: "blocked", message: "没有人能确认这次工具调用" });
            return;
          }
          waiting = true;
          pendingApprovals.set(approvalId, (allowed) => {
            pendingApprovals.delete(approvalId);
            if (done || cancelled) return;
            waiting = false;
            if (!allowed) {
              const note = "（已拒绝该命令，本轮到此结束。）";
              text += note;
              emit({ type: "text_delta", text: note });
              finalize("aborted", { kind: "blocked", message: "用户拒绝了工具调用" });
              return;
            }
            emit({ type: "text_delta", text: "（已允许命令，继续执行。）" });
            later(runNext, 60);
          });
        },
      });
    }

    if (wantsQuestion) {
      steps.push({
        fn: () => {
          const questionId = "mock-question-" + runCounter;
          const sessionTitle = session.title || String(prompt || "").slice(0, 24) || "新会话";
          const accepted = publishQuestion({
            questionId,
            question: "mock：请选择下一步要做什么（演示提问）。",
            options: ["继续实现", "先补测试", "暂停一下"],
            allowCustom: true,
            sessionId: session.id,
            sessionTitle,
          });
          if (!accepted) {
            const note = "（预览没有提问 UI，已按跳过处理。）";
            text += note;
            emit({ type: "text_delta", text: note });
            return;
          }
          waiting = true;
          pendingQuestions.set(questionId, (answer) => {
            pendingQuestions.delete(questionId);
            if (done || cancelled) return;
            waiting = false;
            const note = answer.dismissed
              ? "（已跳过该问题。）"
              : "（已收到回答：" + (answer.answer || "（空）") + "）";
            text += note;
            emit({ type: "text_delta", text: note });
            later(runNext, 60);
          });
        },
      });
    }

    steps.push({
      fn: () => {
        emit({ type: "tool_call_started", callId, name: reply.tool.name, arguments: reply.tool.arguments });
      },
      delay: 380,
    });

    steps.push({
      fn: () => {
        emit({
          type: "tool_finished",
          callId,
          name: reply.tool.name,
          isError: reply.tool.isError,
          content: reply.tool.content,
          durationMs: reply.tool.durationMs,
        });
      },
      delay: 520,
    });

    for (const part of chunks(reply.outro, 5)) {
      steps.push({
        fn: () => {
          text += part;
          emit({ type: "text_delta", text: part });
        },
      });
    }

    steps.push({
      fn: () => {
        emit({
          type: "assistant_message",
          message: {
            role: "assistant",
            text,
            reasoning,
            toolCalls: [{ id: callId, name: reply.tool.name, arguments: reply.tool.arguments }],
            createdAt: mockNowSeconds(),
          },
        });
      },
    });

    steps.push({
      fn: () => {
        if (shouldFail) {
          emit({ type: "error", message: "mock：上游返回 429（rate limited），重试 2 次后放弃。" });
        }
        emit({
          type: "usage",
          inputTokens: Math.max(48, Math.round(String(prompt || "").length * 1.35)),
          outputTokens: Math.round(text.length * 0.72),
        });
      },
    });

    if (!shouldFail) {
      steps.push({
        fn: () => {
          emit({ type: "compacted", id: "mock-cmp-" + runCounter, covered: 6, summaryTokens: 742 });
        },
      });
    }

    steps.push({
      fn: () => {
        if (shouldFail) {
          finalize("error", { kind: "error", message: "上游返回 429（rate limited）", code: "rate_limited" });
          return;
        }
        persist();
        finalize("completed", { kind: "completed" });
      },
    });

    /** 递归执行下一步；done/cancelled 后立即停，避免取消后继续 emit。 */
    function runNext(): void {
      if (cancelled || done || waiting) return;
      const step = steps.shift();
      if (!step) return;
      step.fn();
      if (steps.length && !done) {
        later(runNext, step.delay ?? 20 + Math.floor(Math.random() * 22));
      }
    }

    /* 同会话同时只允许一轮；不同会话可以并行。 */
    run = {
      runId,
      startedAt: Date.now(),
      kind: "user",
      title: session.title || String(prompt || "").slice(0, 24) || undefined,
      cancel: () => {
        if (done) return;
        cancelled = true;
        clearTimers();
        finalize("aborted", { kind: "aborted", by: "user" });
      },
    };
    active.set(session.id, run);

    later(runNext, 120);

    return promise;
  }

  return {
    kind: "mock",
    label: "Mock 数据",

    settingsGet(): Promise<SettingsView> {
      return Promise.resolve(settingsCopy());
    },

    scheduleList(): Promise<ScheduleEntry[]> {
      return Promise.resolve(schedules.map((schedule) => ({ ...schedule })));
    },

    /* 校验与 Rust 侧一致：必须有 prompt，且 everySecs 与 at 至少给一个。 */
    scheduleCreate(input: ScheduleInput): Promise<ScheduleEntry> {
      let cadence: ReturnType<typeof mockCadence>;
      try {
        cadence = mockCadence(input);
      } catch (err) {
        return Promise.reject(err);
      }
      scheduleCounter += 1;
      const anchor = mockNowSeconds();
      const entry: ScheduleEntry = {
        id: "sch-mock-" + scheduleCounter,
        ...cadence,
        paused: false,
        lastFired: null,
        nextAt: mockNextAt(cadence.everySecs, cadence.at, anchor, cadence.utcOffsetSecs),
      };
      schedules.push(entry);
      return Promise.resolve({ ...entry });
    },

    /* 改写提示词与节奏，并按新节奏重算下次触发；在跑的一轮继续跑完。 */
    scheduleUpdate(id: string, input: ScheduleInput): Promise<ScheduleEntry> {
      const entry = schedules.find((schedule) => schedule.id === id);
      if (!entry) return Promise.reject(new Error("unknown schedule"));
      let cadence: ReturnType<typeof mockCadence>;
      try {
        cadence = mockCadence(input);
      } catch (err) {
        return Promise.reject(err);
      }
      entry.prompt = cadence.prompt;
      entry.everySecs = cadence.everySecs;
      entry.at = cadence.at;
      entry.utcOffsetSecs = cadence.utcOffsetSecs;
      entry.nextAt = mockNextAt(cadence.everySecs, cadence.at, mockNowSeconds(), cadence.utcOffsetSecs);
      return Promise.resolve({ ...entry });
    },

    scheduleToggle(id: string, paused?: boolean | null): Promise<ScheduleEntry> {
      const entry = schedules.find((schedule) => schedule.id === id);
      if (!entry) return Promise.reject(new Error("unknown schedule"));
      entry.paused = typeof paused === "boolean" ? paused : !entry.paused;
      entry.nextAt = entry.paused
        ? null
        : mockNextAt(entry.everySecs, entry.at, mockNowSeconds(), entry.utcOffsetSecs);
      return Promise.resolve({ ...entry });
    },

    scheduleDelete(id: string): Promise<boolean> {
      const before = schedules.length;
      schedules = schedules.filter((schedule) => schedule.id !== id);
      return Promise.resolve(schedules.length !== before);
    },

    /* 预览里没有真正的后台轮：只有被标记成 running 时才报告取消成功。 */
    scheduleCancel(id: string): Promise<boolean> {
      const entry = schedules.find((schedule) => schedule.id === id);
      if (!entry || !entry.running) return Promise.resolve(false);
      entry.running = false;
      return Promise.resolve(true);
    },

    /* 预览没有后台 ticker，事件永远不会发生；与审批事件一样给 no-op 订阅。 */
    onSchedulesChanged(_handler: (change: ScheduleChange) => void): Promise<() => void> {
      return Promise.resolve(() => {});
    },

    onSessionsChanged(_handler: () => void): Promise<() => void> {
      return Promise.resolve(() => {});
    },

    /* 侧栏只显示有消息、非 hidden 的会话，按创建时间倒序。 */
    sessionList(): Promise<SessionSummary[]> {
      return Promise.resolve(
        store.sessions
          .filter((session) => session.messageCount > 0 && !session.hidden)
          .slice()
          .sort((a, b) => b.createdAt - a.createdAt)
          .map((session) => ({
            id: session.id,
            title: session.title,
            createdAt: session.createdAt,
            messageCount: session.messageCount,
            lastSeq: session.lastSeq,
          })),
      );
    },

    sessionLoad(sessionId: string): Promise<SessionLoad | null> {
      const session = findSession(sessionId);
      if (!session) return Promise.resolve(null);
      return Promise.resolve({
        id: session.id,
        title: session.title,
        cwd: session.cwd || "D:/Code/deeprusting",
        createdAt: session.createdAt,
        lastSeq: session.lastSeq,
        messages: (store.messages[sessionId] || []).slice(),
        compactions: (store.compactions[sessionId] || []).slice(),
        /* 只有示例会话带 projections；子会话像真实 projector 未产出时一样是空的。 */
        projections: store.projections[sessionId] || {},
      });
    },

    newSession(): Promise<DraftSession> {
      const session = draftSession("draft-" + Date.now());
      session.cwd = "D:/Code/deeprusting";
      return Promise.resolve(session);
    },

    /**
     * 选择启动时打开的会话：?mock=chat 优先开有消息的示例会话；
     * 否则找空会话展示 hero；都没有则返回 null，让 App 开本地草稿。
     */
    pickInitialSession(sessions: SessionSummary[]): string | null {
      let wantChat = false;
      try {
        wantChat = /[?&]mock=chat\b/.test(window.location.search || "");
      } catch {
        wantChat = false;
      }
      if (wantChat) {
        for (const session of sessions) {
          if (session.messageCount > 0) return session.id;
        }
      }
      for (const session of sessions) {
        if (session.messageCount === 0) return session.id;
      }
      /* 列表里没有空会话：让 App 打开本地 draft，首次预览看到 hero / 空状态。 */
      return null;
    },

    turnSubmit(options: TurnSubmitOptions): Promise<TurnResult> {
      return submit(options.sessionId, options.prompt, options.onEvent);
    },

    /* 传 sessionId 只中止那一个会话；不传则中止内存里所有在跑的轮次。 */
    turnAbort(sessionId?: string): Promise<{ aborted: boolean }> {
      const ids = sessionId === undefined ? Array.from(active.keys()) : active.has(sessionId) ? [sessionId] : [];
      if (!ids.length) return Promise.resolve({ aborted: false });
      for (const id of ids) {
        const run = active.get(id);
        if (!run) continue;
        active.delete(id);
        run.cancel();
      }
      return Promise.resolve({ aborted: true });
    },

    /* 正在跑的轮次：多会话并行时侧栏与检查器据此画运行指示。 */
    turnRunning(): Promise<RunInfo[]> {
      const runs: RunInfo[] = [];
      for (const [sessionId, run] of active) {
        runs.push({
          sessionId,
          runId: run.runId,
          title: run.title,
          startedAt: run.startedAt,
          kind: run.kind,
          scheduleId: run.scheduleId,
        });
      }
      return Promise.resolve(runs);
    },

    /** 订阅内存总线上的 turn 事件（含后台会话），返回取消订阅函数。 */
    listenTurnEvents(handler: (envelope: TurnEventEnvelope) => void): Promise<() => void> {
      turnEventListeners.add(handler);
      return Promise.resolve(() => {
        turnEventListeners.delete(handler);
      });
    },

    settingsSet(patch: SettingsPatch): Promise<SettingsView> {
      if (typeof patch.baseUrl === "string") {
        settings.baseUrl = patch.baseUrl.trim() || settings.baseUrl;
        settings.baseUrlFromEnv = false;
      }
      if (typeof patch.model === "string") {
        settings.model = patch.model.trim() || settings.model;
        settings.modelFromEnv = false;
      }
      if (typeof patch.system === "string") settings.system = patch.system;
      if (typeof patch.askShell === "boolean") settings.askShell = patch.askShell;
      if (patch.sandbox === "read-only" || patch.sandbox === "workspace-write" || patch.sandbox === "danger-full-access") {
        settings.sandbox = patch.sandbox;
      }
     if (typeof patch.asyncAgents === "boolean") settings.asyncAgents = patch.asyncAgents;
      if (typeof patch.planMode === "boolean") settings.planMode = patch.planMode;
      if (typeof patch.autoTitle === "boolean") settings.autoTitle = patch.autoTitle;
      /* 阈值 0 合法（关闭压缩）；保留条数与最少条数照 Rust 侧同样夹取。 */
      if (typeof patch.compactThreshold === "number" && Number.isFinite(patch.compactThreshold)) {
        settings.compactThreshold = Math.max(0, Math.floor(patch.compactThreshold));
      }
      if (typeof patch.compactKeepRecent === "number" && Number.isFinite(patch.compactKeepRecent)) {
        settings.compactKeepRecent = Math.min(50, Math.max(1, Math.floor(patch.compactKeepRecent)));
      }
      if (typeof patch.compactMinMessages === "number" && Number.isFinite(patch.compactMinMessages)) {
        settings.compactMinMessages = Math.min(20, Math.max(1, Math.floor(patch.compactMinMessages)));
      }
      if (typeof patch.apiKey === "string" && patch.apiKey.trim() !== "") settings.apiKeySet = true;
      return Promise.resolve(settingsCopy());
    },

    /* 演示审批：找到待决项就回传决定；找不到报「没有待处理请求」（不会静默放行）。 */
    decideApproval(_sessionId: string, approvalId: string, allowed: boolean): Promise<boolean> {
      const resolver = pendingApprovals.get(approvalId);
      if (!resolver) return Promise.resolve(false);
      resolver(!!allowed);
      return Promise.resolve(true);
    },

    onApprovalRequested(handler: (payload: ApprovalRequestPayload) => void): Promise<() => void> {
      approvalListeners.add(handler);
      return Promise.resolve(() => {
        approvalListeners.delete(handler);
      });
    },

    /* 演示提问：找到待决问题就回传回答；找不到报「没有待处理问题」。 */
    questionAnswer(payload: QuestionAnswerPayload): Promise<boolean> {
      const resolver = pendingQuestions.get(payload.questionId);
      if (!resolver) return Promise.resolve(false);
      resolver(payload);
      return Promise.resolve(true);
    },

    onQuestionAsked(handler: (question: QuestionAsked) => void): Promise<() => void> {
      questionListeners.add(handler);
      return Promise.resolve(() => {
        questionListeners.delete(handler);
      });
    },

    /* 删除会话同时清掉消息与压缩标记，避免残留数据把已删会话“复活”。 */
    sessionDelete(sessionId: string): Promise<boolean> {
      const index = store.sessions.findIndex((session) => session.id === sessionId);
      if (index < 0) return Promise.reject(new Error("unknown session"));
      store.sessions.splice(index, 1);
      delete store.messages[sessionId];
      delete store.compactions[sessionId];
      return Promise.resolve(true);
    },

    /* 标题限制与 Rust 侧一致：非空、最长 60 个字符（按字符数不是字节数）。 */
    sessionRename(sessionId: string, title: string): Promise<boolean> {
      const trimmed = String(title ?? "").trim();
      if (!trimmed) return Promise.reject(new Error("a session title cannot be empty"));
      if (Array.from(trimmed).length > 60) {
        return Promise.reject(new Error("a session title cannot be longer than 60 characters"));
      }
      const session = findSession(sessionId);
      if (!session) return Promise.reject(new Error("unknown session"));
      session.title = trimmed;
      return Promise.resolve(true);
    },

    usageSummary(): Promise<UsageSummary> {
      return Promise.resolve({
    totals: { runs: 12, input_tokens: 48213, output_tokens: 6412, cost_usd: 0.8312, unpriced_runs: 0 },
        by_session: [],
        by_day: [
          { date: mockDay(2), runs: 3, input_tokens: 12040, output_tokens: 1512, cost_usd: 0.1988 },
          { date: mockDay(1), runs: 5, input_tokens: 18890, output_tokens: 2704, cost_usd: 0.3261 },
          { date: mockDay(0), runs: 4, input_tokens: 17283, output_tokens: 2196, cost_usd: 0.3063 },
        ],
        by_model: [],
        skipped_lines: 0,
      });
    },

    /* 线性扫描所有消息；多取一条用来判断是否 truncated。 */
    sessionSearch(query: string, limit?: number): Promise<SearchResults> {
      const needle = String(query ?? "").trim();
      const maxHits = limit == null ? 20 : limit;
      if (!needle) return Promise.resolve({ query: "", sessions_matched: 0, hits: [], truncated: false });
      const hits: SearchHit[] = [];
      const matched: Record<string, boolean> = {};
      for (const session of store.sessions) {
        const list = store.messages[session.id] || [];
        for (let j = 0; j < list.length && hits.length < maxHits + 1; j += 1) {
          const message = list[j];
          const text = String(message.text || "");
          if (!text.toLowerCase().includes(needle.toLowerCase())) continue;
          matched[session.id] = true;
          hits.push({
            session_id: session.id,
            title: session.title,
            seq: message.seq || j + 1,
            role: message.role,
            snippet: mockSnippet(text, needle),
            matches: 1,
          });
        }
      }
      const truncated = hits.length > maxHits;
      return Promise.resolve({
        query: needle,
        sessions_matched: Object.keys(matched).length,
        hits: truncated ? hits.slice(0, maxHits) : hits,
        truncated,
      });
    },

    /* 预览里保存插件配置只改内存；Rust 侧会落 plugins.toml 并在下一轮生效。 */
    pluginsGet(): Promise<PluginInventory> {
      return Promise.resolve(mockPluginInventory());
    },

    pluginsSet(patches: PluginPatch[]): Promise<PluginInventory> {
      for (const patch of patches) {
        const row = mockPlugins.find((item) => item.id === patch.id);
        if (row) row.config = patch.config;
      }
      return Promise.resolve(mockPluginInventory());
    },

    /* 浏览器预览没有可驱动的 OS 窗口：按钮仍可点，但什么都不发生。 */
    windowControl(): Promise<boolean> {
      return Promise.resolve(false);
    },

    windowIsMaximized(): Promise<boolean> {
      return Promise.resolve(false);
    },

    windowStartDrag(): Promise<void> {
      return Promise.resolve();
    },
  };
}

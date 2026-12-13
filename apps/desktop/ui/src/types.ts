/** bridge / store / 组件共用的 wire 类型与视图类型。
 * 除特别标注外，Rust 侧送来的结构都是 camelCase；telemetry 与搜索命令仍用 snake_case，
 * 因此这些结构保留自己的字段名，不在前端做统一转换。
 * 这里只有类型，没有运行时代码：改字段时必须同步 apps/desktop/src 的序列化结构。
 */

/** 一条消息的说话方；developer 用于运行时注入的开发者消息。 */
export type Role = "user" | "assistant" | "tool" | "system" | "developer";

/** 一次 LLM 调用的 token 用量；来自 provider 的 usage，缺失时整块为空。 */
export interface WireUsage {
  /** 输入（含缓存命中）token 数。 */
  inputTokens: number;
  /** 输出 token 数。 */
  outputTokens: number;
}

/** LLM 请求的工具调用；arguments 是未解析的 JSON 字符串（原样展示与回放）。 */
export interface WireToolCall {
  id: string;
  name: string;
  /** JSON 文本，可能被截断或非法，展示前不假设可解析。 */
  arguments: string;
}

/** 日志里的一条消息（落盘事实的 wire 形态）；seq 是会话内递增序号，createdAt 由 toMillis 归一化。 */
export interface WireMessage {
  role: Role;
  text: string;
  /** 思维链文本；只有部分 provider 会给出。 */
  reasoning?: string;
  toolCalls?: WireToolCall[];
  /** 工具消息用来指回发起它的 assistant tool call。 */
  toolCallId?: string;
  /** 工具名；主要给独立 tool 消息（找不到 owner 时）展示。 */
  name?: string;
  isError?: boolean;
  /** fold 补出来的修复占位（该调用没有留下结果）；渲染成中性的「已停止」。 */
  repair?: boolean;
  /** 事件时间戳，秒或毫秒由 store.toMillis 归一。 */
  createdAt?: number;
  /** 会话内消息序号，用于把压缩标记插到正确位置。 */
  seq?: number;
  usage?: WireUsage | null;
  /** 该条消息耗时（毫秒）；assistant 消息上的汇总值。 */
  durationMs?: number | null;
}

/** 上下文压缩标记：覆盖了前 covered 条消息，摘要占 summaryTokens。 */
export interface CompactionMarker {
  id: string;
  /** 被压缩掉的消息条数。 */
  covered: number;
  /** 摘要本身的 token 数。 */
  summaryTokens: number;
  /** 压缩发生在该 seq 之后；缺省表示插在末尾。 */
  afterSeq?: number;
}

/** 会话列表项；createdAt 是 epoch 秒（Rust 侧按秒存储）。 */
export interface SessionSummary {
  id: string;
  /** 自动起标题生成前为 null。 */
  title: string | null;
  /** 会话工作目录；列表接口可能不返回。 */
  cwd?: string;
  createdAt: number;
  /** 消息条数（摘要口径，不是 token 数）。 */
  messageCount: number;
  /** 最后一条事件的 seq，用于判断日志是否比视图新。 */
  lastSeq: number;
}

/** session_load 的完整载荷：渲染一个会话所需的一切都由它推导。 */
export interface SessionLoad {
  id: string;
  title: string | null;
  cwd: string;
  createdAt: number;
  lastSeq: number;
  messages: WireMessage[];
  /** 压缩标记；旧日志可能没有。 */
  compactions?: CompactionMarker[];
  /** 投影注册表输出，键是投影名（如 tasks）；UI 只读不改。 */
  projections?: Record<string, unknown>;
}

/** 子任务状态；与 Rust 侧 team 状态机一一对应。 */
export type SubagentTaskStatus = "running" | "completed" | "failed" | "cancelled" | "pending";

/** 一次任务交接：父会话把子任务交给子会话执行，并可带上结果。 */
export interface SubagentHandoff {
  /** 发起交接的会话（通常是父会话）。 */
  from: string;
  /** 实际执行子任务的子会话。 */
  to: string;
  /** 交接说明，可为空。 */
  note: string | null;
  /** 该交接是否已经产出结果；null 表示尚未结束。 */
  result: boolean | null;
  resultDetail: string | null;
}

/** `projections.tasks` 中的一项：agent team 的可见性数据，taskId 就是子会话 id。 */
export interface SubagentTask {
  taskId: string;
  title: string;
  status: SubagentTaskStatus;
  /** 负责的 agent 名；未分派时为 null。 */
  assignee: string | null;
  detail: string | null;
  handoffs: SubagentHandoff[];
}

/** 沙箱级别；与 Rust `SandboxMode` 的 wire 名称一一对应。 */
export type SandboxLevel = "read-only" | "workspace-write" | "danger-full-access";

export interface SettingsView {
  /** 会话与配置的落盘目录（展示用，不由 UI 拼接）。 */
  dataDir: string;
  baseUrl: string;
  model: string;
  /** 只回传是否已配置 key，绝不回传明文。 */
  apiKeySet: boolean;
  system: string;
  /** shell 命令是否需要审批。 */
  askShell: boolean;
  sandbox: SandboxLevel;
  /** 是否启用异步子代理。 */
  asyncAgents: boolean;
  planMode: boolean;
  /** 新会话首次回复后是否让模型顺手起标题。 */
  autoTitle: boolean;
  /** 自动压缩的触发阈值（token）；0 表示关闭。 */
  compactThreshold: number;
  /** 压缩时保留的最近消息条数。 */
  compactKeepRecent: number;
  /** 少于这么多条消息就不压缩。 */
  compactMinMessages: number;
  /** baseUrl 是否来自环境变量：来自环境时只能提示、不能直接用 UI 覆盖。 */
  baseUrlFromEnv: boolean;
  modelFromEnv: boolean;
}

/** settings_set 只提交发生变化的字段；缺省字段保持原值。 */
export interface SettingsPatch {
  baseUrl?: string;
  model?: string;
  apiKey?: string;
  system?: string;
  askShell?: boolean;
  sandbox?: SandboxLevel;
  asyncAgents?: boolean;
  planMode?: boolean;
  autoTitle?: boolean;
  /** 0 表示关闭自动压缩。 */
  compactThreshold?: number;
  compactKeepRecent?: number;
  compactMinMessages?: number;
}


/* ------------------------------------------------------------ 插件 -- */

/** 一条插件行：来自预设合并后的层，工具行带 JSON Schema。 */
export interface PluginRow {
  id: string;
  plugin: string;
  /** tool / runtime。 */
  kind: string;
  critical: boolean;
  config: unknown;
  /** 工具行的配置 schema；运行时行为 null。 */
  schema: unknown;
}

/** 工具行的装配预检：哪些应用了、哪些跳过了、失败原因。 */
export interface PluginReport {
  applied: string[];
  skipped: string[];
  error: string | null;
}

/** plugins_get 的返回。 */
export interface PluginInventory {
  preset: string;
  rows: PluginRow[];
  report: PluginReport;
}

/** 一条待写回的插件补丁。 */
export interface PluginPatch {
  id: string;
  config: unknown;
}
/** 一条定时提示词，由桌面外壳持久化；所有时间都是 epoch 秒。 */
export interface ScheduleEntry {
  id: string;
  prompt: string;
  /** 间隔秒数；按每日 at 触发时为 null。 */
  everySecs: number | null;
  /** 每日触发的墙上时间 `HH:MM`；按间隔触发时为 null。 */
  at: string | null;
  /** `at` 所用的时区偏移（秒，东正西负）；缺省表示 UTC。 */
  utcOffsetSecs?: number | null;
  paused: boolean;
  /** 上次触发时间（epoch 秒）；从未触发为 null。 */
  lastFired: number | null;
  /** 下次触发时间（epoch 秒）；暂停为 null。 */
  nextAt: number | null;
  /** 后台轮正在跑这个任务；只随 schedule_list 返回，从不落盘。 */
  running?: boolean;
}

/** schedule_create / schedule_update 的输入；everySecs 与 at 二选一。 */
export interface ScheduleInput {
  prompt: string;
  everySecs?: number | null;
  /** 每日触发的墙上时间 `HH:MM`，与 utcOffsetSecs 一起解释。 */
  at?: string | null;
  /** `at` 所在的时区偏移（秒）；缺省按 UTC 解释。 */
  utcOffsetSecs?: number | null;
}

/** 后台定时轮的状态变化，随 `schedules-changed` 事件到达。 */
export interface ScheduleChange {
  /** started：后台轮刚开始；finished：已收尾并写好触发日志。 */
  phase: "started" | "finished";
  /** 任务 id。 */
  schedule: string;
  /** 本轮新建的会话 id；出错或还没建会话时缺省。 */
  session?: string;
  /** 这一轮的错误信息；成功时缺省。 */
  error?: string;
  /** 触发来源；后台定时轮固定 schedule。 */
  source: string;
}

/** 用量汇总的总计；金额单位美元，未定价模型的成本按 0 计。 */
export interface UsageTotals {
  runs: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  /** 模型不在价目表里的运行次数；这些运行的成本按 0 计。 */
  unpriced_runs: number;
}

/** 按会话聚合的用量；first_ts/last_ts 是 epoch 秒。 */
export interface UsageSession {
  session_id: string;
  runs: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  first_ts: number;
  last_ts: number;
}

/** 按天聚合的用量；date 是 UTC 日期字符串。 */
export interface UsageDay {
  date: string;
  runs: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
}

/** 按 provider/model 聚合的用量。 */
export interface UsageModel {
  provider: string;
  model: string;
  runs: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
}

/** usage_summary 的完整返回；skipped_lines 是解析失败被跳过的日志行数。 */
export interface UsageSummary {
  totals: UsageTotals;
  by_session: UsageSession[];
  by_day: UsageDay[];
  by_model: UsageModel[];
  skipped_lines: number;
}

/** 会话搜索的一条命中；snippet 是带上下文的片段，matches 是该会话命中次数。 */
export interface SearchHit {
  session_id: string;
  title: string | null;
  /** 命中的消息序号。 */
  seq: number;
  role: string;
  snippet: string;
  matches: number;
}

/** session_search 的返回；truncated 表示结果被条数上限截断。 */
export interface SearchResults {
  query: string;
  /** 命中的会话数（不是命中消息数）。 */
  sessions_matched: number;
  hits: SearchHit[];
  truncated: boolean;
}

/** 审批请求：来自 Rust 侧广播，UI 只负责展示并回传 allowed。 */
export interface ApprovalRequestPayload {
  /** 发起这次审批的会话；后台会话的审批也走同一个对话框。 */
  sessionId: string;
  /** 会话标题；可能为空，UI 用短 id 兜底。 */
  sessionTitle?: string | null;
  approvalId: string;
  toolName: string;
  /** 工具参数的 JSON 文本，原样展示。 */
  arguments: string;
  /** 为什么需要审批；可缺省。 */
  reason?: string | null;
}

/** agent 通过 ask_user_question 提的一个问题。 */
export interface QuestionAsked {
  /** 提这个问题的会话；后台会话的问题也会排队到同一个对话框。 */
  sessionId: string;
  /** 会话标题；可能为空，UI 用短 id 兜底。 */
  sessionTitle?: string | null;
  questionId: string;
  question: string;
  options: string[];
  allowCustom: boolean;
}

/** 窗口对问题的回答；dismissed 表示用户跳过。 */
/** 窗口对本轮提问的回答；dismissed 表示用户跳过。 */
export interface QuestionAnswerPayload {
  /** 这个回答属于哪个会话（后端按会话路由）。 */
  sessionId: string;
  questionId: string;
  answer?: string;
  dismissed?: boolean;
}

/** 一轮结束的原因；UI 据此决定提示条与 status。 */
export type TurnReason =
  | { kind: "completed" }
  | { kind: "aborted"; by?: string; message?: string }
  | { kind: "error"; message?: string; code?: string }
  | { kind: "max_steps"; limit: number }
  | { kind: "max_tokens"; limit?: number }
  | { kind: "blocked"; message?: string };

/** 当前一轮的运行状态；aborting 是已请求中止、等后端收尾。 */
export type TurnStatus = "idle" | "running" | "aborting" | "done" | "error";

/** 一轮开始；续跑时 runId 可能变化。 */
export interface TurnStartedEvent {
  type: "turn_started";
  sessionId?: string;
  runId?: string;
}

/** 流式 turn 事件；这些只是传输，不是事实，落盘后的 session_load 才是。 */
export type TurnEvent =
  | TurnStartedEvent
  | { type: "text_delta"; text: string }
  | { type: "reasoning_delta"; text: string }
  | { type: "assistant_message"; message: WireMessage }
  | { type: "tool_call_started"; callId: string; name: string; arguments: string }
  | { type: "tool_finished"; callId: string; name: string; isError: boolean; content: string; durationMs?: number | null }
  | { type: "usage"; inputTokens: number; outputTokens: number }
  | { type: "compacted"; id: string; covered: number; summaryTokens: number }
  | { type: "turn_finished"; status: string; finalText?: string; reason?: TurnReason }
  | { type: "error"; message: string };

/** turn_submit 的返回值；只作兜底，页面以流式事件为准。 */
export interface TurnResult {
  sessionId?: string;
  runId?: string;
  status?: string;
  finalText?: string;
}

/** 提交一轮的参数；onEvent 在同一轮内按到达顺序回调。 */
export interface TurnSubmitOptions {
  sessionId: string | null;
  prompt: string;
  onEvent: (event: TurnEvent) => void;
}

/** 正在跑的一轮（turn_running 的数组元素）；title 可能为空。 */
export interface RunInfo {
  sessionId: string;
  runId?: string;
  title?: string;
  /** 开始时间（毫秒时间戳）。 */
  startedAt: number;
  kind: "user" | "schedule";
  scheduleId?: string;
}

/** turn-event 的载荷：把「哪条会话」和原样的 turn 事件一起送过来。 */
export interface TurnEventEnvelope {
  sessionId: string;
  event: TurnEvent;
}

/** 桥接接口：一套接口两套实现（Tauri IPC / 内存 Mock），组件只依赖它。 */
export interface Bridge {
  kind: "tauri" | "mock";
  label: string;
  settingsGet(): Promise<SettingsView>;
  sessionList(): Promise<SessionSummary[]>;
  sessionLoad(id: string): Promise<SessionLoad | null>;
  newSession(): Promise<SessionSummary & { draft: true }>;
  pickInitialSession(sessions: SessionSummary[]): string | null;
  turnSubmit(options: TurnSubmitOptions): Promise<TurnResult>;
  /** 中止某一轮；省略 sessionId 表示中止当前前台会话。 */
  turnAbort(sessionId?: string): Promise<{ aborted: boolean }>;
  /** 列出正在跑的会话轮（含后台轮）。 */
  turnRunning(): Promise<RunInfo[]>;
  /** 订阅统一的 turn 事件流（含后台会话）；返回取消订阅函数。 */
  listenTurnEvents(handler: (envelope: TurnEventEnvelope) => void): Promise<() => void>;
  settingsSet(patch: SettingsPatch): Promise<SettingsView>;
  sessionDelete(id: string): Promise<boolean>;
  sessionRename(id: string, title: string): Promise<boolean>;
  usageSummary(): Promise<UsageSummary>;
  sessionSearch(query: string, limit?: number): Promise<SearchResults>;
  decideApproval(sessionId: string, approvalId: string, allowed: boolean): Promise<boolean>;
  onApprovalRequested(handler: (payload: ApprovalRequestPayload) => void): Promise<() => void>;
  questionAnswer(payload: QuestionAnswerPayload): Promise<boolean>;
  onQuestionAsked(handler: (question: QuestionAsked) => void): Promise<() => void>;
  windowControl(action: "minimize" | "toggle-maximize" | "close"): Promise<boolean>;
  windowIsMaximized(): Promise<boolean>;
  windowStartDrag(): Promise<void>;
  scheduleList(): Promise<ScheduleEntry[]>;
  scheduleCreate(input: ScheduleInput): Promise<ScheduleEntry>;
  /** 改写任务提示词与节奏；id 不存在时报错。 */
  scheduleUpdate(id: string, input: ScheduleInput): Promise<ScheduleEntry>;
  scheduleToggle(id: string, paused?: boolean | null): Promise<ScheduleEntry>;
  scheduleDelete(id: string): Promise<boolean>;
  /** 取消正在跑的这一轮；true 表示确实打断了一个在跑的后台轮。 */
  scheduleCancel(id: string): Promise<boolean>;
  /** 订阅后台轮状态变化；返回取消订阅函数。 */
  onSchedulesChanged(handler: (change: ScheduleChange) => void): Promise<() => void>;
  /** 订阅「后台轮新建了会话」，侧栏需要刷新；返回取消订阅函数。 */
  onSessionsChanged(handler: () => void): Promise<() => void>;
  pluginsGet(): Promise<PluginInventory>;
  /** 提交改过的插件配置；返回写回之后的新清单。 */
  pluginsSet(patches: PluginPatch[]): Promise<PluginInventory>;
}

/* ---------------------------------------------------------- 视图状态 -- */

/** 当前打开的会话引用；draft=true 表示还没落盘的新会话。 */
export interface SessionRef {
  id: string;
  title: string | null;
  cwd: string;
  createdAt: number;
  lastSeq: number;
  draft: boolean;
}

/** 工具调用的视图状态；running 时 content 还是 null。 */
export interface ToolState {
  /** 日志里带过来的稳定 id；由流式事件构造的工具没有这个字段。 */
  id?: string;
  callId: string;
  name: string;
  arguments: string;
  content: string | null;
  isError: boolean;
  durationMs: number | null;
  status: "running" | "done" | "error";
  /** 这条结果来自 fold 的修复消息（用户中途停止、工具没来得及记录结果）。 */
  repair?: boolean;
}

/** 渲染好的 assistant 块：正文 + 思维链 + 工具列表 + 本轮汇总。 */
export interface AssistantBlock {
  kind: "assistant";
  id: string;
  text: string;
  reasoning: string;
  reasoningSeconds: number;
  tools: ToolState[];
  usage?: WireUsage | null;
  durationMs?: number | null;
  createdAt: number;
}

/** 渲染好的用户消息块。 */
export interface UserBlock {
  kind: "user";
  id: string;
  text: string;
  createdAt: number;
}

/** 渲染好的系统/开发者消息块。 */
export interface SystemBlock {
  kind: "system";
  id: string;
  role: Role;
  text: string;
  createdAt?: number;
}

/** 渲染好的压缩标记块。 */
export interface CompactionBlock {
  kind: "compaction";
  id: string;
  covered: number;
  summaryTokens: number;
}

/** 独立的工具块（找不到所属 assistant 时出现）。 */
export interface ToolBlock extends ToolState {
  kind: "tool";
}

/** transcript 里所有块的可辨识联合。 */
export type Block = AssistantBlock | UserBlock | SystemBlock | CompactionBlock | ToolBlock;

/** 运行中的片段顺序表：文本段与工具段交替，决定流式渲染顺序。 */
export type LiveSegment = { kind: "text"; text: string } | { kind: "tool"; callId: string };

/** 当前一轮的流式缓冲；turn 结束后整块丢弃，正式内容进 blocks。 */
export interface RunState {
  runId: string;
  startedAt: number;
  status: "running" | "aborting";
  reasoning: string;
  firstTextAt: number;
  segments: LiveSegment[];
  tools: Record<string, ToolState>;
  toolOrder: string[];
  flushed: Record<string, boolean>;
  usage: WireUsage | null;
  committed: boolean;
}

/** 顶部错误/警告条。 */
export interface ErrorBar {
  tone: "error" | "warn";
  title: string;
  text: string;
}

/** 一个会话的完整运行态；多会话并行时每个会话各存一份。 */
export interface SessionView {
  blocks: Block[];
  run: RunState | null;
  status: TurnStatus;
  lastUsage: WireUsage | null;
  errorBar: ErrorBar | null;
  projections: Record<string, unknown>;
  /** 是否已经载入过（内存缓存命中后不再 session_load）。 */
  loaded: boolean;
}

/** 搜索面板状态。 */
export interface SearchState {
  query: string;
  hits: SearchHit[];
}

/** 根状态：所有页面组件都从这里取数据。 */
export interface AppState {
  ready: boolean;
  mode: "mock" | "tauri";
  label: string;
  settings: SettingsView | null;
  sessions: SessionSummary[];
  session: SessionRef | null;
  sessionLoaded: boolean;
  blocks: Block[];
  run: RunState | null;
  status: TurnStatus;
  errorBar: ErrorBar | null;
  collapsed: boolean;
  lastUsage: WireUsage | null;
  projections: Record<string, unknown>;
  /** 每个会话各自的视图（含后台会话）；key 是会话 id。 */
  views: Record<string, SessionView>;
  /** 当前会话是不是「首轮还没拿到真实 id」的草稿轮。 */
  draftRun: boolean;
  renaming: string | null;
  searchQuery: string;
  searchLoading: boolean;
  searchResults: SearchState | null;
  searchError: string;
}

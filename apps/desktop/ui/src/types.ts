/* Wire types and view-state types shared by the bridge, the store and the
 * components. Everything the Rust side sends is camelCase; the telemetry and
 * search commands still speak snake_case, so those carry their own types. */

export type Role = "user" | "assistant" | "tool" | "system" | "developer";

export interface WireUsage {
  inputTokens: number;
  outputTokens: number;
}

export interface WireToolCall {
  id: string;
  name: string;
  arguments: string;
}

export interface WireMessage {
  role: Role;
  text: string;
  reasoning?: string;
  toolCalls?: WireToolCall[];
  toolCallId?: string;
  name?: string;
  isError?: boolean;
  createdAt?: number;
  seq?: number;
  usage?: WireUsage | null;
  durationMs?: number | null;
}

export interface CompactionMarker {
  id: string;
  covered: number;
  summaryTokens: number;
  afterSeq?: number;
}

export interface SessionSummary {
  id: string;
  title: string | null;
  cwd?: string;
  createdAt: number;
  messageCount: number;
  lastSeq: number;
}

export interface SessionLoad {
  id: string;
  title: string | null;
  cwd: string;
  createdAt: number;
  lastSeq: number;
  messages: WireMessage[];
  compactions?: CompactionMarker[];
  projections?: Record<string, unknown>;
}

/* `projections.tasks`：agent team 的可见性数据。taskId 就是子会话 id；
 * handoffs[].from 是父会话，to 是实际执行这个子任务的子会话。 */
export type SubagentTaskStatus = "running" | "completed" | "failed" | "cancelled" | "pending";

export interface SubagentHandoff {
  from: string;
  to: string;
  note: string | null;
  result: boolean | null;
  resultDetail: string | null;
}

export interface SubagentTask {
  taskId: string;
  title: string;
  status: SubagentTaskStatus;
  assignee: string | null;
  detail: string | null;
  handoffs: SubagentHandoff[];
}

/** 沙箱级别；与 Rust `SandboxMode` 的 wire 名称一一对应。 */
export type SandboxLevel = "read-only" | "workspace-write" | "danger-full-access";

export interface SettingsView {
  dataDir: string;
  baseUrl: string;
  model: string;
  apiKeySet: boolean;
  system: string;
  askShell: boolean;
  sandbox: SandboxLevel;
  asyncAgents: boolean;
  planMode: boolean;
  baseUrlFromEnv: boolean;
  modelFromEnv: boolean;
}

export interface SettingsPatch {
  baseUrl?: string;
  model?: string;
  apiKey?: string;
  system?: string;
  askShell?: boolean;
  sandbox?: SandboxLevel;
  asyncAgents?: boolean;
  planMode?: boolean;
}

/** One scheduled prompt, as the desktop shell persists it. Times are epoch seconds. */
export interface ScheduleEntry {
  id: string;
  prompt: string;
  /** Repeat interval in seconds; null when this is a daily `at` schedule. */
  everySecs: number | null;
  /** UTC `HH:MM` for a daily schedule; null for an interval. */
  at: string | null;
  paused: boolean;
  lastFired: number | null;
  nextAt: number | null;
}

export interface ScheduleInput {
  prompt: string;
  everySecs?: number | null;
  at?: string | null;
}

export interface UsageTotals {
  runs: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  /** Runs whose model was not in the price table; their cost is 0. */
  unpriced_runs: number;
}

export interface UsageSession {
  session_id: string;
  runs: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
  first_ts: number;
  last_ts: number;
}

export interface UsageDay {
  date: string;
  runs: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
}

export interface UsageModel {
  provider: string;
  model: string;
  runs: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
}

export interface UsageSummary {
  totals: UsageTotals;
  by_session: UsageSession[];
  by_day: UsageDay[];
  by_model: UsageModel[];
  skipped_lines: number;
}

export interface SearchHit {
  session_id: string;
  title: string | null;
  seq: number;
  role: string;
  snippet: string;
  matches: number;
}

export interface SearchResults {
  query: string;
  sessions_matched: number;
  hits: SearchHit[];
  truncated: boolean;
}

export interface ApprovalRequestPayload {
  approvalId: string;
  toolName: string;
  arguments: string;
  reason?: string | null;
}

/** agent 通过 ask_user_question 提的一个问题。 */
export interface QuestionAsked {
  questionId: string;
  question: string;
  options: string[];
  allowCustom: boolean;
}

/** 窗口对问题的回答；dismissed 表示用户跳过。 */
export interface QuestionAnswerPayload {
  questionId: string;
  answer?: string;
  dismissed?: boolean;
}

export type TurnReason =
  | { kind: "completed" }
  | { kind: "aborted"; by?: string; message?: string }
  | { kind: "error"; message?: string; code?: string }
  | { kind: "max_steps"; limit: number }
  | { kind: "max_tokens"; limit?: number }
  | { kind: "blocked"; message?: string };

export type TurnStatus = "idle" | "running" | "aborting" | "done" | "error";

export interface TurnStartedEvent {
  type: "turn_started";
  sessionId?: string;
  runId?: string;
}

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

export interface TurnResult {
  sessionId?: string;
  runId?: string;
  status?: string;
  finalText?: string;
}

export interface TurnSubmitOptions {
  sessionId: string | null;
  prompt: string;
  onEvent: (event: TurnEvent) => void;
}

/** One interface, two implementations (Tauri IPC / in-memory mock). */
export interface Bridge {
  kind: "tauri" | "mock";
  label: string;
  settingsGet(): Promise<SettingsView>;
  sessionList(): Promise<SessionSummary[]>;
  sessionLoad(id: string): Promise<SessionLoad | null>;
  newSession(): Promise<SessionSummary & { draft: true }>;
  pickInitialSession(sessions: SessionSummary[]): string | null;
  turnSubmit(options: TurnSubmitOptions): Promise<TurnResult>;
  turnAbort(): Promise<{ aborted: boolean }>;
  settingsSet(patch: SettingsPatch): Promise<SettingsView>;
  sessionDelete(id: string): Promise<boolean>;
  sessionRename(id: string, title: string): Promise<boolean>;
  usageSummary(): Promise<UsageSummary>;
  sessionSearch(query: string, limit?: number): Promise<SearchResults>;
  decideApproval(approvalId: string, allowed: boolean): Promise<boolean>;
  onApprovalRequested(handler: (payload: ApprovalRequestPayload) => void): Promise<() => void>;
  questionAnswer(payload: QuestionAnswerPayload): Promise<boolean>;
  onQuestionAsked(handler: (question: QuestionAsked) => void): Promise<() => void>;
  windowControl(action: "minimize" | "toggle-maximize" | "close"): Promise<boolean>;
  windowIsMaximized(): Promise<boolean>;
  windowStartDrag(): Promise<void>;
  scheduleList(): Promise<ScheduleEntry[]>;
  scheduleCreate(input: ScheduleInput): Promise<ScheduleEntry>;
  scheduleToggle(id: string, paused?: boolean | null): Promise<ScheduleEntry>;
  scheduleDelete(id: string): Promise<boolean>;
}

/* ---------------------------------------------------------- view state -- */

export interface SessionRef {
  id: string;
  title: string | null;
  cwd: string;
  createdAt: number;
  lastSeq: number;
  draft: boolean;
}

export interface ToolState {
  /** Stable id carried over from the log; absent on tools built from a live stream. */
  id?: string;
  callId: string;
  name: string;
  arguments: string;
  content: string | null;
  isError: boolean;
  durationMs: number | null;
  status: "running" | "done" | "error";
}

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

export interface UserBlock {
  kind: "user";
  id: string;
  text: string;
  createdAt: number;
}

export interface SystemBlock {
  kind: "system";
  id: string;
  role: Role;
  text: string;
  createdAt?: number;
}

export interface CompactionBlock {
  kind: "compaction";
  id: string;
  covered: number;
  summaryTokens: number;
}

export interface ToolBlock extends ToolState {
  kind: "tool";
}

export type Block = AssistantBlock | UserBlock | SystemBlock | CompactionBlock | ToolBlock;

export type LiveSegment = { kind: "text"; text: string } | { kind: "tool"; callId: string };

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

export interface ErrorBar {
  tone: "error" | "warn";
  title: string;
  text: string;
}

export interface SearchState {
  query: string;
  hits: SearchHit[];
}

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
  renaming: string | null;
  searchQuery: string;
  searchLoading: boolean;
  searchResults: SearchState | null;
  searchError: string;
}

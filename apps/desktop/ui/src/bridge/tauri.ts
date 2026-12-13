/* DeepRusting — Tauri 实现：把 window.__TAURI__.core.invoke / Channel 包成 Bridge。
 * 只做调用与最小校验，不引入 @tauri-apps/api：全局对象由 index.ts 收窄后传进来。 */

import type {
  ApprovalRequestPayload,
  Bridge,
  QuestionAnswerPayload,
  QuestionAsked,
  SearchResults,
  ScheduleEntry,
  ScheduleInput,
  SessionLoad,
  SessionSummary,
  SettingsPatch,
  SettingsView,
  TurnEvent,
  TurnResult,
  TurnSubmitOptions,
  UsageSummary,
} from "../types";

/** Tauri IPC 的 Channel 最小形状（真实类在运行时由 core.Channel 提供）。 */
export interface TauriChannel<T> {
  onmessage: (event: T) => void;
}

export type ChannelCtor<T> = new () => TauriChannel<T>;

export type TauriInvoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;

type DraftSession = SessionSummary & { draft: true; cwd: string };

interface TauriEventApi {
  listen(event: string, handler: (event: unknown) => void): Promise<() => void>;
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

function isTurnEvent(value: unknown): value is TurnEvent {
  if (typeof value !== "object" || value === null) return false;
  return typeof (value as { type?: unknown }).type === "string";
}

/** __TAURI__.event 只在处理审批请求时按需读取，保持旧实现的“运行期探测”。 */
function readEventApi(): TauriEventApi | null {
  if (typeof window === "undefined") return null;
  const tauri = (window as unknown as { __TAURI__?: unknown }).__TAURI__;
  if (typeof tauri !== "object" || tauri === null) return null;
  const event = (tauri as { event?: unknown }).event;
  if (typeof event !== "object" || event === null) return null;
  if (typeof (event as { listen?: unknown }).listen !== "function") return null;
  return event as TauriEventApi;
}

function asApprovalPayload(payload: unknown): ApprovalRequestPayload | null {
  if (typeof payload !== "object" || payload === null) return null;
  const candidate = payload as Partial<ApprovalRequestPayload>;
  if (typeof candidate.approvalId !== "string") return null;
  return candidate as ApprovalRequestPayload;
}

/* 事件负载来自 Rust：只信任 questionId，其余字段做最小收窄，坏数据直接丢弃。 */
function asQuestionPayload(payload: unknown): QuestionAsked | null {
  if (typeof payload !== "object" || payload === null) return null;
  const candidate = payload as Partial<QuestionAsked>;
  if (typeof candidate.questionId !== "string") return null;
  return {
    questionId: candidate.questionId,
    question: typeof candidate.question === "string" ? candidate.question : "",
    options: Array.isArray(candidate.options)
      ? candidate.options.filter((option): option is string => typeof option === "string")
      : [],
    allowCustom: !!candidate.allowCustom,
  };
}

export function createTauriBridge(invoke: TauriInvoke, Channel: ChannelCtor<unknown>): Bridge {
  return {
    kind: "tauri",
    label: "Tauri IPC",

    async settingsGet(): Promise<SettingsView> {
      return (await invoke("settings_get")) as SettingsView;
    },

    async sessionList(): Promise<SessionSummary[]> {
      const list = await invoke("session_list");
      return Array.isArray(list) ? (list as SessionSummary[]) : [];
    },

    async sessionLoad(sessionId: string): Promise<SessionLoad | null> {
      const load = await invoke("session_load", { sessionId });
      return (load as SessionLoad | null) ?? null;
    },

    newSession(): Promise<DraftSession> {
      return Promise.resolve(draftSession("draft-" + Date.now()));
    },

    pickInitialSession(sessions: SessionSummary[]): string | null {
      return sessions && sessions.length ? sessions[0].id : null;
    },

    async turnSubmit(options: TurnSubmitOptions): Promise<TurnResult> {
      const channel = new Channel();
      channel.onmessage = (event: unknown) => {
        if (!isTurnEvent(event)) return;
        options.onEvent(event);
      };
      const result = await invoke("turn_submit", {
        sessionId: options.sessionId,
        prompt: options.prompt,
        onEvent: channel,
      });
      return (result as TurnResult | null) || {};
    },

    async turnAbort(): Promise<{ aborted: boolean }> {
      const result = await invoke("turn_abort");
      const value = result as { aborted?: unknown } | null;
      return { aborted: !!(value && value.aborted !== false) };
    },

    async settingsSet(patch: SettingsPatch): Promise<SettingsView> {
      const args: Record<string, unknown> = {};
      if (patch.baseUrl !== undefined) args.baseUrl = patch.baseUrl;
      if (patch.model !== undefined) args.model = patch.model;
      if (patch.apiKey !== undefined) args.apiKey = patch.apiKey;
      if (patch.system !== undefined) args.system = patch.system;
      if (patch.askShell !== undefined) args.askShell = patch.askShell;
      if (patch.sandbox !== undefined) args.sandbox = patch.sandbox;
      if (patch.asyncAgents !== undefined) args.asyncAgents = patch.asyncAgents;
      return (await invoke("settings_set", { patch: args })) as SettingsView;
    },

    async decideApproval(approvalId: string, allowed: boolean): Promise<boolean> {
      const found = await invoke("approval_decide", { approvalId, allowed: !!allowed });
      return !!found;
    },

    onApprovalRequested(handler: (payload: ApprovalRequestPayload) => void): Promise<() => void> {
      const api = readEventApi();
      if (!api) return Promise.resolve(() => {});
      return api
        .listen("approval-requested", (event: unknown) => {
          if (typeof event !== "object" || event === null) return;
          const payload = asApprovalPayload((event as { payload?: unknown }).payload);
          if (payload) handler(payload);
        })
        .catch(() => () => {});
    },

    async questionAnswer(payload: QuestionAnswerPayload): Promise<boolean> {
      const found = await invoke("question_answer", {
        questionId: payload.questionId,
        answer: payload.dismissed ? null : payload.answer ?? "",
        dismissed: !!payload.dismissed,
      });
      return !!found;
    },

    onQuestionAsked(handler: (question: QuestionAsked) => void): Promise<() => void> {
      const api = readEventApi();
      if (!api) return Promise.resolve(() => {});
      return api
        .listen("question-asked", (event: unknown) => {
          if (typeof event !== "object" || event === null) return;
          const payload = asQuestionPayload((event as { payload?: unknown }).payload);
          if (payload) handler(payload);
        })
        .catch(() => () => {});
    },

    async sessionDelete(sessionId: string): Promise<boolean> {
      return (await invoke("session_delete", { sessionId })) as boolean;
    },

    async sessionRename(sessionId: string, title: string): Promise<boolean> {
      return (await invoke("session_rename", { sessionId, title })) as boolean;
    },

    async usageSummary(): Promise<UsageSummary> {
      return (await invoke("usage_summary")) as UsageSummary;
    },

    async sessionSearch(query: string, limit?: number): Promise<SearchResults> {
      const args: Record<string, unknown> = { query };
      if (limit != null) args.limit = limit;
      return (await invoke("session_search", args)) as SearchResults;
    },

    async scheduleList(): Promise<ScheduleEntry[]> {
      const list = await invoke("schedule_list");
      return Array.isArray(list) ? (list as ScheduleEntry[]) : [];
    },

    async scheduleCreate(input: ScheduleInput): Promise<ScheduleEntry> {
      return (await invoke("schedule_create", {
        prompt: input.prompt,
        everySecs: input.everySecs ?? null,
        at: input.at ?? null,
      })) as ScheduleEntry;
    },

    async scheduleToggle(id: string, paused?: boolean | null): Promise<ScheduleEntry> {
      return (await invoke("schedule_toggle", { id, paused: paused ?? null })) as ScheduleEntry;
    },

    async scheduleDelete(id: string): Promise<boolean> {
      return (await invoke("schedule_delete", { id })) as boolean;
    },

    async windowControl(action: "minimize" | "toggle-maximize" | "close"): Promise<boolean> {
      return (await invoke("window_control", { action })) as boolean;
    },

    async windowIsMaximized(): Promise<boolean> {
      try {
        return (await invoke("window_is_maximized")) as boolean;
      } catch {
        return false;
      }
    },

    async windowStartDrag(): Promise<void> {
      try {
        await invoke("window_start_drag");
      } catch {
        /* 窗口拖动失败不应该打断交互 */
      }
    },
  };
}

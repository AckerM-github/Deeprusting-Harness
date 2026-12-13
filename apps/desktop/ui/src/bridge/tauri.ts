/** DeepRusting — Bridge 的 Tauri 实现：把 window.__TAURI__.core.invoke / Channel 包成 Bridge。
 * 只做调用与最小校验，不引入 @tauri-apps/api：全局对象由 index.ts 收窄后传进来。
 * 每个方法对应 apps/desktop/src/commands.rs 里的一条窄语义命令；这里不实现业务规则。
 * 事件负载来自 Rust，可能不完整，所以审批/问题事件都要先收窄再交给上层。 */

import type {
  ApprovalRequestPayload,
  Bridge,
  QuestionAnswerPayload,
  QuestionAsked,
  PluginInventory,
  PluginPatch,
  SearchResults,
  ScheduleChange,
  ScheduleEntry,
  ScheduleInput,
  SessionLoad,
  SessionSummary,
  SettingsPatch,
  SettingsView,
  RunInfo,
  TurnEventEnvelope,
  TurnEvent,
  TurnResult,
  TurnSubmitOptions,
  UsageSummary,
} from "../types";

/** Tauri IPC 的 Channel 最小形状（真实类在运行时由 core.Channel 提供）。 */
export interface TauriChannel<T> {
  onmessage: (event: T) => void;
}

/** core.Channel 的构造器类型；每个 turn 新建一个，避免多次提交共享回调。 */
export type ChannelCtor<T> = new () => TauriChannel<T>;

/** invoke 的最小签名；参数与返回值都是 JSON 可序列化的值。 */
export type TauriInvoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;

/** 草稿会话：还没落盘的本地占位，id 以 draft- 开头，Rust 侧不认识它。 */
type DraftSession = SessionSummary & { draft: true; cwd: string };

/** 只用到 listen 的事件 API 形状；返回取消监听的函数。 */
interface TauriEventApi {
  listen(event: string, handler: (event: unknown) => void): Promise<() => void>;
}

/** 构造草稿会话；createdAt 与 Rust 侧一致用 epoch 秒。 */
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

/** 流式事件只校验 type 字段：真正的字段收窄留给 store 的处理函数。 */
function isTurnEvent(value: unknown): value is TurnEvent {
  if (typeof value !== "object" || value === null) return false;
  return typeof (value as { type?: unknown }).type === "string";
}

/** turn-event 信封只校验 sessionId 与 event.type：字段细节留给 sessions.ts 处理。 */
function asTurnEventEnvelope(payload: unknown): TurnEventEnvelope | null {
  if (typeof payload !== "object" || payload === null) return null;
  const candidate = payload as { sessionId?: unknown; event?: unknown };
  if (typeof candidate.sessionId !== "string") return null;
  if (!isTurnEvent(candidate.event)) return null;
  return { sessionId: candidate.sessionId, event: candidate.event };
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

/** 审批负载只强校验 approvalId；缺它就无法回传决定，直接丢弃。 */
function asApprovalPayload(payload: unknown): ApprovalRequestPayload | null {
  if (typeof payload !== "object" || payload === null) return null;
  const candidate = payload as Partial<ApprovalRequestPayload>;
  if (typeof candidate.approvalId !== "string") return null;
  return {
    approvalId: candidate.approvalId,
    toolName: typeof candidate.toolName === "string" ? candidate.toolName : "",
    arguments: typeof candidate.arguments === "string" ? candidate.arguments : "",
    reason: typeof candidate.reason === "string" ? candidate.reason : null,
    /* 老版本后端没有 sessionId：给空串，App 侧会退回当前打开的会话。 */
    sessionId: typeof candidate.sessionId === "string" ? candidate.sessionId : "",
    sessionTitle: typeof candidate.sessionTitle === "string" ? candidate.sessionTitle : null,
  };
}

/* 定时任务事件只强校验 phase 与 scheduleId：其它字段缺失按缺省处理，坏数据直接丢弃。 */
function asScheduleChange(payload: unknown): ScheduleChange | null {
  if (typeof payload !== "object" || payload === null) return null;
  const candidate = payload as Partial<ScheduleChange>;
  if (candidate.phase !== "started" && candidate.phase !== "finished") return null;
  if (typeof candidate.schedule !== "string") return null;
  return {
    phase: candidate.phase,
    schedule: candidate.schedule,
    session: typeof candidate.session === "string" ? candidate.session : undefined,
    error: typeof candidate.error === "string" ? candidate.error : undefined,
    source: typeof candidate.source === "string" ? candidate.source : "schedule",
  };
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
    sessionId: typeof candidate.sessionId === "string" ? candidate.sessionId : "",
    sessionTitle: typeof candidate.sessionTitle === "string" ? candidate.sessionTitle : null,
  };
}

/**
 * 把 Tauri 的 invoke/Channel 包装成 Bridge。
 * @param invoke Rust 命令调用函数（已绑定到 core）
 * @param Channel 流式事件通道构造器
 * @returns 与 mock 实现同接口的 Bridge，kind 为 tauri
 */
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

    /* 新会话先本地占位，不落盘；首次提交 turn 时 Rust 侧才创建真实会话。 */
    newSession(): Promise<DraftSession> {
      return Promise.resolve(draftSession("draft-" + Date.now()));
    },

    /* 启动时默认打开列表里的第一个（最近的）会话。 */
    pickInitialSession(sessions: SessionSummary[]): string | null {
      return sessions && sessions.length ? sessions[0].id : null;
    },

    /* 每次提交都新建一个 Channel：老 turn 的流可能在 abort 后仍到达，不能串到新 turn。 */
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
      /* 命令的返回值只作兜底，真正的事实以流式事件与日志为准。 */
      return (result as TurnResult | null) || {};
    },

    /* 传 sessionId 只中止那一个会话；缺省沿用旧行为（不带参数）。 */
    async turnAbort(sessionId?: string): Promise<{ aborted: boolean }> {
      const args: Record<string, unknown> = {};
      if (sessionId !== undefined) args.sessionId = sessionId;
      const result = await invoke("turn_abort", args);
      /* 后端可能返回裸布尔或 { aborted }，两种都兼容。 */
      if (typeof result === "boolean") return { aborted: result };
      const value = result as { aborted?: unknown } | null;
      return { aborted: !!(value && value.aborted !== false) };
    },

    /* 正在跑的轮次列表；多会话并行时侧栏/检查器用它画运行指示。 */
    async turnRunning(): Promise<RunInfo[]> {
      const list = await invoke("turn_running");
      if (!Array.isArray(list)) return [];
      const runs: RunInfo[] = [];
      for (const entry of list) {
        if (typeof entry !== "object" || entry === null) continue;
        const candidate = entry as Partial<RunInfo>;
        if (typeof candidate.sessionId !== "string") continue;
        runs.push({
          sessionId: candidate.sessionId,
          runId: typeof candidate.runId === "string" ? candidate.runId : undefined,
          title: typeof candidate.title === "string" ? candidate.title : undefined,
          startedAt: typeof candidate.startedAt === "number" ? candidate.startedAt : Date.now(),
          kind: candidate.kind === "schedule" ? "schedule" : "user",
          scheduleId: typeof candidate.scheduleId === "string" ? candidate.scheduleId : undefined,
        });
      }
      return runs;
    },

    /**
     * 订阅全局 turn 事件：Channel 之外，Rust 会把同一条事件再发一次 turn-event，
     * 后台会话（定时任务、并行提交）因此也能驱动 UI。
     * @returns 取消订阅函数；环境不支持事件监听时返回 noop，不抛错。
     */
    listenTurnEvents(handler: (envelope: TurnEventEnvelope) => void): Promise<() => void> {
      const api = readEventApi();
      if (!api) return Promise.resolve(() => {});
      return api
        .listen("turn-event", (event: unknown) => {
          if (typeof event !== "object" || event === null) return;
          const envelope = asTurnEventEnvelope((event as { payload?: unknown }).payload);
          if (envelope) handler(envelope);
        })
        .catch(() => () => {});
    },

    /* 只传 patch 里真正出现的字段：值为 undefined 的键会被 Tauri 当作显式空值传坏。 */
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

    /* found=false 表示审批已不在待决表里（重复点击或已超时），UI 需按“已处理”收敛。 */
    async decideApproval(sessionId: string, approvalId: string, allowed: boolean): Promise<boolean> {
      const found = await invoke("approval_decide", { sessionId, approvalId, allowed: !!allowed });
      return !!found;
    },

    /**
     * 订阅 Rust 侧广播的审批请求。
     * @returns 取消订阅函数；环境不支持事件监听时返回 noop，不抛错。
     */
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

    /* 跳过（dismissed）时显式传 answer:null，Rust 侧据此区分“没回答”和“空字符串”。 */
    async questionAnswer(payload: QuestionAnswerPayload): Promise<boolean> {
      const found = await invoke("question_answer", {
        sessionId: payload.sessionId,
        questionId: payload.questionId,
        answer: payload.dismissed ? null : payload.answer ?? "",
        dismissed: !!payload.dismissed,
      });
      return !!found;
    },

    /** 订阅 Rust 侧广播的提问事件，返回取消订阅函数。 */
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
        utcOffsetSecs: input.utcOffsetSecs ?? null,
      })) as ScheduleEntry;
    },

    async scheduleUpdate(id: string, input: ScheduleInput): Promise<ScheduleEntry> {
      return (await invoke("schedule_update", {
        id,
        prompt: input.prompt,
        everySecs: input.everySecs ?? null,
        at: input.at ?? null,
        utcOffsetSecs: input.utcOffsetSecs ?? null,
      })) as ScheduleEntry;
    },

    async scheduleToggle(id: string, paused?: boolean | null): Promise<ScheduleEntry> {
      return (await invoke("schedule_toggle", { id, paused: paused ?? null })) as ScheduleEntry;
    },

    async scheduleDelete(id: string): Promise<boolean> {
      return (await invoke("schedule_delete", { id })) as boolean;
    },

    async scheduleCancel(id: string): Promise<boolean> {
      return (await invoke("schedule_cancel", { id })) as boolean;
    },

    /** 订阅后台定时轮的开始/结束；返回取消订阅函数。 */
    onSchedulesChanged(handler: (change: ScheduleChange) => void): Promise<() => void> {
      const api = readEventApi();
      if (!api) return Promise.resolve(() => {});
      return api
        .listen("schedules-changed", (event: unknown) => {
          if (typeof event !== "object" || event === null) return;
          const change = asScheduleChange((event as { payload?: unknown }).payload);
          if (change) handler(change);
        })
        .catch(() => () => {});
    },

    /** 后台轮新建了会话；负载为空，只当刷新信号用。 */
    onSessionsChanged(handler: () => void): Promise<() => void> {
      const api = readEventApi();
      if (!api) return Promise.resolve(() => {});
      return api.listen("sessions-changed", () => handler()).catch(() => () => {});
    },

    async pluginsGet(): Promise<PluginInventory> {
      return (await invoke("plugins_get")) as PluginInventory;
    },

    async pluginsSet(patches: PluginPatch[]): Promise<PluginInventory> {
      return (await invoke("plugins_set", { patches })) as PluginInventory;
    },

    async windowControl(action: "minimize" | "toggle-maximize" | "close"): Promise<boolean> {
      return (await invoke("window_control", { action })) as boolean;
    },

    /* 最大化状态查询失败不致命，按“未最大化”处理即可。 */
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

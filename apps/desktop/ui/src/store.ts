/* View state: a pure reducer over normalised IPC events.
 *
 * This is a direct port of the old zero-build `web/js/state.js`; the shape of
 * every action and every derived block is unchanged, so the components can be
 * ported one at a time and the transcript still renders identically.
 */

import type {
  AppState,
  AssistantBlock,
  Block,
  CompactionBlock,
  CompactionMarker,
  RunState,
  SearchResults,
  SessionLoad,
  SessionRef,
  SessionSummary,
  SettingsView,
  SystemBlock,
  ToolState,
  TurnEvent,
  UserBlock,
  WireMessage,
  WireUsage,
} from "./types";

export function toMillis(value: unknown): number {
  const n = Number(value) || 0;
  if (!n) return Date.now();
  return n < 100000000000 ? n * 1000 : n;
}

export function estimateTokens(text: string): number {
  const source = String(text || "");
  const cjk = (source.match(/[\u3400-\u9fff\u3000-\u303f\uff00-\uffef]/g) || []).length;
  return Math.round(cjk + (source.length - cjk) / 4);
}

export function estimateReasoningSeconds(text: string): number {
  const chars = String(text || "").length;
  if (!chars) return 0;
  return Math.max(1, Math.min(120, Math.round(chars / 26)));
}

function textOf(segments: RunState["segments"]): string {
  let out = "";
  for (const segment of segments) {
    if (segment.kind === "text") out += segment.text;
  }
  return out;
}

function appendDelta(segments: RunState["segments"], text: string): RunState["segments"] {
  const next = segments.slice();
  const last = next[next.length - 1];
  if (last && last.kind === "text") {
    next[next.length - 1] = { kind: "text", text: last.text + text };
  } else {
    next.push({ kind: "text", text });
  }
  return next;
}

export function toolBlock(tool: ToolState): Block {
  return {
    kind: "tool",
    callId: tool.callId,
    name: tool.name,
    arguments: tool.arguments,
    content: tool.content,
    isError: !!tool.isError,
    durationMs: tool.durationMs == null ? null : tool.durationMs,
    status: tool.status || "done",
  };
}

/** Build committed blocks from a session_load payload. */
export function blocksFrom(messages: WireMessage[] | undefined, compactions?: CompactionMarker[]): Block[] {
  const list = Array.isArray(messages) ? messages : [];
  const blocks: Block[] = [];
  const byId: Record<string, AssistantBlock> = {};
  const seqIndex: Record<number, number> = {};

  list.forEach((message, index) => {
    const seq = message.seq;
    if (seq != null) seqIndex[seq] = index;

    if (message.role === "assistant") {
      const tools: ToolState[] = (message.toolCalls || []).map((call) => ({
        callId: call.id,
        name: call.name,
        arguments: call.arguments,
        content: null,
        isError: false,
        durationMs: null,
        status: "done",
      }));
      const block: AssistantBlock = {
        kind: "assistant",
        id: "b" + index,
        text: message.text || "",
        reasoning: message.reasoning || "",
        reasoningSeconds: estimateReasoningSeconds(message.reasoning || ""),
        tools,
        usage: message.usage || null,
        durationMs: message.durationMs != null ? message.durationMs : null,
        createdAt: toMillis(message.createdAt),
      };
      tools.forEach((tool) => {
        byId[tool.callId] = block;
      });
      blocks.push(block);
      return;
    }

    if (message.role === "tool") {
      const owner = message.toolCallId ? byId[message.toolCallId] : null;
      if (owner) {
        owner.tools = owner.tools.map((tool) => {
          if (tool.callId !== message.toolCallId) return tool;
          return {
            callId: tool.callId,
            name: tool.name,
            arguments: tool.arguments,
            content: message.text || "",
            isError: !!message.isError,
            durationMs: null,
            status: message.isError ? "error" : "done",
          };
        });
        return;
      }
      const lone: ToolState & { kind: "tool" } = {
        kind: "tool",
        callId: message.toolCallId || "",
        name: message.name || "tool",
        arguments: "",
        content: message.text || "",
        isError: !!message.isError,
        durationMs: null,
        status: message.isError ? "error" : "done",
      };
      blocks.push(lone);
      return;
    }

    if (message.role === "user") {
      const user: UserBlock = {
        kind: "user",
        id: "b" + index,
        text: message.text || "",
        createdAt: toMillis(message.createdAt),
      };
      blocks.push(user);
      return;
    }

    const system: SystemBlock = {
      kind: "system",
      id: "b" + index,
      role: message.role,
      text: message.text || "",
      createdAt: toMillis(message.createdAt),
    };
    blocks.push(system);
  });

  (Array.isArray(compactions) ? compactions : []).forEach((marker, index) => {
    const block: CompactionBlock = {
      kind: "compaction",
      id: "c" + index,
      covered: marker.covered,
      summaryTokens: marker.summaryTokens,
    };
    const at = marker.afterSeq == null ? undefined : seqIndex[marker.afterSeq];
    if (at == null) {
      blocks.push(block);
      return;
    }
    let insertAt = 0;
    for (let i = 0; i < blocks.length; i += 1) {
      if (blocks[i].id === "b" + at) {
        insertAt = i + 1;
        break;
      }
    }
    blocks.splice(insertAt, 0, block);
  });

  return blocks;
}

export function initialState(): AppState {
  return {
    ready: false,
    mode: "mock",
    label: "Mock",
    settings: null,
    sessions: [],
    session: null,
    sessionLoaded: false,
    blocks: [],
    run: null,
    status: "idle",
    errorBar: null,
    collapsed: false,
    lastUsage: null,
    projections: {},
    renaming: null,
    searchQuery: "",
    searchLoading: false,
    searchResults: null,
    searchError: "",
  };
}

function withRun(state: AppState, patch: Partial<RunState>): AppState {
  if (!state.run) return state;
  return { ...state, run: { ...state.run, ...patch } };
}

function newRun(runId: string, startedAt: number): RunState {
  return {
    runId,
    startedAt,
    status: "running",
    reasoning: "",
    firstTextAt: 0,
    segments: [],
    tools: {},
    toolOrder: [],
    flushed: {},
    usage: null,
    committed: false,
  };
}

function pushUserBlock(state: AppState, text: string): Block[] {
  const block: UserBlock = {
    kind: "user",
    id: "u" + state.blocks.length + "-" + Date.now(),
    text,
    createdAt: Date.now(),
  };
  return state.blocks.concat([block]);
}

function flushTools(state: AppState, run: RunState): AppState {
  let blocks = state.blocks;
  const flushed = { ...run.flushed };
  let changed = false;
  run.segments.forEach((segment) => {
    if (segment.kind !== "tool" || flushed[segment.callId]) return;
    const tool = run.tools[segment.callId];
    if (!tool) return;
    flushed[segment.callId] = true;
    blocks = blocks.concat([toolBlock(tool)]);
    changed = true;
  });
  if (!changed) return state;
  return { ...state, blocks, run: { ...run, flushed } };
}

function commitAssistant(state: AppState): AppState {
  const run = state.run;
  if (!run) return state;
  const next = flushTools(state, run);
  const text = textOf(next.run!.segments);
  if (!text && !next.run!.reasoning) return next;
  const now = Date.now();
  const seconds = next.run!.firstTextAt
    ? Math.max(1, Math.round((next.run!.firstTextAt - next.run!.startedAt) / 1000))
    : estimateReasoningSeconds(next.run!.reasoning);
  const block: AssistantBlock = {
    kind: "assistant",
    id: "a" + now,
    text,
    reasoning: next.run!.reasoning,
    reasoningSeconds: seconds,
    tools: [],
    createdAt: now,
  };
  return {
    ...next,
    blocks: next.blocks.concat([block]),
    run: { ...next.run!, segments: [], committed: true },
  };
}

function finishRun(state: AppState, event: Extract<TurnEvent, { type: "turn_finished" }>): AppState {
  const run = state.run;
  if (!run) return state;
  const reason = event.reason || { kind: "completed" as const };
  const status = event.status || (reason.kind === "completed" ? "completed" : reason.kind);
  let next = run.segments.some((segment) => segment.kind === "tool") ? flushTools(state, run) : state;

  if (!next.run!.committed && textOf(next.run!.segments)) {
    next = commitAssistant(next);
  }

  const durationMs = Math.max(0, Date.now() - next.run!.startedAt);
  let blocks = next.blocks.slice();
  if (next.run!.usage) {
    for (let i = blocks.length - 1; i >= 0; i -= 1) {
      if (blocks[i].kind === "assistant") {
        blocks[i] = { ...(blocks[i] as AssistantBlock), usage: next.run!.usage, durationMs };
        break;
      }
    }
  }

  const patch: Partial<AppState> = {
    blocks,
    run: null,
    status: status === "completed" ? "done" : "error",
    lastUsage: next.run!.usage || next.lastUsage,
  };

  if (reason.kind === "error") {
    patch.errorBar = { tone: "error", title: "本轮执行失败", text: reason.message || event.finalText || "未知错误" };
  } else if (reason.kind === "blocked") {
    patch.errorBar = { tone: "warn", title: "本轮被拦截", text: reason.message || "请求未通过安全策略。" };
  } else if (reason.kind === "max_steps") {
    patch.errorBar = {
      tone: "warn",
      title: "达到步数上限",
      text: "已到 " + reason.limit + " 步上限，本轮结束。可以继续发一条消息让它接着做。",
    };
  } else if (reason.kind === "max_tokens") {
    patch.errorBar = {
      tone: "warn",
      title: "达到 token 上限",
      text: "本轮 token 预算（" + (reason.limit ?? 0) + "）已用尽，结果可能不完整。",
    };
  } else if (reason.kind === "aborted") {
    patch.status = "idle";
    patch.blocks = blocks.concat([{ kind: "system", id: "stop-" + Date.now(), role: "system", text: "已停止（用户中止本轮）" }]);
  }
  return { ...next, ...patch };
}

function handleTurnEvent(state: AppState, event: TurnEvent): AppState {
  if (!event || typeof event.type !== "string") return state;

  switch (event.type) {
    case "turn_started": {
      if (!state.run) return { ...state, status: "running" };
      return withRun(state, { runId: event.runId || state.run.runId });
    }

    case "text_delta": {
      if (!state.run || typeof event.text !== "string" || !event.text) return state;
      const run = state.run;
      return withRun(state, {
        segments: appendDelta(run.segments, event.text),
        firstTextAt: run.firstTextAt || Date.now(),
      });
    }

    case "reasoning_delta": {
      if (!state.run || typeof event.text !== "string") return state;
      return withRun(state, {
        reasoning: state.run.reasoning + event.text,
        firstTextAt: state.run.firstTextAt || Date.now(),
      });
    }

    case "assistant_message": {
      const message = event.message || ({} as WireMessage);
      if (!state.run) return state;
      const committed = commitAssistant(state);
      if (committed === state) return state;
      const blocks = committed.blocks.slice();
      for (let i = blocks.length - 1; i >= 0; i -= 1) {
        if (blocks[i].kind === "assistant") {
          const block = blocks[i] as AssistantBlock;
          blocks[i] = {
            ...block,
            text: message.text || block.text,
            reasoning: message.reasoning || block.reasoning,
          };
          break;
        }
      }
      return { ...committed, blocks };
    }

    case "tool_call_started": {
      if (!state.run) return state;
      const callId = event.callId;
      if (!callId) return state;
      const tools = { ...state.run.tools };
      tools[callId] = {
        callId,
        name: event.name || "tool",
        arguments: event.arguments || "",
        content: null,
        isError: false,
        durationMs: null,
        status: "running",
      };
      return withRun(state, {
        tools,
        toolOrder: state.run.toolOrder.concat([callId]),
        segments: state.run.segments.concat([{ kind: "tool", callId }]),
      });
    }

    case "tool_finished": {
      if (!state.run) return state;
      const running = state.run.tools[event.callId];
      if (!running) return state;
      const done: ToolState = {
        callId: event.callId,
        name: event.name || running.name,
        arguments: running.arguments,
        content: event.content == null ? "" : event.content,
        isError: !!event.isError,
        durationMs: event.durationMs == null ? null : event.durationMs,
        status: event.isError ? "error" : "done",
      };
      const updatedTools = { ...state.run.tools, [event.callId]: done };
      return withRun(state, { tools: updatedTools });
    }

    case "usage": {
      if (!state.run) return state;
      const usage: WireUsage = {
        inputTokens: Number(event.inputTokens) || 0,
        outputTokens: Number(event.outputTokens) || 0,
      };
      return withRun(state, { usage });
    }

    case "compacted": {
      const marker: CompactionBlock = {
        kind: "compaction",
        id: event.id || "c" + Date.now(),
        covered: Number(event.covered) || 0,
        summaryTokens: Number(event.summaryTokens) || 0,
      };
      return { ...state, blocks: state.blocks.concat([marker]) };
    }

    case "turn_finished":
      return finishRun(state, event);

    case "error": {
      return {
        ...state,
        errorBar: { tone: "error", title: "运行出错", text: event.message || "未知错误" },
        status: "error",
      };
    }

    default:
      return state;
  }
}

export type Action =
  | { type: "boot/mode"; mode: "mock" | "tauri"; label: string }
  | { type: "boot/settings"; settings: SettingsView | null }
  | { type: "boot/ready" }
  | { type: "sessions/set"; sessions: SessionSummary[] }
  | { type: "session/select"; sessionId: string; load: SessionLoad }
  | { type: "session/draft"; session: { id: string; cwd?: string; createdAt?: number } }
  | { type: "session/projections"; load: SessionLoad }
  | { type: "session/title"; title: string | null }
  | { type: "session/adopt"; sessionId: string; title?: string | null; cwd?: string }
  | { type: "run/start"; prompt: string; runId?: string }
  | { type: "run/event"; event: TurnEvent }
  | { type: "run/aborting" }
  | { type: "run/fail"; message: string }
  | { type: "error/dismiss" }
  | { type: "ui/collapsed"; collapsed: boolean }
  | { type: "ui/rename"; id: string | null }
  | { type: "search/query"; query: string; loading?: boolean }
  | { type: "search/result"; query: string; results: SearchResults | SearchResults["hits"] }
  | { type: "search/error"; query: string; message: string };

export function reduce(state: AppState, action: Action): AppState {
  switch (action.type) {
    case "boot/mode":
      return { ...state, mode: action.mode, label: action.label };

    case "boot/settings":
      return { ...state, settings: action.settings || null };

    case "boot/ready":
      return { ...state, ready: true };

    case "sessions/set":
      return { ...state, sessions: Array.isArray(action.sessions) ? action.sessions : [] };

    case "session/select": {
      const load: SessionLoad = action.load || ({} as SessionLoad);
      const session: SessionRef = {
        id: load.id || action.sessionId,
        title: load.title || null,
        cwd: load.cwd || "",
        createdAt: toMillis(load.createdAt),
        lastSeq: load.lastSeq || 0,
        draft: false,
      };
      return {
        ...state,
        session,
        blocks: blocksFrom(load.messages, load.compactions),
        projections: load.projections || {},
        sessionLoaded: true,
        run: null,
        status: "idle",
        errorBar: null,
      };
    }

    case "session/draft": {
      const draft = action.session || {};
      const session: SessionRef = {
        id: draft.id,
        title: null,
        cwd: draft.cwd || "",
        createdAt: toMillis(draft.createdAt),
        lastSeq: 0,
        draft: true,
      };
      return {
        ...state,
        session,
        blocks: [],
        projections: {},
        sessionLoaded: true,
        run: null,
        status: "idle",
        errorBar: null,
      };
    }

    case "session/projections": {
      const load = action.load || ({} as SessionLoad);
      return {
        ...state,
        projections: load.projections || {},
        session: state.session
          ? {
              ...state.session,
              cwd: state.session.cwd || load.cwd || "",
              title: state.session.title || load.title || null,
            }
          : state.session,
      };
    }

    case "session/title":
      if (!state.session) return state;
      return { ...state, session: { ...state.session, title: action.title || null } };

    case "session/adopt": {
      if (!state.session) return state;
      return {
        ...state,
        session: {
          ...state.session,
          id: action.sessionId || state.session.id,
          title: action.title || state.session.title,
          cwd: action.cwd || state.session.cwd,
          draft: false,
        },
      };
    }

    case "run/start": {
      return {
        ...state,
        blocks: pushUserBlock(state, action.prompt || ""),
        run: newRun(action.runId || "", Date.now()),
        status: "running",
        errorBar: null,
      };
    }

    case "run/event":
      return handleTurnEvent(state, action.event);

    case "run/aborting":
      if (!state.run) return state;
      return withRun(state, { status: "aborting" });

    case "run/fail":
      return {
        ...state,
        run: null,
        status: "error",
        errorBar: { tone: "error", title: "无法发起本轮请求", text: action.message || "未知错误" },
      };

    case "error/dismiss":
      return { ...state, errorBar: null };

    case "ui/collapsed":
      return { ...state, collapsed: !!action.collapsed };

    case "ui/rename":
      return { ...state, renaming: action.id || null };

    case "search/query":
      return {
        ...state,
        searchQuery: action.query,
        searchLoading: !!action.loading && action.query !== "",
        searchError: "",
        searchResults: action.query ? state.searchResults : null,
      };

    case "search/result": {
      if (action.query !== state.searchQuery) return state;
      const payload = action.results;
      const hits = Array.isArray(payload) ? payload : payload && Array.isArray(payload.hits) ? payload.hits : [];
      return { ...state, searchLoading: false, searchError: "", searchResults: { query: action.query, hits } };
    }

    case "search/error":
      if (action.query !== state.searchQuery) return state;
      return { ...state, searchLoading: false, searchError: action.message || "搜索失败", searchResults: null };

    default:
      return state;
  }
}
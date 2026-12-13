/** 视图状态层：围绕归一化 IPC 事件的纯 reducer（+ 少量派生函数）。
 * 输入是 bridge 送来的 TurnEvent / SessionLoad，输出是 AppState；
 * 组件只读这里派生出的 blocks 与 run，不自己做事件合并。
 * 关键约束：不读日志、不发 IPC、不写 localStorage；除本地展示用的 Date.now 外不做副作用，
 * 同一串事件必须得到同一份视图（便于对照日志排查）。
 */

import { projectionWorkspace } from "./lib/projections";
import { publishWorkspaceCard, resetWorkspaceCard } from "./lib/workspace-cards";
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

/** 把 Rust 侧时间戳统一成毫秒：小于 1e11 的按秒处理（毫秒时间戳早已超过这个量级）。 */
export function toMillis(value: unknown): number {
  const n = Number(value) || 0;
  if (!n) return Date.now();
  return n < 100000000000 ? n * 1000 : n;
}

/** 没有 tokenizer 时的粗略估算：CJK 字符按 1 token、其余按 4 字符 1 token。 */
export function estimateTokens(text: string): number {
  const source = String(text || "");
  const cjk = (source.match(/[\u3400-\u9fff\u3000-\u303f\uff00-\uffef]/g) || []).length;
  return Math.round(cjk + (source.length - cjk) / 4);
}

/** 日志里没有思考时长时，按字符数估算（1–120 秒），避免 UI 显示 0 秒。 */
export function estimateReasoningSeconds(text: string): number {
  const chars = String(text || "").length;
  if (!chars) return 0;
  return Math.max(1, Math.min(120, Math.round(chars / 26)));
}

/** 只拼 text 段：工具调用在流式期间单独成卡，不算进助手正文。 */
function textOf(segments: RunState["segments"]): string {
  let out = "";
  for (const segment of segments) {
    if (segment.kind === "text") out += segment.text;
  }
  return out;
}

/** 追加文本增量；末尾已是 text 段就合并，避免每个 delta 都新增数组元素。 */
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

/** 把运行中的工具状态转成可渲染的 tool block。 */
export function toolBlock(tool: ToolState): Block {
  return {
    kind: "tool",
    callId: tool.callId,
    name: tool.name,
    arguments: tool.arguments,
    content: tool.content,
    isError: !!tool.isError,
    repair: !!tool.repair,
    durationMs: tool.durationMs == null ? null : tool.durationMs,
    status: tool.status || "done",
  };
}

/**
 * 把 session_load 的消息列表整理成可渲染的 block 序列。
 * assistant 消息里的 toolCalls 先生成占位工具；随后的 tool 消息按 toolCallId 挂回所属 assistant，
 * 挂不上的单独成块（宁可多显示也不静默丢内容）。compaction 标记按 afterSeq 插到对应消息之后。
 */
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
            repair: !!message.repair,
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
        repair: !!message.repair,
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

/** 应用启动时的空状态；boot 系列 action 会逐步填满它。 */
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

/** 只在存在 run 时打补丁：turn 结束后迟到的流式事件应当被忽略。 */
function withRun(state: AppState, patch: Partial<RunState>): AppState {
  if (!state.run) return state;
  return { ...state, run: { ...state.run, ...patch } };
}

/** 新建一轮运行的流式缓冲；startedAt 用于最后算时长。 */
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

/** 乐观插入用户消息：turn_started 时日志还没回写这一条，先让界面有反馈。 */
function pushUserBlock(state: AppState, text: string): Block[] {
  const block: UserBlock = {
    kind: "user",
    id: "u" + state.blocks.length + "-" + Date.now(),
    text,
    createdAt: Date.now(),
  };
  return state.blocks.concat([block]);
}

/** 把已完成、还没落块的工具按出现顺序 flush 成 block；flushed 防止重复。 */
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

/** 把流式缓冲定稿成一条 assistant block（工具先 flush）；空文本会丢弃。 */
function commitAssistant(state: AppState): AppState {
  const run = state.run;
  if (!run) return state;
  const next = flushTools(state, run);
  const text = textOf(next.run!.segments);
  if (!text && !next.run!.reasoning) return next;
  const now = Date.now();
  /* 优先用“首字到达时间 - 开始时间”当思考时长；没有首字时间就退化为按文本估算。 */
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

/** 收尾一轮：补齐 usage/时长、把结束原因映射成提示条，并把 status 归位。 */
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

  /* usage 与 duration 只挂到最后一条 assistant block 上：它们是整轮的汇总值。 */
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

/**
 * 单个流式事件的状态迁移。
 * 约定：delta 只累积；assistant_message 以日志里的完整文本为准覆盖流式结果；
 * 工具事件按 callId 配对；未知事件类型原样返回，保证前后端版本可以先解耦。
 */
function handleTurnEvent(state: AppState, event: TurnEvent): AppState {
  if (!event || typeof event.type !== "string") return state;

  switch (event.type) {
    case "turn_started": {
      /* 已有 run 说明是续跑的同一轮（例如后端换了 runId），不能重置缓冲。 */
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
      /* 日志消息是全量文本，用它覆盖刚才由 delta 拼出的内容，避免丢字或重复。 */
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
      /* 压缩标记直接追加到当前尾部：流式阶段拿不到 afterSeq，落盘后再打开会话才会精确重排。 */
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

/** 所有能改变 AppState 的动作；reducer 之外不允许直接改状态。 */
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

/**
 * 根 reducer：按 action.type 分派，默认返回原状态。
 * 打开会话会整体重建 blocks（以日志为准）；搜索类 action 会丢弃过期响应。
 */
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
      /* 工作区卡片挂在 Turn 里、拿不到 App 的 props，所以由 reducer 把会话级投影同步进外部 store；
       * 这里只发布派生数据，reducer 本身仍是同输入同输出的纯函数。 */
      publishWorkspaceCard(session.id, projectionWorkspace(load.projections));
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
      /* 新草稿还没有任何一轮改动，先清掉上一个会话的卡片数据。 */
      resetWorkspaceCard();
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
      /* 续跑后刷新投影；cwd/标题只在本地还没有值时用新载荷补齐。 */
      const load = action.load || ({} as SessionLoad);
      publishWorkspaceCard(
        state.session ? state.session.id : "",
        projectionWorkspace(load.projections),
      );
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
      /* 清空输入时连带清掉旧结果，避免搜索框未变却显示上一轮命中。 */
      return {
        ...state,
        searchQuery: action.query,
        searchLoading: !!action.loading && action.query !== "",
        searchError: "",
        searchResults: action.query ? state.searchResults : null,
      };

    case "search/result": {
      /* 只接受与当前 query 匹配的响应：防抖期间发出的旧请求可能后到。 */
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

/** 多会话运行态的纯函数：按会话分发 turn 事件、维护 running 标记、生成后台完成提示。
 * 这里不碰 React / DOM / bridge，store 与 vitest 共用同一套逻辑。
 * 关键约束：同输入同输出；没有变化的场合返回原对象，方便 App 判断引用是否变化。
 */

import type {
  AssistantBlock,
  Block,
  CompactionBlock,
  CompactionMarker,
  ErrorBar,
  RunInfo,
  RunState,
  SessionLoad,
  SessionView,
  SystemBlock,
  ToolState,
  TurnEvent,
  TurnEventEnvelope,
  TurnReason,
  TurnStatus,
  UserBlock,
  WireMessage,
  WireUsage,
} from "../types";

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

/** 会话 id 的短形态：长 id 只留尾 8 位，给对话框与侧栏做兜底标题。 */
export function shortSessionId(id: string | null | undefined): string {
  const text = String(id || "").trim();
  if (!text) return "未知会话";
  if (text.length <= 10) return text;
  return "…" + text.slice(-8);
}

/** 侧栏要显示的运行标题：优先后端给的 title，定时轮退化成 schedule: <id>。 */
export function runTitle(run: RunInfo | null | undefined): string {
  if (!run) return "";
  const title = String(run.title || "").trim();
  if (title) return title;
  if (run.kind === "schedule") {
    return "schedule: " + (run.scheduleId || shortSessionId(run.sessionId));
  }
  return "";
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

/** 新会话的空视图；loaded=false 表示还没从后端载入过。 */
export function emptySessionView(): SessionView {
  return { blocks: [], run: null, status: "idle", lastUsage: null, errorBar: null, projections: {}, loaded: false };
}

/** 用 session_load 的载荷构造一个已载入的会话视图。 */
export function viewFromLoad(load: SessionLoad): SessionView {
  return {
    blocks: blocksFrom(load.messages, load.compactions),
    run: null,
    status: "idle",
    lastUsage: null,
    errorBar: null,
    projections: load.projections || {},
    loaded: true,
  };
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

/** 只在存在 run 时打补丁：turn 结束后迟到的流式事件应当被忽略。 */
function withRun(view: SessionView, patch: Partial<RunState>): SessionView {
  if (!view.run) return view;
  return { ...view, run: { ...view.run, ...patch } };
}

/** 后台会话可能没经过 run/start，首个流式事件到达时补一个缓冲。 */
function ensureRun(view: SessionView, now: number): SessionView {
  if (view.run) return view;
  return { ...view, run: newRun("run-" + now, now), status: "running" };
}

/** 把已完成、还没落块的工具按出现顺序 flush 成 block；flushed 防止重复。 */
function flushTools(view: SessionView, run: RunState): SessionView {
  let blocks = view.blocks;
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
  if (!changed) return view;
  return { ...view, blocks, run: { ...run, flushed } };
}

/** 把流式缓冲定稿成一条 assistant block（工具先 flush）；空文本会丢弃。 */
function commitAssistant(view: SessionView, now: number): SessionView {
  const run = view.run;
  if (!run) return view;
  const next = flushTools(view, run);
  const text = textOf(next.run!.segments);
  if (!text && !next.run!.reasoning) return next;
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

/** 结束原因 → TurnStatus；aborted 归位成 idle，其余非 completed 都算 error。 */
function finishStatus(reason: TurnReason, rawStatus?: string): TurnStatus {
  if (reason.kind === "aborted") return "idle";
  const status = rawStatus || (reason.kind === "completed" ? "completed" : reason.kind);
  return status === "completed" ? "done" : "error";
}

/** 结束原因 → 顶部提示条；completed/aborted 不弹条。 */
export function errorBarForReason(reason: TurnReason | undefined, finalText?: string): ErrorBar | null {
  if (!reason) return null;
  switch (reason.kind) {
    case "completed":
    case "aborted":
      return null;
    case "error":
      return { tone: "error", title: "本轮执行失败", text: reason.message || finalText || "未知错误" };
    case "blocked":
      return { tone: "warn", title: "本轮被拦截", text: reason.message || "请求未通过安全策略。" };
    case "max_steps":
      return {
        tone: "warn",
        title: "达到步数上限",
        text: "已到 " + reason.limit + " 步上限，本轮结束。可以继续发一条消息让它接着做。",
      };
    case "max_tokens":
      return {
        tone: "warn",
        title: "达到 token 上限",
        text: "本轮 token 预算（" + (reason.limit ?? 0) + "）已用尽，结果可能不完整。",
      };
    default:
      return null;
  }
}

/** 收尾一轮：补齐 usage/时长、把结束原因映射成提示条，并把 status 归位。 */
function finishTurn(
  view: SessionView,
  event: Extract<TurnEvent, { type: "turn_finished" }>,
  now: number,
): SessionView {
  const reason: TurnReason = event.reason || { kind: "completed" };
  const status = finishStatus(reason, event.status);
  let next = view;
  if (next.run) {
    if (next.run.segments.some((segment) => segment.kind === "tool")) next = flushTools(next, next.run);
    if (!next.run!.committed && textOf(next.run!.segments)) next = commitAssistant(next, now);
  }
  let blocks = next.blocks.slice();
  let lastUsage = next.lastUsage;
  if (next.run) {
    const run = next.run;
    const durationMs = Math.max(0, now - run.startedAt);
    if (run.usage) {
      for (let i = blocks.length - 1; i >= 0; i -= 1) {
        if (blocks[i].kind === "assistant") {
          blocks[i] = { ...(blocks[i] as AssistantBlock), usage: run.usage, durationMs };
          break;
        }
      }
    }
    lastUsage = run.usage || lastUsage;
  }
  if (reason.kind === "aborted") {
    const stop: SystemBlock = { kind: "system", id: "stop-" + now, role: "system", text: "已停止（用户中止本轮）" };
    blocks = blocks.concat([stop]);
  }
  return { ...next, blocks, run: null, status, lastUsage, errorBar: errorBarForReason(reason, event.finalText) };
}

/**
 * 单个流式事件在「某一个会话视图」上的状态迁移。
 * 约定：delta 只累积；assistant_message 以日志里的完整文本为准覆盖流式结果；
 * 工具事件按 callId 配对；未知事件类型原样返回，保证前后端版本可以先解耦。
 */
export function applyTurnEvent(view: SessionView, event: TurnEvent, now: number = Date.now()): SessionView {
  if (!event || typeof event.type !== "string") return view;

  switch (event.type) {
    case "turn_started": {
      if (!view.run) return { ...view, status: "running", run: newRun(event.runId || "run-" + now, now) };
      /* 已有 run 说明是续跑的同一轮（例如后端换了 runId），不能重置缓冲。 */
      return event.runId ? withRun(view, { runId: event.runId }) : view;
    }

    case "text_delta": {
      if (typeof event.text !== "string" || !event.text) return view;
      const next = ensureRun(view, now);
      const run = next.run!;
      return withRun(next, {
        segments: appendDelta(run.segments, event.text),
        firstTextAt: run.firstTextAt || now,
      });
    }

    case "reasoning_delta": {
      if (typeof event.text !== "string" || !event.text) return view;
      const next = ensureRun(view, now);
      const run = next.run!;
      return withRun(next, { reasoning: run.reasoning + event.text, firstTextAt: run.firstTextAt || now });
    }

    case "assistant_message": {
      /* 日志消息是全量文本，用它覆盖刚才由 delta 拼出的内容，避免丢字或重复。 */
      const message = event.message || ({} as WireMessage);
      const next = ensureRun(view, now);
      const committed = commitAssistant(next, now);
      if (committed === next) return view;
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
      const callId = event.callId;
      if (!callId) return view;
      const next = ensureRun(view, now);
      const run = next.run!;
      const tools = { ...run.tools };
      tools[callId] = {
        callId,
        name: event.name || "tool",
        arguments: event.arguments || "",
        content: null,
        isError: false,
        durationMs: null,
        status: "running",
      };
      return withRun(next, {
        tools,
        toolOrder: run.toolOrder.concat([callId]),
        segments: run.segments.concat([{ kind: "tool", callId }]),
      });
    }

    case "tool_finished": {
      if (!view.run) return view;
      const running = view.run.tools[event.callId];
      if (!running) return view;
      const done: ToolState = {
        callId: event.callId,
        name: event.name || running.name,
        arguments: running.arguments,
        content: event.content == null ? "" : event.content,
        isError: !!event.isError,
        durationMs: event.durationMs == null ? null : event.durationMs,
        status: event.isError ? "error" : "done",
      };
      return withRun(view, { tools: { ...view.run.tools, [event.callId]: done } });
    }

    case "usage": {
      if (!view.run) return view;
      const usage: WireUsage = {
        inputTokens: Number(event.inputTokens) || 0,
        outputTokens: Number(event.outputTokens) || 0,
      };
      return withRun(view, { usage });
    }

    case "compacted": {
      /* 压缩标记直接追加到当前尾部：流式阶段拿不到 afterSeq，落盘后再打开会话才会精确重排。 */
      const marker: CompactionBlock = {
        kind: "compaction",
        id: event.id || "c" + now,
        covered: Number(event.covered) || 0,
        summaryTokens: Number(event.summaryTokens) || 0,
      };
      return { ...view, blocks: view.blocks.concat([marker]) };
    }

    case "turn_finished":
      return finishTurn(view, event, now);

    case "error":
      return {
        ...view,
        status: "error",
        errorBar: { tone: "error", title: "运行出错", text: event.message || "未知错误" },
      };

    default:
      return view;
  }
}

/** 按 envelope.sessionId 写进对应会话；事件对视图没有影响时返回原表。 */
export function applyTurnEnvelope(
  views: Record<string, SessionView>,
  envelope: TurnEventEnvelope,
  now: number = Date.now(),
): Record<string, SessionView> {
  const sessionId = envelope && envelope.sessionId;
  if (!sessionId || !envelope.event) return views;
  const current = views[sessionId] || emptySessionView();
  const next = applyTurnEvent(current, envelope.event, now);
  if (next === current && views[sessionId]) return views;
  if (next === current && !views[sessionId] && envelope.event.type === "turn_started") {
    /* 未知事件不应该凭空造会话；turn_started 例外，它表示这条会话确实开跑了。 */
  } else if (next === current && !views[sessionId]) {
    return views;
  }
  return { ...views, [sessionId]: next };
}

/** 用户在某个会话里发了一轮：乐观插入用户块并立即标记 running。 */
export function startUserTurn(
  view: SessionView,
  prompt: string,
  options: { runId?: string; now?: number } = {},
): SessionView {
  const now = options.now ?? Date.now();
  const block: UserBlock = { kind: "user", id: "u" + view.blocks.length + "-" + now, text: prompt || "", createdAt: now };
  return {
    ...view,
    blocks: view.blocks.concat([block]),
    run: newRun(options.runId || "", now),
    status: "running",
    errorBar: null,
    loaded: true,
  };
}

/** 请求中止：把 run 标成 aborting，等 turn_finished 收尾。 */
export function markAborting(view: SessionView): SessionView {
  if (!view.run || view.run.status === "aborting") return view;
  return { ...view, run: { ...view.run, status: "aborting" } };
}

/** 提交这一轮本身失败（没拿到任何事件）时的收尾。 */
export function failUserTurn(view: SessionView, message: string): SessionView {
  return {
    ...view,
    run: null,
    status: "error",
    errorBar: { tone: "error", title: "无法发起本轮请求", text: message || "未知错误" },
  };
}

/** 关掉顶部提示条；没有提示条时返回原对象。 */
export function clearErrorBar(view: SessionView): SessionView {
  if (!view.errorBar) return view;
  return { ...view, errorBar: null };
}

/** 这条会话是不是正在跑（后台会话也算）。 */
export function isSessionRunning(view: SessionView | null | undefined): boolean {
  return !!(view && view.run);
}

/** 所有正在跑的会话 id（含后台会话），侧栏脉冲点用。 */
export function runningSessionIds(views: Record<string, SessionView>): string[] {
  const ids: string[] = [];
  Object.keys(views).forEach((id) => {
    if (isSessionRunning(views[id])) ids.push(id);
  });
  return ids;
}

/** 把内存里的运行态视图迁移到新 id（草稿首轮拿到真实 id 时用）。 */
export function rekeyViews(
  views: Record<string, SessionView>,
  from: string,
  to: string,
): Record<string, SessionView> {
  if (!from || !to || from === to || !views[from]) return views;
  const next = { ...views };
  const moved = next[from];
  delete next[from];
  next[to] = moved;
  return next;
}

/**
 * 打开一个正在跑的会话：磁盘载荷 + 内存里的流式视图合成一份。
 * 还在跑时以内存为准（磁盘还没回写），已结束则以磁盘为准、只保留状态与提示条。
 */
export function mergeLiveView(loaded: SessionView, live: SessionView): SessionView {
  if (!live.run) {
    return {
      ...loaded,
      status: live.status,
      lastUsage: live.lastUsage || loaded.lastUsage,
      errorBar: live.errorBar || loaded.errorBar,
      projections: Object.keys(live.projections).length ? live.projections : loaded.projections,
      loaded: true,
    };
  }
  let blocks = loaded.blocks.slice();
  const liveBlocks = live.blocks;
  if (liveBlocks.length) {
    const last = blocks[blocks.length - 1];
    const first = liveBlocks[0];
    /* 乐观插入的 user 块可能已经落盘，重复时只并后面的部分。 */
    if (last && first && last.kind === "user" && first.kind === "user" && last.text === first.text) {
      blocks = blocks.concat(liveBlocks.slice(1));
    } else {
      blocks = blocks.concat(liveBlocks);
    }
  }
  return {
    ...loaded,
    blocks,
    run: live.run,
    status: live.status,
    lastUsage: live.lastUsage || loaded.lastUsage,
    errorBar: live.errorBar || loaded.errorBar,
    projections: Object.keys(live.projections).length ? live.projections : loaded.projections,
    loaded: true,
  };
}

/**
 * 后台会话结束时给一条轻量提示；活跃会话、非 turn_finished 事件返回 null。
 * title 由调用方从会话列表里取，拿不到就用短 id。
 */
export function backgroundFinishedToast(
  envelope: TurnEventEnvelope,
  activeSessionId: string | null | undefined,
  title?: string | null,
): string | null {
  const event = envelope && envelope.event;
  if (!event || event.type !== "turn_finished" || !envelope.sessionId) return null;
  if (activeSessionId && envelope.sessionId === activeSessionId) return null;
  const reason = event.reason;
  const kind = reason ? reason.kind : event.status || "completed";
  const label = String(title || "").trim();
  const name = label ? "「" + label + "」" : " " + shortSessionId(envelope.sessionId) + " ";
  const suffix =
    kind === "completed" || kind === "done"
      ? "已完成"
      : kind === "aborted"
        ? "已停止"
        : kind === "error"
          ? "执行失败"
          : "已结束";
  return "后台会话" + name + suffix;
}

/** 空视图（测试与新建会话共用）。 */
export function idleView(blocks: Block[] = []): SessionView {
  return { blocks, run: null, status: "idle", lastUsage: null, errorBar: null, projections: {}, loaded: true };
}

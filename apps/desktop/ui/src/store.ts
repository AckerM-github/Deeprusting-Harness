/** 视图状态层：围绕归一化 IPC 事件的纯 reducer（+ 少量派生函数）。
 * 多会话并行之后，每个会话各存一份 SessionView（blocks/run/status/…），
 * turn 事件按 envelope.sessionId 落进对应会话；顶层字段始终镜像「当前打开的会话」，
 * 这样未改动的组件仍然只读 state.blocks / state.run。
 * 关键约束：不读日志、不发 IPC、不写 localStorage；除本地展示用的 Date.now 外不做副作用，
 * 同一串事件必须得到同一份视图（便于对照日志排查）。
 */

import { projectionWorkspace } from "./lib/projections";
import { publishWorkspaceCard, resetWorkspaceCard } from "./lib/workspace-cards";
import {
  applyTurnEnvelope,
  clearErrorBar,
  emptySessionView,
  failUserTurn,
  markAborting,
  rekeyViews,
  startUserTurn,
  toMillis,
} from "./lib/sessions";
import type {
  AppState,
  SearchResults,
  SessionLoad,
  SessionRef,
  SessionSummary,
  SessionView,
  SettingsView,
  TurnEventEnvelope,
} from "./types";

/** 会话 id 的毫秒时间戳归一化（组件与 reducer 共用）。 */
export { blocksFrom, estimateReasoningSeconds, estimateTokens, toMillis, toolBlock } from "./lib/sessions";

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
    views: {},
    draftRun: false,
    renaming: null,
    searchQuery: "",
    searchLoading: false,
    searchResults: null,
    searchError: "",
  };
}

/** 当前会话的 id；没有打开会话时为 null。 */
function activeId(state: AppState): string | null {
  return state.session ? state.session.id : null;
}

/** 当前会话的内存视图；还没载入时给一个空视图（不写进 state.views）。 */
function activeView(state: AppState): SessionView {
  const id = activeId(state);
  if (id) {
    const view = state.views[id];
    if (view) return view;
  }
  return emptySessionView();
}

/** 把某个会话视图写回 views，并把它的字段镜像到 AppState 顶层。 */
function withActiveView(state: AppState, view: SessionView, draftRun: boolean = state.draftRun): AppState {
  const id = activeId(state);
  if (!id) return state;
  return {
    ...state,
    views: { ...state.views, [id]: view },
    blocks: view.blocks,
    run: view.run,
    status: view.status,
    errorBar: view.errorBar,
    lastUsage: view.lastUsage,
    projections: view.projections,
    sessionLoaded: true,
    draftRun,
  };
}

/** 所有能改变 AppState 的动作；reducer 之外不允许直接改状态。 */
export type Action =
  | { type: "boot/mode"; mode: "mock" | "tauri"; label: string }
  | { type: "boot/settings"; settings: SettingsView | null }
  | { type: "boot/ready" }
  | { type: "sessions/set"; sessions: SessionSummary[] }
  /** 打开一条会话：session 是引用，view 是（可能已合并内存运行态的）视图。 */
  | { type: "session/select"; session: SessionRef; view: SessionView }
  | { type: "session/draft"; session: { id: string; cwd?: string; createdAt?: number } }
  | { type: "session/projections"; load: SessionLoad }
  | { type: "session/title"; title: string | null }
  | { type: "session/adopt"; sessionId: string; title?: string | null; cwd?: string }
  | { type: "run/start"; prompt: string; runId?: string }
  | { type: "run/event"; envelope: TurnEventEnvelope }
  | { type: "run/aborting" }
  | { type: "run/fail"; message: string }
  /* 后端 turn_running() 对账为空时把"运行中"收回 idle：并行轮次结束后
   * 事件流偶尔会留下一个没被清掉的 running，状态点会来回跳。 */
  | { type: "run/settle" }
  | { type: "error/dismiss" }
  | { type: "ui/collapsed"; collapsed: boolean }
  | { type: "ui/rename"; id: string | null }
  | { type: "search/query"; query: string; loading?: boolean }
  | { type: "search/result"; query: string; results: SearchResults | SearchResults["hits"] }
  | { type: "search/error"; query: string; message: string };

/**
 * 根 reducer：按 action.type 分派，默认返回原状态。
 * 打开会话会把该会话的视图写进 views（以日志为准，除非内存里还有在跑的 run）；
 * 搜索类 action 会丢弃过期响应。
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
      const view = action.view;
      const session = action.session;
      /* 工作区卡片挂在 Turn 里、拿不到 App 的 props，所以由 reducer 把会话级投影同步进外部 store；
       * 这里只发布派生数据，reducer 本身仍是同输入同输出的纯函数。 */
      publishWorkspaceCard(session.id, projectionWorkspace(view.projections));
      return {
        ...state,
        session,
        views: { ...state.views, [session.id]: view },
        blocks: view.blocks,
        run: view.run,
        status: view.status,
        errorBar: view.errorBar,
        lastUsage: view.lastUsage,
        projections: view.projections,
        sessionLoaded: true,
        draftRun: false,
      };
    }

    case "session/draft": {
      const draft = action.session || { id: "" };
      const id = draft.id;
      const session: SessionRef = {
        id,
        title: null,
        cwd: draft.cwd || "",
        createdAt: toMillis(draft.createdAt),
        lastSeq: 0,
        draft: true,
      };
      const view = emptySessionView();
      view.loaded = true;
      /* 新草稿还没有任何一轮改动，先清掉上一个会话的卡片数据。 */
      resetWorkspaceCard();
      return {
        ...state,
        session,
        views: id ? { ...state.views, [id]: view } : state.views,
        blocks: [],
        run: null,
        status: "idle",
        errorBar: null,
        lastUsage: null,
        projections: {},
        sessionLoaded: true,
        draftRun: false,
      };
    }

    case "session/projections": {
      /* 续跑后刷新投影；cwd/标题只在本地还没有值时用新载荷补齐。 */
      const load = action.load || ({} as SessionLoad);
      const view: SessionView = { ...activeView(state), projections: load.projections || {}, loaded: true };
      publishWorkspaceCard(activeId(state) || "", projectionWorkspace(load.projections));
      const session = state.session
        ? {
            ...state.session,
            cwd: state.session.cwd || load.cwd || "",
            title: state.session.title || load.title || null,
          }
        : state.session;
      return withActiveView({ ...state, session }, view);
    }

    case "session/title":
      if (!state.session) return state;
      return { ...state, session: { ...state.session, title: action.title || null } };

    case "session/adopt": {
      if (!state.session) return state;
      const from = state.session.id;
      const to = action.sessionId || from;
      const view = state.views[from] || activeView(state);
      const views = to === from ? state.views : rekeyViews(state.views, from, to);
      return {
        ...state,
        session: {
          ...state.session,
          id: to,
          title: action.title || state.session.title,
          cwd: action.cwd || state.session.cwd,
          draft: false,
        },
        views: to === from ? state.views : { ...views, [to]: view },
        draftRun: false,
      };
    }

    case "run/start": {
      if (!state.session) return state;
      const view = startUserTurn(activeView(state), action.prompt || "", { runId: action.runId });
      return withActiveView(state, view, state.session.draft);
    }

    case "run/event": {
      const envelope = action.envelope;
      if (!envelope || !envelope.sessionId) return state;
      let views = state.views;
      let session = state.session;
      let draftRun = state.draftRun;
      const active = session ? session.id : null;
      /* 草稿首轮：后端拿到真实会话 id 后，第一个事件就把草稿视图迁过去。 */
      if (draftRun && session && session.draft && active && envelope.sessionId !== active && !views[envelope.sessionId]) {
        views = rekeyViews(views, active, envelope.sessionId);
        session = { ...session, id: envelope.sessionId, draft: false };
        draftRun = false;
      }
      views = applyTurnEnvelope(views, envelope, Date.now());
      const mirrored = session ? views[session.id] : undefined;
      if (!session) return { ...state, views };
      if (!mirrored) return { ...state, views, session, draftRun };
      return {
        ...state,
        views,
        session,
        draftRun,
        blocks: mirrored.blocks,
        run: mirrored.run,
        status: mirrored.status,
        errorBar: mirrored.errorBar,
        lastUsage: mirrored.lastUsage,
        projections: mirrored.projections,
      };
    }

    case "run/aborting":
      if (!state.run) return state;
      return withActiveView(state, markAborting(activeView(state)));

    case "run/fail":
      return withActiveView(state, failUserTurn(activeView(state), action.message));

    case "run/settle": {
      const view = activeView(state);
      /* 只有后端和内存都认为没在跑时才收：事件可能比轮询早到一点。 */
      if (view.status !== "running" || view.run) return state;
      return withActiveView(state, { ...view, status: "idle" });
    }

    case "error/dismiss":
      if (!state.errorBar) return state;
      return withActiveView(state, clearErrorBar(activeView(state)));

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

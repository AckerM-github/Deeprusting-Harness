/** 桌面端根组件：唯一同时持有 bridge、全局状态与各面板开关的地方。
 * 职责：启动时读设置/会话并订阅 IPC 事件，把 turn 事件交给 store reducer，
 * 再按状态组合 Sidebar / transcript / Inspector / 各种弹窗。
 * 关键约束：业务规则都在 Rust 与投影里，这里只做装配；会话打开统一走 openSession，
 * 子组件需要跨面板动作时通过 DOM CustomEvent（dr:open-session / dr:toast）回传，不层层传参。
 */
import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from "react";
import type { CSSProperties } from "react";
import { createBridge } from "./bridge";
import { estimateTokens, initialState, reduce, toMillis } from "./store";
import {
  backgroundFinishedToast,
  isSessionRunning,
  mergeLiveView,
  runTitle,
  runningSessionIds,
  viewFromLoad,
} from "./lib/sessions";
import type {
  ApprovalRequestPayload,
  ErrorBar,
  PluginInventory,
  PluginPatch,
  QuestionAnswerPayload,
  QuestionAsked,
  RunInfo,
  SessionLoad,
  SessionRef,
  ScheduleEntry,
  ScheduleInput,
  SessionSummary,
  SessionView,
  SettingsPatch,
  ToolState,
  TurnEventEnvelope,
  TurnStatus,
  UsageSummary,
} from "./types";
import { ApprovalDialog } from "./components/ApprovalDialog";
import { Composer } from "./components/Composer";
import { ConfirmDialog } from "./components/ConfirmDialog";
import { ErrorBar as ErrorBarView } from "./components/ErrorBar";
import { Flow } from "./components/transcript/Flow";
import { Hero } from "./components/Hero";
import { Inspector } from "./components/Inspector";
import { QuestionDialog } from "./components/QuestionDialog";
import { SettingsDialog } from "./components/SettingsDialog";
import { Sidebar } from "./components/Sidebar";
import { TaskPanel } from "./components/TaskPanel";
import { Topbar } from "./components/Topbar";
import { ResizeHandle } from "./components/ResizeHandle";

const THEME_KEY = "dr.theme";
const COLLAPSE_KEY = "dr.collapsed";
const INSPECTOR_KEY = "dr.inspector";
/* 三栏宽度是用户偏好：拖动结束才写盘，刷新后恢复。 */
const SIDEBAR_W_KEY = "dr.sidebar.w";
const PANEL_W_KEY = "dr.panel.w";
/* 侧栏/右栏的默认与钳制范围，与 tokens.css 的 --dr-sidebar-* / --dr-panel-* 保持一致。 */
const SIDEBAR_DEFAULT = 280;
const SIDEBAR_MIN = 264;
const SIDEBAR_MAX = 420;
const PANEL_DEFAULT = 320;
const PANEL_MIN = 300;
const PANEL_MAX = 360;
/* 上下文占用环的分母：当前后端窗口大小，仅用于展示比例。 */
const CONTEXT_BUDGET = 128_000;

/** 读 localStorage 中的界面偏好；存储被禁用（file://）时回退到默认值。 */
function readFlag(key: string, fallback: string): string {
  try {
    const value = localStorage.getItem(key);
    return value == null ? fallback : value;
  } catch {
    return fallback;
  }
}

/** 写界面偏好；写入失败静默忽略，不影响交互。 */
function writeFlag(key: string, value: string): void {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* file:// 下可能拒绝存储；持久化失败不影响界面继续工作。 */
  }
}

/** 数字钳制：拖动/视口变化都可能越界，统一收进 [min, max]。 */
function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

/** 读列宽偏好并钳制；存储缺失或损坏时回退默认值。 */
function readW(key: string, fallback: number, min: number, max: number): number {
  const raw = Number(readFlag(key, ""));
  if (!Number.isFinite(raw) || raw <= 0) return fallback;
  return clamp(Math.round(raw), min, max);
}

/** 把任意抛出物收敛成可展示的一句话，避免把 [object Object] 显示给用户。 */
function messageOf(err: unknown): string {
  if (!err) return "未知错误";
  if (typeof err === "string") return err;
  if (err instanceof Error && err.message) return err.message;
  try {
    return JSON.stringify(err);
  } catch {
    return String(err);
  }
}

/** token 数的紧凑展示：1000 以上折算成 k，保留一位小数。 */
function formatTokens(count: number): string {
  const n = Number(count) || 0;
  if (n < 1000) return String(n);
  return (n / 1000).toFixed(1).replace(/\.0$/, "") + "k";
}

/** 轮次状态 → 会话头部状态点旁的中文文案（顶栏状态 chip 迁移到这里）。 */
const STATUS_LABEL: Record<TurnStatus, string> = {
  idle: "空闲",
  running: "运行中",
  aborting: "正在停止",
  done: "已完成",
  error: "出错",
};

/** 右下角临时提示。 */
interface ToastState {
  message: string;
  tone: "info" | "warn" | "error";
}

/** 删除等破坏性操作前的确认弹窗状态；onConfirm 为 null 表示没有待执行动作。 */
interface ConfirmState {
  open: boolean;
  title: string;
  text: string;
  okLabel: string;
  onConfirm: (() => void) | null;
}

/**
 * 应用根组件。
 * 副作用：启动桥接与 IPC 订阅、写 localStorage 界面偏好、注册键盘快捷键。
 */
export default function App() {
  /* bridge 只建一次：mock/tauri 的选择在启动时定死，避免重渲染时切换实现。 */
  const bridge = useMemo(() => createBridge(), []);
  const [state, dispatch] = useReducer(reduce, undefined, initialState);
  /* 异步回调里需要读最新状态，但 useCallback 捕获的闭包会过期，所以留一份 ref。 */
  const stateRef = useRef(state);
  stateRef.current = state;

  const [input, setInput] = useState("");
  const [dark, setDark] = useState(true);
  const [maximized, setMaximized] = useState(false);
  const [toast, setToast] = useState<ToastState | null>(null);
  const [confirm, setConfirm] = useState<ConfirmState>({ open: false, title: "", text: "", okLabel: "确定", onConfirm: null });
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [usage, setUsage] = useState<UsageSummary | null>(null);
  const [usageState, setUsageState] = useState("正在读取…");
  const [schedules, setSchedules] = useState<ScheduleEntry[]>([]);
  const [schedulesState, setSchedulesState] = useState("正在读取…");
  const [plugins, setPlugins] = useState<PluginInventory | null>(null);
  const [pluginsState, setPluginsState] = useState("正在读取…");
  const [taskPanelOpen, setTaskPanelOpen] = useState(true);
  const [inspectorOpen, setInspectorOpen] = useState(true);
  /* 三栏几何：宽度来自用户偏好，断点来自视口事实；两者分开，自动收起不覆盖手动选择。 */
  const [sidebarW, setSidebarW] = useState(() => readW(SIDEBAR_W_KEY, SIDEBAR_DEFAULT, SIDEBAR_MIN, SIDEBAR_MAX));
  const [panelW, setPanelW] = useState(() => readW(PANEL_W_KEY, PANEL_DEFAULT, PANEL_MIN, PANEL_MAX));
  /* 窄屏（<768）侧栏变抽屉：drawerOpen 只是当下的开合，不写盘。 */
  const [drawerOpen, setDrawerOpen] = useState(false);
  /* 自动断点：<1024 收侧栏、<900 关右栏；都不写用户偏好，回到宽屏自动恢复。 */
  const [autoCollapsed, setAutoCollapsed] = useState(() => window.matchMedia("(max-width: 1023px)").matches);
  const [autoPanelClosed, setAutoPanelClosed] = useState(() => window.matchMedia("(max-width: 899px)").matches);
  const [narrow, setNarrow] = useState(() => window.matchMedia("(max-width: 767px)").matches);
  const [approval, setApproval] = useState<ApprovalRequestPayload | null>(null);
  const [question, setQuestion] = useState<QuestionAsked | null>(null);
  /* 正在跑的轮次（含后台会话）：侧栏运行指示与检查器「运行中」一节共用。 */
  const [runs, setRuns] = useState<RunInfo[]>([]);

  const inputRef = useRef<HTMLTextAreaElement | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  /* stickRef：用户是否贴在底部。为真时新内容到达才自动滚到底。 */
  const stickRef = useRef(true);
  const toastTimerRef = useRef<number>(0);
  const searchTimerRef = useRef<number>(0);
  const approvalQueueRef = useRef<ApprovalRequestPayload[]>([]);
  const approvalRef = useRef<ApprovalRequestPayload | null>(null);
  const questionRef = useRef<QuestionAsked | null>(null);
  const bootedRef = useRef(false);
  /* 异步回调/键盘处理里要读最新的几何状态，避免闭包过期。 */
  const narrowRef = useRef(narrow);
  narrowRef.current = narrow;
  const sidebarWRef = useRef(sidebarW);
  sidebarWRef.current = sidebarW;
  const panelWRef = useRef(panelW);
  panelWRef.current = panelW;
  const inspectorOpenRef = useRef(inspectorOpen);
  inspectorOpenRef.current = inspectorOpen;
  /* 用户是否亲手调过右栏宽度：调过之后不再按视口 45% 重算。 */
  const panelTouchedRef = useRef(readFlag(PANEL_W_KEY, "") !== "");

  const showToast = useCallback((message: string, tone: "info" | "warn" | "error" = "info") => {
    setToast({ message, tone });
    /* 重新计时：连续提示时后一条应覆盖前一条的剩余时间。 */
    window.clearTimeout(toastTimerRef.current);
    toastTimerRef.current = window.setTimeout(() => setToast(null), 2200);
  }, []);

  /* ------------------------------------------------------------ 主题 -- */

  /** 浅色主题通过移除 body 上的 data-ds-dark-theme 生效，同时持久化选择。 */
  const applyTheme = useCallback((nextDark: boolean) => {
    if (nextDark) document.body.setAttribute("data-ds-dark-theme", "");
    else document.body.removeAttribute("data-ds-dark-theme");
    setDark(nextDark);
    writeFlag(THEME_KEY, nextDark ? "dark" : "light");
  }, []);

  /* ------------------------------------------------------ 窗口装饰 -- */

  /** 同步最大化状态；只用于自绘按钮的图标与 CSS 变量。 */
  const syncMaximized = useCallback(() => {
    bridge
      .windowIsMaximized()
      .then((value) => {
        setMaximized(!!value);
        document.documentElement.classList.toggle("window-maximized", !!value);
      })
      .catch(() => {});
  }, [bridge]);

  const toggleMaximize = useCallback(() => {
    bridge.windowControl("toggle-maximize").catch(() => {});
    /* 窗口动画结束后再查状态，否则读到的还是旧值。 */
    window.setTimeout(syncMaximized, 60);
  }, [bridge, syncMaximized]);

  /* ------------------------------------------------------------- 滚动 -- */

  /** 强制回到底部，并重新进入“跟随”模式。 */
  const scrollToBottom = useCallback(() => {
    stickRef.current = true;
    const box = scrollRef.current;
    if (box) box.scrollTop = box.scrollHeight;
  }, []);

  /**
   * 自动滚动：只有用户本来贴在底部（<120px）时才跟随，否则保留阅读位置。
   * force 用于打开会话/发送消息这类明确希望回到底部的场景。
   */
  const scrollIfStuck = useCallback((force: boolean) => {
    const box = scrollRef.current;
    if (!box) return;
    const distance = box.scrollHeight - box.scrollTop - box.clientHeight;
    if (force || stickRef.current || distance < 120) {
      box.scrollTop = box.scrollHeight;
      stickRef.current = true;
    }
  }, []);

  /* 内容增长时尝试跟随；依赖 blocks/run 的引用变化。 */
  useEffect(() => {
    scrollIfStuck(false);
  }, [state.blocks, state.run, scrollIfStuck]);

  /* 滚动监听只更新 stick 标记，不直接滚动，避免和内容变化互相触发。 */
  useEffect(() => {
    const box = scrollRef.current;
    if (!box) return;
    const onScroll = () => {
      const distance = box.scrollHeight - box.scrollTop - box.clientHeight;
      stickRef.current = distance < 120;
    };
    box.addEventListener("scroll", onScroll, { passive: true });
    return () => box.removeEventListener("scroll", onScroll);
  }, []);

  /* --------------------------------------------------------------- 数据 -- */

  /**
   * 载入并打开一个会话；silent 用于启动流程，不弹“会话不存在”的提示。
   * @returns 载入结果，失败为 null
   */
  const openSession = useCallback(
    (sessionId: string | null, opts?: { silent?: boolean }) => {
      if (!sessionId) return Promise.resolve<SessionLoad | null>(null);
      const known = stateRef.current.views[sessionId];
      /* 内存里已有该会话视图（可能正在后台跑）：直接切过去，避免 sessionLoad 丢掉流式内容。 */
      if (known && known.loaded) {
        const summary = stateRef.current.sessions.find((item) => item.id === sessionId);
        const session: SessionRef = {
          id: sessionId,
          title: summary ? summary.title : null,
          cwd: (summary && summary.cwd) || "",
          createdAt: toMillis(summary ? summary.createdAt : 0),
          lastSeq: summary ? summary.lastSeq : 0,
          draft: false,
        };
        dispatch({ type: "session/select", session, view: known });
        window.setTimeout(scrollToBottom, 0);
        return Promise.resolve<SessionLoad | null>(null);
      }
      return bridge
        .sessionLoad(sessionId)
        .then((load) => {
          if (!load || !load.id) {
            if (!opts?.silent) showToast("会话不存在或已损坏", "error");
            return null;
          }
          const previous = stateRef.current.views[sessionId];
          /* 磁盘视图只当底稿；内存里还在跑的那一轮要用 live 视图覆盖，否则切回来会少一段流式内容。 */
          const view: SessionView =
            previous && isSessionRunning(previous) ? mergeLiveView(viewFromLoad(load), previous) : viewFromLoad(load);
          const session: SessionRef = {
            id: load.id,
            title: load.title,
            cwd: load.cwd || "",
            createdAt: toMillis(load.createdAt),
            lastSeq: load.lastSeq || 0,
            draft: false,
          };
          dispatch({ type: "session/select", session, view });
          window.setTimeout(scrollToBottom, 0);
          return load;
        })
        .catch((err: unknown) => {
          if (!opts?.silent) showToast("载入会话失败：" + messageOf(err), "error");
          return null;
        });
    },
    [bridge, scrollToBottom, showToast],
  );

  /** 新建草稿会话；会话之间互不影响，所以运行时也能开新会话继续发。 */
  const newSession = useCallback(() => {
    return bridge
      .newSession()
      .then((session) => {
        dispatch({ type: "session/draft", session });
        scrollToBottom();
        window.setTimeout(() => inputRef.current?.focus(), 0);
        return session;
      })
      .catch((err: unknown) => {
        showToast("新建会话失败：" + messageOf(err), "error");
        return null;
      });
  }, [bridge, scrollToBottom, showToast]);

  /**
   * 刷新会话列表；adoptId 或当前会话仍在时，用列表里的标题/目录补齐本地引用。
   * 失败只忽略：刷新失败绝不能打断正在进行的对话。
   */
  const refreshSessions = useCallback((adoptId?: string) => {
    return bridge
      .sessionList()
      .then((sessions) => {
        dispatch({ type: "sessions/set", sessions });
        const wanted = adoptId || (stateRef.current.session ? stateRef.current.session.id : null);
        if (!wanted) return;
        const match = sessions.find((session) => session.id === wanted);
        if (match) dispatch({ type: "session/adopt", sessionId: match.id, title: match.title, cwd: match.cwd });
      })
      .catch(() => {
        /* 刷新失败绝不能打断正在进行的对话。 */
      });
  }, [bridge]);

  /** 拉取正在跑的轮次列表；失败只忽略（指示器缺失不该打断对话）。 */
  const refreshRuns = useCallback(() => {
    return bridge
      .turnRunning()
      .then((list) => {
        const entries = Array.isArray(list) ? list : [];
        setRuns(entries);
        /* 对账为空但视图还写着 running（并行轮次收尾的事件顺序问题）时收回 idle。 */
        if (entries.length === 0) dispatch({ type: "run/settle" });
      })
      .catch(() => {});
  }, [bridge]);

  /* ------------------------------------------------------------- 搜索 -- */

  const clearSearch = useCallback(() => {
    window.clearTimeout(searchTimerRef.current);
    dispatch({ type: "search/query", query: "" });
  }, []);

  const runSearch = useCallback(
    (text: string) => {
      bridge
        .sessionSearch(text, 20)
        .then((results) => {
          dispatch({ type: "search/result", query: text, results: results || { query: text, hits: [], sessions_matched: 0, truncated: false } });
        })
        .catch((err: unknown) => {
          dispatch({ type: "search/error", query: text, message: "搜索失败：" + messageOf(err) });
        });
    },
    [bridge],
  );

  const onSearch = useCallback(
    (raw: string) => {
      const text = raw.trim();
      dispatch({ type: "search/query", query: raw });
      /* 输入即搜会打满 IPC，250ms 防抖；空串立刻清结果。 */
      window.clearTimeout(searchTimerRef.current);
      if (!text) {
        dispatch({ type: "search/query", query: "" });
        return;
      }
      searchTimerRef.current = window.setTimeout(() => runSearch(text), 250);
    },
    [runSearch],
  );

  /* 子代理行通过 DOM CustomEvent 请求打开子会话：Inspector / TaskPanel 不直接
   * 持有 bridge，App 统一走已有的 sessionLoad 流程。 */
  useEffect(() => {
    const onOpenSession = (event: Event) => {
      const detail = (event as CustomEvent<{ sessionId?: unknown }>).detail;
      const sessionId = detail && typeof detail.sessionId === "string" ? detail.sessionId : "";
      if (!sessionId) return;
      clearSearch();
      void openSession(sessionId);
    };
    window.addEventListener("dr:open-session", onOpenSession);
    return () => window.removeEventListener("dr:open-session", onOpenSession);
  }, [clearSearch, openSession]);

  /* 复制成功的提示走 DOM CustomEvent，transcript 组件因此不必层层透传 toast 回调。 */
  useEffect(() => {
    const onToast = (event: Event) => {
      const detail = (event as CustomEvent<{ message?: string; tone?: string }>).detail;
      if (!detail || !detail.message) return;
      const tone = detail.tone === "error" || detail.tone === "warn" ? detail.tone : "info";
      showToast(detail.message, tone);
    };
    window.addEventListener("dr:toast", onToast);
    return () => window.removeEventListener("dr:toast", onToast);
  }, [showToast]);

  /* ----------------------------------------------------------- 审批 -- */

  /** 从队列取下一个审批请求显示；队列为空则收起弹窗。 */
  const showNextApproval = useCallback(() => {
    const next = approvalQueueRef.current.length ? approvalQueueRef.current.shift()! : null;
    approvalRef.current = next;
    setApproval(next);
  }, []);

  /** Rust 可能连续广播多个审批；当前弹窗未决时先排队，保证一次只显示一个。 */
  const handleApprovalRequest = useCallback(
    (payload: ApprovalRequestPayload) => {
      if (!payload || !payload.approvalId) return;
      const activeSession = stateRef.current.session;
      /* 老后端不带 sessionId：退回当前打开的会话；标题同样兜底，弹窗才好显示来源。 */
      const normalized: ApprovalRequestPayload = {
        ...payload,
        sessionId: payload.sessionId || (activeSession ? activeSession.id : ""),
        sessionTitle: payload.sessionTitle || (activeSession ? activeSession.title : null),
      };
      approvalQueueRef.current.push(normalized);
      if (!approvalRef.current) showNextApproval();
    },
    [showNextApproval],
  );

  /** 回传审批决定；found=false 表示该请求已超时，按拒绝处理并提示。 */
  const resolveApproval = useCallback(
    (allowed: boolean) => {
      const request = approvalRef.current;
      approvalRef.current = null;
      setApproval(null);
      if (request) {
        const sessionId = request.sessionId || (stateRef.current.session ? stateRef.current.session.id : "");
        bridge
          .decideApproval(sessionId, request.approvalId, allowed)
          .then((found) => {
            if (!found) showToast("确认已超时，调用按拒绝处理", "warn");
          })
          .catch((err: unknown) => showToast("确认失败：" + messageOf(err), "error"));
      }
      showNextApproval();
    },
    [bridge, showNextApproval, showToast],
  );

  /* ----------------------------------------------------------- 提问 -- */

  const handleQuestionAsked = useCallback((payload: QuestionAsked) => {
    if (!payload || !payload.questionId) return;
    const activeSession = stateRef.current.session;
    const normalized: QuestionAsked = {
      ...payload,
      sessionId: payload.sessionId || (activeSession ? activeSession.id : ""),
      sessionTitle: payload.sessionTitle || (activeSession ? activeSession.title : null),
    };
    /* agent 一次只提问一个，新问题直接替换掉还没回答的旧问题。 */
    questionRef.current = normalized;
    setQuestion(normalized);
  }, []);

  const resolveQuestion = useCallback(
    (answer: string | null) => {
      const request = questionRef.current;
      questionRef.current = null;
      setQuestion(null);
      if (!request) return;
      const sessionId = request.sessionId || (stateRef.current.session ? stateRef.current.session.id : "");
      const payload: QuestionAnswerPayload =
        answer === null
          ? { sessionId, questionId: request.questionId, dismissed: true }
          : { sessionId, questionId: request.questionId, answer };
      bridge
        .questionAnswer(payload)
        .then((found) => {
          if (!found) showToast("提问已超时，已按跳过处理", "warn");
        })
        .catch((err: unknown) => showToast("回答失败：" + messageOf(err), "error"));
    },
    [bridge, showToast],
  );

  /* ------------------------------------------------------------ 动作 -- */

  /** 删除会话前先弹确认；删的是当前会话时新建一个草稿会话再刷新列表。 */
  const confirmDelete = useCallback((sessionId: string, title: string | null) => {
    setConfirm({
      open: true,
      title: "删除会话",
      text: (title ? '确定删除「' + title + '」吗？' : "确定删除这个会话吗？") + "会话文件会被永久删除，无法恢复。",
      okLabel: "删除",
      onConfirm: () => {
        bridge
          .sessionDelete(sessionId)
          .then(() => {
            showToast("会话已删除", "info");
            const current = stateRef.current.session;
            if (current && current.id === sessionId) newSession().then(() => refreshSessions());
            else refreshSessions();
          })
          .catch((err: unknown) => showToast("删除失败：" + messageOf(err), "error"));
      },
    });
  }, [bridge, newSession, refreshSessions, showToast]);

  /** 提交重命名；成功后同步本地标题与列表。 */
  const commitRename = useCallback(
    (sessionId: string, title: string) => {
      const clean = String(title || "").trim();
      if (!clean) {
        showToast("标题不能为空", "warn");
        return;
      }
      dispatch({ type: "ui/rename", id: null });
      bridge
        .sessionRename(sessionId, clean)
        .then(() => {
          const current = stateRef.current.session;
          if (current && current.id === sessionId) dispatch({ type: "session/title", title });
          showToast("已重命名", "info");
          return refreshSessions();
        })
        .catch((err: unknown) => showToast("重命名失败：" + messageOf(err), "error"));
    },
    [bridge, refreshSessions, showToast],
  );

  /* 草稿会话在首轮提交后由 Rust 返回真实 id；这里把本地引用改成真实会话。 */
  const adoptRunResult = useCallback((result: { sessionId?: string } | null) => {
    if (!result || !result.sessionId) return;
    const current = stateRef.current.session;
    if (!current) return;
    if (current.id !== result.sessionId || current.draft) {
      dispatch({ type: "session/adopt", sessionId: result.sessionId, title: current.title });
    }
  }, []);

  /** 首轮结束后投影（待办/任务）才落盘，稍等再拉一次 sessionLoad 只更新 projections。 */
  const refreshProjections = useCallback((sessionId: string) => {
    const id = sessionId;
    window.setTimeout(() => {
      const live = stateRef.current.session;
      if (!live || live.id !== id) return;
      bridge
        .sessionLoad(id)
        .then((load) => {
          const now = stateRef.current.session;
          if (load && load.id === id && now && now.id === id) {
            dispatch({ type: "session/projections", load });
          }
        })
        .catch(() => {});
    }, 200);
  }, [bridge]);

  /**
   * 全局 turn 事件入口：每条事件都带 sessionId，按会话写进各自视图。
   * 后台会话收尾只弹一条轻量提示，不强制切过去；只有当前会话才自动滚动。
   */
  const handleTurnEvent = useCallback(
    (envelope: TurnEventEnvelope) => {
      if (!envelope || !envelope.event || typeof envelope.event.type !== "string") return;
      const event = envelope.event;
      const current = stateRef.current;
      const activeId = current.session ? current.session.id : null;
      /* 草稿首轮：事件里的 sessionId 是 Rust 新建的真实 id，不该被当成后台会话。 */
      const effectiveActiveId =
        current.session && current.session.draft && current.draftRun ? envelope.sessionId : activeId;
      const isActive = effectiveActiveId !== null && effectiveActiveId === envelope.sessionId;
      const summary = current.sessions.find((item) => item.id === envelope.sessionId);
      const notice = backgroundFinishedToast(
        envelope,
        effectiveActiveId,
        summary && summary.title ? summary.title : undefined,
      );
      if (notice) {
        const failed = event.type === "turn_finished" && event.status === "error";
        showToast(notice, failed ? "warn" : "info");
      }
      dispatch({ type: "run/event", envelope });
      if (event.type === "turn_started") {
        /* 定时任务可能新建会话：列表里没有就刷新一次，侧栏才能立刻出现。 */
        const known = current.sessions.some((item) => item.id === envelope.sessionId) || !!current.views[envelope.sessionId];
        if (!known) {
          void refreshSessions();
          void refreshRuns();
        }
      }
      if (event.type === "turn_finished") {
        void refreshSessions();
        void refreshRuns();
        if (isActive) refreshProjections(envelope.sessionId);
      }
      if (isActive && (event.type === "text_delta" || event.type === "turn_started" || event.type === "turn_finished")) {
        scrollToBottom();
      }
    },
    [refreshProjections, refreshRuns, refreshSessions, scrollToBottom, showToast],
  );

  /**
   * 发送当前输入。
   * 无会话时先建草稿再递归调用一次；草稿 id 不传给 Rust（sessionId=null），由 Rust 创建日志。
   */
  const send = useCallback(() => {
    const current = stateRef.current;
    if (current.run) return;
    if (!current.ready) {
      showToast("正在载入会话，请稍候…", "info");
      return;
    }
    const prompt = input.trim();
    if (!prompt) {
      showToast("先写点什么再发送", "info");
      return;
    }
    if (!current.session) {
      newSession().then((session) => {
        if (session) send();
      });
      return;
    }

    /* 草稿 id 不是真实会话 id：传 null 让 Rust 创建日志，再用返回值 adopt 真实 id。 */
    const sessionId = current.session && !current.session.draft ? current.session.id : null;
    setInput("");
    dispatch({ type: "run/start", prompt });
    scrollToBottom();
    void refreshRuns();

    /* settled 防止“命令失败但流式事件已经收尾”时再写一次 run/fail。 */
    let settled = false;
    bridge
      /* Channel 与 turn-event 会各收到同一条事件；只消费 turn-event，避免重复写入。 */
      .turnSubmit({ sessionId, prompt, onEvent: () => {} })
      .then((result) => {
        settled = true;
        adoptRunResult(result);
        const adopted = result && result.sessionId ? result.sessionId : null;
        refreshSessions(adopted || undefined);
        void refreshRuns();
        if (adopted) refreshProjections(adopted);
      })
      .catch((err: unknown) => {
        if (settled) return;
        dispatch({ type: "run/fail", message: messageOf(err) });
      });
  }, [adoptRunResult, bridge, input, newSession, refreshProjections, refreshRuns, refreshSessions, scrollToBottom, showToast]);

  /** 请求中止当前轮；run/finished 事件仍会正常收尾。 */
  const abortTurn = useCallback(() => {
    if (!stateRef.current.run) return;
    dispatch({ type: "run/aborting" });
    const session = stateRef.current.session;
    bridge
      .turnAbort(session ? session.id : undefined)
      .catch((err: unknown) => showToast("停止失败：" + messageOf(err), "error"));
  }, [bridge, showToast]);

  /* 右栏宽度：拖动结束后才落盘；用户拖过一次就算“有主”，首次打开不再按视口估宽。 */
  const commitPanelW = useCallback((width: number) => {
    panelTouchedRef.current = true;
    panelWRef.current = width;
    writeFlag(PANEL_W_KEY, String(width));
  }, []);

  /* 侧栏宽度：同上；收起会把宽度重置回 280，展开时从 280 开始。 */
  const commitSidebarW = useCallback((width: number) => {
    sidebarWRef.current = width;
    writeFlag(SIDEBAR_W_KEY, String(width));
  }, []);

  /* 断点监听：只改“自动”状态，不碰用户偏好；回到宽屏时手动选择自然恢复。 */
  useEffect(() => {
    const media = [
      { list: window.matchMedia("(max-width: 767px)"), apply: setNarrow },
      { list: window.matchMedia("(max-width: 1023px)"), apply: setAutoCollapsed },
      { list: window.matchMedia("(max-width: 899px)"), apply: setAutoPanelClosed },
    ];
    const offs = media.map(({ list, apply }) => {
      const onChange = () => apply(list.matches);
      onChange();
      list.addEventListener("change", onChange);
      return () => list.removeEventListener("change", onChange);
    });
    return () => offs.forEach((off) => off());
  }, []);

  /* 离开窄屏就别留着抽屉遮罩，否则宽屏下会挡住主列。 */
  useEffect(() => {
    if (!narrow) setDrawerOpen(false);
  }, [narrow]);

  /* 检查和侧栏开关写 localStorage；窄屏下右栏由断点自动关闭，不落盘。 */
  const toggleInspector = useCallback((force?: boolean) => {
    const next = typeof force === "boolean" ? force : !inspectorOpenRef.current;
    inspectorOpenRef.current = next;
    writeFlag(INSPECTOR_KEY, next ? "1" : "0");
    setInspectorOpen(next);
    /* 首次打开右栏：按视口 45% 估算一个舒服的宽度，钳在 300–360。 */
    if (next && !panelTouchedRef.current) setPanelW(clamp(Math.round(window.innerWidth * 0.45), PANEL_MIN, PANEL_MAX));
  }, []);

  const toggleSidebar = useCallback(
    (force?: boolean) => {
      /* 窄屏：侧栏是抽屉，开关只影响滑入与遮罩，不算用户偏好。 */
      if (narrowRef.current) {
        setDrawerOpen((open) => (typeof force === "boolean" ? !force : !open));
        return;
      }
      const collapsed = typeof force === "boolean" ? force : !stateRef.current.collapsed;
      dispatch({ type: "ui/collapsed", collapsed });
      writeFlag(COLLAPSE_KEY, collapsed ? "1" : "0");
      /* 收起后宽度归默认：展开时从 280 开始，避免轨道状态下留一个奇怪的数值。 */
      if (collapsed) {
        sidebarWRef.current = SIDEBAR_DEFAULT;
        setSidebarW(SIDEBAR_DEFAULT);
      }
    },
    [],
  );

  const refreshSchedules = useCallback(() => {
    setSchedulesState("正在读取…");
    bridge
      .scheduleList()
      .then((list) => {
        setSchedules(list);
        setSchedulesState(list.length ? "" : "还没有定时任务");
      })
      .catch((err: unknown) => setSchedulesState("定时任务读取失败：" + messageOf(err)));
  }, [bridge]);

  const createSchedule = useCallback(
    (input: ScheduleInput): Promise<boolean> =>
      bridge
        .scheduleCreate(input)
        .then(() => {
          showToast("定时任务已创建", "info");
          refreshSchedules();
          return true;
        })
        .catch((err: unknown) => {
          showToast("创建失败：" + messageOf(err), "error");
          return false;
        }),
    [bridge, refreshSchedules, showToast],
  );

  const toggleSchedule = useCallback(
    (id: string, paused: boolean): Promise<void> =>
      bridge
        .scheduleToggle(id, paused)
        .then(() => refreshSchedules())
        .catch((err: unknown) => {
          showToast("操作失败：" + messageOf(err), "error");
        }),
    [bridge, refreshSchedules, showToast],
  );

  const deleteSchedule = useCallback(
    (id: string): Promise<void> =>
      bridge
        .scheduleDelete(id)
        .then(() => {
          showToast("定时任务已删除", "info");
          refreshSchedules();
        })
        .catch((err: unknown) => {
          showToast("删除失败：" + messageOf(err), "error");
        }),
    [bridge, refreshSchedules, showToast],
  );

  /* 行内编辑保存：成功才刷新列表并提示；失败时返回 false，让面板保留编辑内容便于重试。 */
  const updateSchedule = useCallback(
    (id: string, input: ScheduleInput): Promise<boolean> =>
      bridge
        .scheduleUpdate(id, input)
        .then(() => {
          showToast("定时任务已更新", "info");
          refreshSchedules();
          return true;
        })
        .catch((err: unknown) => {
          showToast("更新失败：" + messageOf(err), "error");
          return false;
        }),
    [bridge, refreshSchedules, showToast],
  );

  /* 取消正在跑的这一轮；返回 false 表示后台轮已自然结束，不算失败。 */
  const cancelSchedule = useCallback(
    (id: string): Promise<boolean> =>
      bridge
        .scheduleCancel(id)
        .then((cancelled) => {
          showToast(cancelled ? "已请求取消本轮" : "这一轮已经跑完了", "info");
          refreshSchedules();
          return cancelled;
        })
        .catch((err: unknown) => {
          showToast("取消失败：" + messageOf(err), "error");
          return false;
        }),
    [bridge, refreshSchedules, showToast],
  );

  const refreshPlugins = useCallback(() => {
    setPluginsState("正在读取…");
    bridge
      .pluginsGet()
      .then((next) => {
        setPlugins(next);
        setPluginsState(next.rows.length ? "" : "没有可配置的插件");
      })
      .catch((err: unknown) => setPluginsState("插件清单读取失败：" + messageOf(err)));
  }, [bridge]);

  /* 保存后重读一次：Rust 会把改动合并进 plugins.toml，并重新装配给出新的报告。 */
  const savePlugins = useCallback(
    (patches: PluginPatch[]): Promise<boolean> => {
      if (patches.length === 0) {
        showToast("插件配置没有改动", "info");
        return Promise.resolve(true);
      }
      return bridge
        .pluginsSet(patches)
        .then((next) => {
          setPlugins(next);
          showToast("插件配置已保存，下一轮对话生效", "info");
          return true;
        })
        .catch((err: unknown) => {
          showToast("插件配置保存失败：" + messageOf(err), "error");
          return false;
        });
    },
    [bridge, showToast],
  );
  const openSettings = useCallback(() => {
    setUsage(null);
    setUsageState("正在读取…");
    setSettingsOpen(true);
    refreshSchedules();
    refreshPlugins();
    bridge
      .usageSummary()
      .then((summary) => setUsage(summary))
      .catch((err: unknown) => setUsageState("用量读取失败：" + messageOf(err)));
  }, [bridge, refreshPlugins, refreshSchedules]);

  const saveSettings = useCallback(
    (patch: SettingsPatch) => {
      bridge
        .settingsSet(patch)
        .then((view) => {
          dispatch({ type: "boot/settings", settings: view });
          setSettingsOpen(false);
          showToast("设置已保存并生效", "info");
          return refreshSessions();
        })
        .catch((err: unknown) => showToast("保存失败：" + messageOf(err), "error"));
    },
    [bridge, refreshSessions, showToast],
  );

  /* ----------------------------------------------------------- 快捷键 -- */

  /* 全局键盘：Ctrl/Cmd+K 新会话、+B 侧栏、+J 检查器；Esc 按优先级逐层关闭/中止。 */
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const mod = event.metaKey || event.ctrlKey;
      if (mod && !event.shiftKey && !event.altKey) {
        const key = String(event.key).toLowerCase();
        if (key === "k") {
          event.preventDefault();
          newSession();
          return;
        }
        if (key === "b") {
          event.preventDefault();
          toggleSidebar();
          return;
        }
        if (key === "j") {
          event.preventDefault();
          toggleInspector();
          return;
        }
      }
      if (event.key !== "Escape") return;
      /* 有弹窗时 Esc 交给弹窗自己处理，不在这里中止 turn。 */
      if (settingsOpen || confirm.open || approval || question) return;
      /* 窄屏抽屉优先：先关抽屉，再轮到重命名/搜索/中止。 */
      if (drawerOpen) {
        event.preventDefault();
        setDrawerOpen(false);
        return;
      }
      if (stateRef.current.renaming) {
        event.preventDefault();
        dispatch({ type: "ui/rename", id: null });
        return;
      }
      const search = document.getElementById("searchInput") as HTMLInputElement | null;
      if (search && document.activeElement === search && stateRef.current.searchQuery) {
        event.preventDefault();
        clearSearch();
        search.blur();
        return;
      }
      if (stateRef.current.run) {
        event.preventDefault();
        abortTurn();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [abortTurn, approval, clearSearch, confirm.open, drawerOpen, newSession, question, settingsOpen, toggleInspector, toggleSidebar]);

  /* --------------------------------------------------------------- 启动 -- */

  /* 启动只跑一次：订阅审批/提问、读设置与会话列表、打开最近会话（没有则开草稿）。 */
  useEffect(() => {
    if (bootedRef.current) return;
    bootedRef.current = true;

    dispatch({ type: "boot/mode", mode: bridge.kind, label: bridge.kind === "mock" ? "Mock" : "Tauri" });
    applyTheme(readFlag(THEME_KEY, "dark") !== "light");
    if (readFlag(COLLAPSE_KEY, "0") === "1") dispatch({ type: "ui/collapsed", collapsed: true });
    setInspectorOpen(readFlag(INSPECTOR_KEY, "1") !== "0");

    /* 最大化状态随窗口尺寸变化，用防抖避免拖动时频繁 IPC。 */
    let resizeTimer = 0;
    const onResize = () => {
      window.clearTimeout(resizeTimer);
      resizeTimer = window.setTimeout(syncMaximized, 120);
    };
    if (bridge.kind !== "mock") {
      document.documentElement.dataset.shell = "window";
      syncMaximized();
      window.addEventListener("resize", onResize);
    }

    let unlistenApproval: (() => void) | null = null;
    let unlistenQuestion: (() => void) | null = null;
    /* 定时任务与后台会话的事件订阅：fire 后让侧栏/设置面板自己刷新，不必等用户手动重开。 */
    let unlistenSchedules: (() => void) | null = null;
    let unlistenSessions: (() => void) | null = null;
    /* 全局 turn 事件订阅：后台会话的流式内容也靠它落进各自视图。 */
    let unlistenTurn: (() => void) | null = null;
    let disposed = false;

    const boot = async () => {
      try {
        unlistenApproval = await bridge.onApprovalRequested(handleApprovalRequest);
      } catch {
        unlistenApproval = null;
      }
      try {
        unlistenQuestion = await bridge.onQuestionAsked(handleQuestionAsked);
      } catch {
        unlistenQuestion = null;
      }
      try {
        unlistenSchedules = await bridge.onSchedulesChanged(() => refreshSchedules());
      } catch {
        unlistenSchedules = null;
      }
      try {
        unlistenSessions = await bridge.onSessionsChanged(() => {
          void refreshSessions();
        });
      } catch {
        unlistenSessions = null;
      }
      try {
        unlistenTurn = await bridge.listenTurnEvents(handleTurnEvent);
      } catch {
        unlistenTurn = null;
      }
      if (disposed) return;
      try {
        const [settings, sessions] = await Promise.all([
          bridge.settingsGet().catch(() => null),
          bridge.sessionList().catch(() => [] as SessionSummary[]),
        ]);
        if (disposed) return;
        dispatch({ type: "boot/settings", settings });
        dispatch({ type: "sessions/set", sessions });
        dispatch({ type: "boot/ready" });
        void refreshRuns();
        const initial = bridge.pickInitialSession(sessions);
        if (initial) {
          await openSession(initial, { silent: true });
          return;
        }
        await newSession();
      } catch (err) {
        if (disposed) return;
        showToast("初始化失败：" + messageOf(err), "error");
        await newSession();
      }
    };
    void boot();

    /* 卸载时取消事件订阅与 resize 监听，防止 StrictMode 双挂载后重复弹审批。 */
    return () => {
      disposed = true;
      window.clearTimeout(resizeTimer);
      if (bridge.kind !== "mock") window.removeEventListener("resize", onResize);
      if (unlistenApproval) unlistenApproval();
      if (unlistenQuestion) unlistenQuestion();
      if (unlistenSchedules) unlistenSchedules();
      if (unlistenSessions) unlistenSessions();
      if (unlistenTurn) unlistenTurn();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /* 运行中列表每 1 秒对账一次：切换会话时立刻重读，避免依赖额外事件。 */
  useEffect(() => {
    void refreshRuns();
    const timer = window.setInterval(() => {
      void refreshRuns();
    }, 1000);
    return () => window.clearInterval(timer);
  }, [refreshRuns, state.session?.id]);

  /* --------------------------------------------------------------- 视图派生 -- */

  /* 状态栏/检查器用的汇总值都由 blocks 现算，不额外存一份统计状态。 */
  const running = !!state.run;
  const blocks = state.blocks;
  const idle = !running && blocks.length === 0;

  /* 侧栏运行指示：内存里正在跑的视图 ∪ 后端 turn_running() 返回的轮次。 */
  const runningIds = runningSessionIds(state.views);
  const sidebarRunningIds = Array.from(new Set([...runningIds, ...runs.map((run) => run.sessionId)])).filter((id) => {
    const view = state.views[id];
    return view ? isSessionRunning(view) : true;
  });
  /* schedule 触发的轮次在侧栏显示 schedule: <id>；普通轮次不覆盖会话标题。 */
  const runTitles: Record<string, string> = {};
  for (const run of runs) {
    const label = runTitle(run);
    if (label) runTitles[run.sessionId] = label;
  }

  let tools = 0;
  let tokens = 0;
  let inputTotal = 0;
  let outputTotal = 0;
  for (const block of blocks) {
    if (block.kind === "tool") tools += 1;
    if (block.kind === "assistant" && block.tools.length) tools += block.tools.length;
    if (block.kind === "assistant" && block.usage) {
      inputTotal += block.usage.inputTokens;
      outputTotal += block.usage.outputTokens;
      tokens += block.usage.inputTokens + block.usage.outputTokens;
    }
  }
  if (tokens === 0 && state.lastUsage) tokens = state.lastUsage.inputTokens + state.lastUsage.outputTokens;
  if (tokens === 0 && state.lastUsage) {
    inputTotal = state.lastUsage.inputTokens;
    outputTotal = state.lastUsage.outputTokens;
  }

  const runningTools: ToolState[] = state.run
    ? state.run.toolOrder.map((id) => state.run!.tools[id]).filter((tool): tool is ToolState => !!tool && tool.status === "running")
    : [];
  /* 最近若干次工具调用：从尾部倒查，给检查器做活动列表。 */
  const recentTools: ToolState[] = [];
  for (let index = blocks.length - 1; index >= 0 && recentTools.length < 4; index -= 1) {
    const block = blocks[index]!;
    const candidates = block.kind === "tool" ? [block] : block.kind === "assistant" ? block.tools : [];
    for (let at = candidates.length - 1; at >= 0 && recentTools.length < 4; at -= 1) {
      const tool = candidates[at]!;
      if (tool.status !== "running") recentTools.push(tool);
    }
  }
  /* 待办投影只读；缺失或类型不对时按 0 处理。 */
  const todosProjection = state.projections.todos as { total?: number; completed?: number } | undefined;
  const todosTotal = typeof todosProjection?.total === "number" ? todosProjection.total : 0;
  const todosDone = typeof todosProjection?.completed === "number" ? todosProjection.completed : 0;

  /* 输入框下方提示：运行中显示本轮已流出的近似 token，空闲时显示输入估算或上轮用量。 */
  const tokenParts: string[] = [];
  if (running && state.run) {
    let streamed = 0;
    for (const segment of state.run.segments) if (segment.kind === "text") streamed += segment.text.length;
    tokenParts.push("本轮 ≈ " + formatTokens(estimateTokens("x".repeat(streamed + 1))) + " tokens");
  } else {
    const typed = estimateTokens(input);
    if (typed > 0) tokenParts.push("≈ " + formatTokens(typed) + " tokens");
    else if (state.lastUsage) tokenParts.push("上一轮 " + formatTokens(state.lastUsage.inputTokens + state.lastUsage.outputTokens) + " tokens");
    else tokenParts.push("0 tokens");
  }
  const status: TurnStatus = running && state.run?.status === "aborting" ? "aborting" : state.status;
  const title = state.session?.title || "新会话";
  const cwd = state.session?.cwd || "";
  const model = state.settings?.model || "deepseek-chat";
  /* 生效值：手动偏好与断点自动值合并；断点只影响展示，不写盘。 */
  const collapsed = !narrow && (state.collapsed || autoCollapsed);
  const inspectorShown = inspectorOpen && !autoPanelClosed;
  /* T2b：Windows 上窗口无系统标题栏，顶栏即标题栏。标记给样式和以后接
   * 系统 overlay 用；不参与布局，布局仍由 --dr-titlebar-h 决定。 */
  const windowsTitlebar =
    typeof navigator !== "undefined" && /Windows/i.test(navigator.userAgent);
  const pillState = status === "aborting" ? "running" : status;
  const contextRatio = tokens / CONTEXT_BUDGET;
  /* 三栏宽度以 CSS 变量下发给 .app，避免在 documentElement 上全局 setProperty。 */
  const shellStyle = { "--dr-sidebar-w": sidebarW + "px", "--dr-panel-w": panelW + "px" } as CSSProperties;

  return (
    <>
      <div
        className="app"
        id="app"
        data-collapsed={collapsed ? "true" : "false"}
        data-inspector={inspectorOpen ? "true" : "false"}
        data-inspector-visible={inspectorShown ? "true" : "false"}
        data-narrow={narrow ? "true" : "false"}
        data-drawer-open={drawerOpen ? "true" : "false"}
        data-windows-titlebar={windowsTitlebar ? "true" : "false"}
        style={shellStyle}
      >
        <Sidebar
          sessions={state.sessions}
          currentId={state.session?.id ?? null}
          runningIds={sidebarRunningIds}
          runTitles={runTitles}
          collapsed={collapsed}
          narrow={narrow}
          onExpand={() => toggleSidebar(false)}
          renamingId={state.renaming}
          searchQuery={state.searchQuery}
          searchLoading={state.searchLoading}
          searchResults={state.searchResults ? state.searchResults.hits : null}
          searchError={state.searchError}
          modeLabel={state.label}
          version="v0.1"
          onNew={() => {
            setDrawerOpen(false);
            void newSession();
          }}
          onSelect={(id) => {
            setDrawerOpen(false);
            clearSearch();
            void openSession(id);
          }}
          onStartRename={(id) => dispatch({ type: "ui/rename", id })}
          onRename={(id, nextTitle) => commitRename(id, nextTitle)}
          onCancelRename={() => dispatch({ type: "ui/rename", id: null })}
          onDelete={(id, sessionTitle) => confirmDelete(id, sessionTitle)}
          onSearch={onSearch}
          onCollapse={() => toggleSidebar(true)}
          onSettings={openSettings}
        />

        {narrow && drawerOpen ? (
          <div className="drawer-backdrop" aria-hidden="true" onClick={() => setDrawerOpen(false)} />
        ) : null}

        <main className="main" id="main">
          {/* 侧栏拖拽柄贴主列左缘：只在侧栏展开时出现（收起轨道/窄屏抽屉时隐藏）。 */}
          <ResizeHandle
            side="sidebar"
            value={sidebarW}
            min={SIDEBAR_MIN}
            max={SIDEBAR_MAX}
            onChange={setSidebarW}
            onCommit={commitSidebarW}
          />
          <Topbar
            collapsed={collapsed}
            narrow={narrow}
            onMenu={() => toggleSidebar(false)}
            dark={dark}
            maximized={maximized}
            onExpand={() => toggleSidebar(false)}
            onToggleTheme={() => applyTheme(!dark)}
            onMinimize={() => void bridge.windowControl("minimize")}
            onMaximize={toggleMaximize}
            onClose={() => void bridge.windowControl("close")}
            onPointerDown={(event) => {
              if (event.button !== 0) return;
              const target = event.target as HTMLElement;
              if (target.closest("button, .chip, input, select, textarea")) return;
              void bridge.windowStartDrag();
            }}
            onDoubleClick={(event) => {
              const target = event.target as HTMLElement;
              if (target.closest("button, .chip, input, select, textarea")) return;
              toggleMaximize();
            }}
          />

          <section className="view" id="view" aria-label="对话">
            <div className="page-head">
              <div className="page-head-text">
                <h1 className="session-title" id="sessionTitle">
                  {title}
                </h1>
                <p className="session-meta">
                  <span className="meta-label" id="metaLabel" hidden={!cwd}>
                    CWD
                  </span>
                  <span className="cwd-text" id="cwdText" title={cwd} hidden={!cwd}>
                    {cwd}
                  </span>
                  <span className="meta-sep" aria-hidden="true" hidden={!cwd}></span>
                </p>
              </div>
              <div className="page-head-actions">
                {/* 原本在顶栏的状态 chip：e2e 依赖 #statusPill/#statusLabel，位置迁到会话头部。 */}
                <div className="chip chip-status" id="statusPill" data-state={pillState} title={"本轮状态：" + (STATUS_LABEL[status] || STATUS_LABEL.idle)}>
                  <span className="status-dot" aria-hidden="true"></span>
                  <span className="status-label" id="statusLabel">
                    {STATUS_LABEL[status] || STATUS_LABEL.idle}
                  </span>
                </div>
                {/* <900 时右栏按断点自动关闭、没有可看的列，开关一并不渲染，避免点不动的按钮。 */}
                {autoPanelClosed ? null : (
                  <button
                    className={"icon-btn inspector-btn" + (inspectorShown ? " is-active" : "")}
                    id="inspectorToggle"
                    type="button"
                    aria-label="切换检查器"
                    aria-pressed={inspectorShown}
                    title="检查器 (Ctrl+J)"
                    onClick={() => toggleInspector()}
                  >
                    <svg className="icon" aria-hidden="true">
                      <use href="#i-panel" />
                    </svg>
                  </button>
                )}
              </div>
            </div>

            <div
              className="scroll"
              id="scroll"
              role="log"
              aria-live="polite"
              aria-relevant="additions text"
              aria-label="消息流"
              tabIndex={-1}
              ref={scrollRef}
            >
              {idle ? (
                <Hero
                  onPick={(prompt) => {
                    setInput(prompt);
                    window.setTimeout(() => inputRef.current?.focus(), 0);
                  }}
                />
              ) : null}
              <Flow blocks={blocks} run={state.run} />
              <div className="flow-tail" id="flowTail" aria-hidden="true" hidden={!running && blocks.length === 0}></div>
            </div>

            <div className="composer-seat">
              <TaskPanel projections={state.projections} open={taskPanelOpen} onToggle={() => setTaskPanelOpen((open) => !open)} />
              <ErrorBarView error={state.errorBar as ErrorBar | null} onClose={() => dispatch({ type: "error/dismiss" })} />
              <Composer
                value={input}
                onChange={setInput}
                onSend={send}
                onStop={abortTurn}
                running={running}
                model={model}
                contextRatio={contextRatio}
                tokenLabel={tokenParts.join(" · ")}
                inputRef={inputRef}
                onKeyDown={(event) => {
                  if (event.key !== "Enter" || event.shiftKey) return;
                  if (event.nativeEvent.isComposing) return;
                  event.preventDefault();
                  send();
                }}
              />
            </div>
          </section>
        </main>

        <Inspector
          open={inspectorShown}
          cwd={cwd}
          sessionId={state.session && !state.session.draft ? state.session.id : null}
          model={model}
          baseUrl={state.settings?.baseUrl || ""}
          dataDir={state.settings?.dataDir || ""}
          modeLabel={state.label}
          askShell={state.settings?.askShell ?? true}
          status={status}
          messages={blocks.length}
          tools={tools}
          tokens={tokens}
          inputTokens={inputTotal}
          outputTokens={outputTotal}
          todosDone={todosDone}
          todosTotal={todosTotal}
          projections={state.projections}
          runningTools={runningTools}
          runs={runs}
          recentTools={recentTools}
          handle={
            <ResizeHandle
              side="panel"
              value={panelW}
              min={PANEL_MIN}
              max={PANEL_MAX}
              onChange={setPanelW}
              onCommit={commitPanelW}
            />
          }
          onClose={() => toggleInspector(false)}
        />
      </div>

      <div className="toast" id="toast" role="status" aria-live="polite" data-tone={toast?.tone ?? "info"} hidden={!toast}>
        {toast?.message ?? ""}
      </div>

      {state.settings ? (
        <SettingsDialog
          open={settingsOpen}
          view={state.settings}
          usage={usage}
          usageState={usageState}
          dark={dark}
          schedules={schedules}
          schedulesState={schedulesState}
          onScheduleCreate={createSchedule}
          onScheduleUpdate={updateSchedule}
          onScheduleToggle={toggleSchedule}
          onScheduleDelete={deleteSchedule}
          onScheduleCancel={cancelSchedule}
          plugins={plugins}
          pluginsState={pluginsState}
          onPluginsSave={savePlugins}
          onClose={() => setSettingsOpen(false)}
          onSave={saveSettings}
          onThemeChange={(nextDark) => applyTheme(nextDark)}
        />
      ) : null}

      <ConfirmDialog
        open={confirm.open}
        title={confirm.title}
        text={confirm.text}
        confirmLabel={confirm.okLabel}
        onCancel={() => setConfirm((current) => ({ ...current, open: false, onConfirm: null }))}
        onConfirm={() => {
          const action = confirm.onConfirm;
          setConfirm((current) => ({ ...current, open: false, onConfirm: null }));
          if (action) action();
        }}
      />

      <QuestionDialog
        request={question}
        onSubmit={(answer) => resolveQuestion(answer)}
        onDismiss={() => resolveQuestion(null)}
      />

      <ApprovalDialog request={approval} onDecide={resolveApproval} />
    </>
  );
}

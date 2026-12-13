import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from "react";
import { createBridge } from "./bridge";
import { estimateTokens, initialState, reduce } from "./store";
import type {
  ApprovalRequestPayload,
  ErrorBar,
  QuestionAnswerPayload,
  QuestionAsked,
  SessionLoad,
  ScheduleEntry,
  ScheduleInput,
  SessionSummary,
  SettingsPatch,
  ToolState,
  TurnEvent,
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
import { Statusbar } from "./components/Statusbar";
import { TaskPanel } from "./components/TaskPanel";
import { Topbar } from "./components/Topbar";

const THEME_KEY = "dr.theme";
const COLLAPSE_KEY = "dr.collapsed";
const INSPECTOR_KEY = "dr.inspector";

function readFlag(key: string, fallback: string): string {
  try {
    const value = localStorage.getItem(key);
    return value == null ? fallback : value;
  } catch {
    return fallback;
  }
}

function writeFlag(key: string, value: string): void {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* file:// may refuse storage; the UI still works without persistence */
  }
}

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

function formatTokens(count: number): string {
  const n = Number(count) || 0;
  if (n < 1000) return String(n);
  return (n / 1000).toFixed(1).replace(/\.0$/, "") + "k";
}

interface ToastState {
  message: string;
  tone: "info" | "warn" | "error";
}

interface ConfirmState {
  open: boolean;
  title: string;
  text: string;
  okLabel: string;
  onConfirm: (() => void) | null;
}

export default function App() {
  const bridge = useMemo(() => createBridge(), []);
  const [state, dispatch] = useReducer(reduce, undefined, initialState);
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
  const [taskPanelOpen, setTaskPanelOpen] = useState(true);
  const [inspectorOpen, setInspectorOpen] = useState(true);
  const [inspectorVisible, setInspectorVisible] = useState(false);
  const [approval, setApproval] = useState<ApprovalRequestPayload | null>(null);
  const [question, setQuestion] = useState<QuestionAsked | null>(null);

  const inputRef = useRef<HTMLTextAreaElement | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const stickRef = useRef(true);
  const toastTimerRef = useRef<number>(0);
  const searchTimerRef = useRef<number>(0);
  const approvalQueueRef = useRef<ApprovalRequestPayload[]>([]);
  const approvalRef = useRef<ApprovalRequestPayload | null>(null);
  const questionRef = useRef<QuestionAsked | null>(null);
  const bootedRef = useRef(false);

  const showToast = useCallback((message: string, tone: "info" | "warn" | "error" = "info") => {
    setToast({ message, tone });
    window.clearTimeout(toastTimerRef.current);
    toastTimerRef.current = window.setTimeout(() => setToast(null), 2200);
  }, []);

  /* ------------------------------------------------------------ theme -- */

  const applyTheme = useCallback((nextDark: boolean) => {
    if (nextDark) document.body.setAttribute("data-ds-dark-theme", "");
    else document.body.removeAttribute("data-ds-dark-theme");
    setDark(nextDark);
    writeFlag(THEME_KEY, nextDark ? "dark" : "light");
  }, []);

  /* ------------------------------------------------------ window chrome -- */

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
    window.setTimeout(syncMaximized, 60);
  }, [bridge, syncMaximized]);

  /* ------------------------------------------------------------- scroll -- */

  const scrollToBottom = useCallback(() => {
    stickRef.current = true;
    const box = scrollRef.current;
    if (box) box.scrollTop = box.scrollHeight;
  }, []);

  const scrollIfStuck = useCallback((force: boolean) => {
    const box = scrollRef.current;
    if (!box) return;
    const distance = box.scrollHeight - box.scrollTop - box.clientHeight;
    if (force || stickRef.current || distance < 120) {
      box.scrollTop = box.scrollHeight;
      stickRef.current = true;
    }
  }, []);

  useEffect(() => {
    scrollIfStuck(false);
  }, [state.blocks, state.run, scrollIfStuck]);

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

  /* --------------------------------------------------------------- data -- */

  const openSession = useCallback(
    (sessionId: string | null, opts?: { silent?: boolean }) => {
      if (!sessionId) return Promise.resolve<SessionLoad | null>(null);
      return bridge
        .sessionLoad(sessionId)
        .then((load) => {
          if (!load || !load.id) {
            if (!opts?.silent) showToast("会话不存在或已损坏", "error");
            return null;
          }
          dispatch({ type: "session/select", sessionId: load.id, load });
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

  const newSession = useCallback(() => {
    if (stateRef.current.run) {
      showToast("本轮还在运行，先停止再新建会话", "warn");
      return Promise.resolve<SessionSummary | null>(null);
    }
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
        /* a refresh failure must never break the conversation */
      });
  }, [bridge]);

  /* ------------------------------------------------------------- search -- */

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

  /* Copy-to-clipboard feedback arrives as a DOM CustomEvent so transcript
   * components do not need a toast prop threaded through every block. */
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

  /* ----------------------------------------------------------- approval -- */

  const showNextApproval = useCallback(() => {
    const next = approvalQueueRef.current.length ? approvalQueueRef.current.shift()! : null;
    approvalRef.current = next;
    setApproval(next);
  }, []);

  const handleApprovalRequest = useCallback(
    (payload: ApprovalRequestPayload) => {
      if (!payload || !payload.approvalId) return;
      approvalQueueRef.current.push(payload);
      if (!approvalRef.current) showNextApproval();
    },
    [showNextApproval],
  );

  const resolveApproval = useCallback(
    (allowed: boolean) => {
      const request = approvalRef.current;
      approvalRef.current = null;
      setApproval(null);
      if (request) {
        bridge
          .decideApproval(request.approvalId, allowed)
          .then((found) => {
            if (!found) showToast("确认已超时，调用按拒绝处理", "warn");
          })
          .catch((err: unknown) => showToast("确认失败：" + messageOf(err), "error"));
      }
      showNextApproval();
    },
    [bridge, showNextApproval, showToast],
  );

  /* ----------------------------------------------------------- question -- */

  const handleQuestionAsked = useCallback((payload: QuestionAsked) => {
    if (!payload || !payload.questionId) return;
    /* agent 一次只提问一个，新问题直接替换掉还没回答的旧问题。 */
    questionRef.current = payload;
    setQuestion(payload);
  }, []);

  const resolveQuestion = useCallback(
    (answer: string | null) => {
      const request = questionRef.current;
      questionRef.current = null;
      setQuestion(null);
      if (!request) return;
      const payload: QuestionAnswerPayload =
        answer === null
          ? { questionId: request.questionId, dismissed: true }
          : { questionId: request.questionId, answer };
      bridge
        .questionAnswer(payload)
        .then((found) => {
          if (!found) showToast("提问已超时，已按跳过处理", "warn");
        })
        .catch((err: unknown) => showToast("回答失败：" + messageOf(err), "error"));
    },
    [bridge, showToast],
  );

  /* ------------------------------------------------------------ actions -- */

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

  const adoptRunResult = useCallback((result: { sessionId?: string } | null) => {
    if (!result || !result.sessionId) return;
    const current = stateRef.current.session;
    if (!current) return;
    if (current.id !== result.sessionId || current.draft) {
      dispatch({ type: "session/adopt", sessionId: result.sessionId, title: current.title });
    }
  }, []);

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

  const handleTurnEvent = useCallback(
    (event: TurnEvent) => {
      if (!event || typeof event.type !== "string") return;
      dispatch({ type: "run/event", event });
      if (event.type === "turn_finished") refreshSessions();
      if (event.type === "text_delta" || event.type === "turn_started") scrollToBottom();
    },
    [refreshSessions, scrollToBottom],
  );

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

    /* A draft (or no session at all) is not a real session id: let Rust create
     * the log and adopt the id it returns. */
    const sessionId = current.session && !current.session.draft ? current.session.id : null;
    setInput("");
    dispatch({ type: "run/start", prompt });
    scrollToBottom();

    let settled = false;
    bridge
      .turnSubmit({ sessionId, prompt, onEvent: handleTurnEvent })
      .then((result) => {
        settled = true;
        adoptRunResult(result);
        const adopted = result && result.sessionId ? result.sessionId : null;
        refreshSessions(adopted || undefined);
        if (adopted) refreshProjections(adopted);
      })
      .catch((err: unknown) => {
        if (settled) return;
        dispatch({ type: "run/fail", message: messageOf(err) });
      });
  }, [adoptRunResult, bridge, handleTurnEvent, input, newSession, refreshProjections, refreshSessions, scrollToBottom, showToast]);

  const abortTurn = useCallback(() => {
    if (!stateRef.current.run) return;
    dispatch({ type: "run/aborting" });
    bridge.turnAbort().catch((err: unknown) => showToast("停止失败：" + messageOf(err), "error"));
  }, [bridge, showToast]);

  const toggleInspector = useCallback((force?: boolean) => {
    setInspectorOpen((current) => {
      const next = typeof force === "boolean" ? force : !current;
      writeFlag(INSPECTOR_KEY, next ? "1" : "0");
      return next;
    });
  }, []);

  const toggleSidebar = useCallback(
    (force?: boolean) => {
      const collapsed = typeof force === "boolean" ? force : !stateRef.current.collapsed;
      dispatch({ type: "ui/collapsed", collapsed });
      writeFlag(COLLAPSE_KEY, collapsed ? "1" : "0");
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

  const openSettings = useCallback(() => {
    setUsage(null);
    setUsageState("正在读取…");
    setSettingsOpen(true);
    refreshSchedules();
    bridge
      .usageSummary()
      .then((summary) => setUsage(summary))
      .catch((err: unknown) => setUsageState("用量读取失败：" + messageOf(err)));
  }, [bridge, refreshSchedules]);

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

  /* ----------------------------------------------------------- shortcuts -- */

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
      if (settingsOpen || confirm.open || approval || question) return;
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
  }, [abortTurn, approval, clearSearch, confirm.open, newSession, question, settingsOpen, toggleInspector, toggleSidebar]);

  /* --------------------------------------------------------------- boot -- */

  useEffect(() => {
    if (bootedRef.current) return;
    bootedRef.current = true;

    dispatch({ type: "boot/mode", mode: bridge.kind, label: bridge.kind === "mock" ? "Mock" : "Tauri" });
    applyTheme(readFlag(THEME_KEY, "dark") !== "light");
    if (readFlag(COLLAPSE_KEY, "0") === "1") dispatch({ type: "ui/collapsed", collapsed: true });
    setInspectorOpen(readFlag(INSPECTOR_KEY, "1") !== "0");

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

    return () => {
      disposed = true;
      window.clearTimeout(resizeTimer);
      if (bridge.kind !== "mock") window.removeEventListener("resize", onResize);
      if (unlistenApproval) unlistenApproval();
      if (unlistenQuestion) unlistenQuestion();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  /* --------------------------------------------------------------- view -- */

  const running = !!state.run;
  const blocks = state.blocks;
  const idle = !running && blocks.length === 0;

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
  const recentTools: ToolState[] = [];
  for (let index = blocks.length - 1; index >= 0 && recentTools.length < 4; index -= 1) {
    const block = blocks[index]!;
    const candidates = block.kind === "tool" ? [block] : block.kind === "assistant" ? block.tools : [];
    for (let at = candidates.length - 1; at >= 0 && recentTools.length < 4; at -= 1) {
      const tool = candidates[at]!;
      if (tool.status !== "running") recentTools.push(tool);
    }
  }
  const todosProjection = state.projections.todos as { total?: number; completed?: number } | undefined;
  const todosTotal = typeof todosProjection?.total === "number" ? todosProjection.total : 0;
  const todosDone = typeof todosProjection?.completed === "number" ? todosProjection.completed : 0;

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
  if (state.settings?.model) tokenParts.push(state.settings.model);

  const status: TurnStatus = running && state.run?.status === "aborting" ? "aborting" : state.status;
  const title = state.session?.title || "新会话";
  const cwd = state.session?.cwd || "";
  const model = state.settings?.model || "deepseek-chat";

  return (
    <>
      <div className="app" id="app" data-collapsed={state.collapsed ? "true" : "false"} data-inspector={inspectorOpen ? "true" : "false"}
        data-inspector-visible={inspectorVisible ? "true" : "false"}>
        <Sidebar
          sessions={state.sessions}
          currentId={state.session?.id ?? null}
          collapsed={state.collapsed}
          renamingId={state.renaming}
          searchQuery={state.searchQuery}
          searchLoading={state.searchLoading}
          searchResults={state.searchResults ? state.searchResults.hits : null}
          searchError={state.searchError}
          modeLabel={state.label}
          version="v0.1"
          onNew={() => void newSession()}
          onSelect={(id) => {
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

        <main className="main" id="main">
          <Topbar
            model={model}
            status={status}
            collapsed={state.collapsed}
            dark={dark}
            maximized={maximized}
            inspectorOpen={inspectorOpen}
            onExpand={() => toggleSidebar(false)}
            onToggleInspector={() => toggleInspector()}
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
                  <span className="meta-hint">日志即事实 · append-only · 单写者</span>
                </p>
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

          <Statusbar
            messages={blocks.length}
            tools={tools}
            tokens={tokens}
            cwd={cwd || "—"}
            status={status}
          />
        </main>

        <Inspector
          open={inspectorOpen}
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
          inputTokens={inputTotal}
          outputTokens={outputTotal}
            todosDone={todosDone}
            todosTotal={todosTotal}
            projections={state.projections}
            runningTools={runningTools}
          recentTools={recentTools}
          onClose={() => toggleInspector(false)}
          onVisibleChange={setInspectorVisible}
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
          onScheduleToggle={toggleSchedule}
          onScheduleDelete={deleteSchedule}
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

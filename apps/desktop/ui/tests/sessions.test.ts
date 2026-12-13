/** 多会话运行态纯函数单测：事件按 sessionId 分发、running 标记、后台完成提示与视图合成。
 * 只覆盖 lib/sessions.ts 的纯逻辑，不依赖 React / DOM / bridge。
 */
import { describe, expect, it } from "vitest";
import {
  applyTurnEnvelope,
  applyTurnEvent,
  backgroundFinishedToast,
  emptySessionView,
  idleView,
  isSessionRunning,
  mergeLiveView,
  rekeyViews,
  runTitle,
  runningSessionIds,
  shortSessionId,
  startUserTurn,
  viewFromLoad,
} from "../src/lib/sessions";
import type { RunInfo, SessionLoad, SessionView, TurnEvent, TurnEventEnvelope } from "../src/types";

/** 固定时间，测试不依赖当前时钟。 */
const NOW = 1_700_000_000_000;

/** 最小 session_load 载荷。 */
function load(id: string, text = "你好"): SessionLoad {
  return {
    id,
    title: "会话 " + id,
    cwd: "D:/Code/deeprusting",
    createdAt: 1_700_000_000,
    lastSeq: 1,
    messages: [{ role: "user", text, seq: 1, createdAt: 1_700_000_000 }],
  };
}

function envelope(sessionId: string, event: TurnEvent): TurnEventEnvelope {
  return { sessionId, event };
}

function runInfo(sessionId: string, extra: Partial<RunInfo> = {}): RunInfo {
  return { sessionId, startedAt: NOW, kind: "user", ...extra };
}

describe("viewFromLoad", () => {
  it("由日志构造已载入视图", () => {
    const view = viewFromLoad(load("s1"));
    expect(view.loaded).toBe(true);
    expect(view.blocks).toHaveLength(1);
    expect(view.blocks[0]?.kind).toBe("user");
    expect(view.status).toBe("idle");
    expect(isSessionRunning(view)).toBe(false);
  });
});

describe("applyTurnEnvelope", () => {
  it("只写目标会话，其他会话保持引用不变", () => {
    const views: Record<string, SessionView> = { a: idleView(), b: idleView() };
    const next = applyTurnEnvelope(views, envelope("a", { type: "turn_started", runId: "run-1" }), NOW);
    expect(next).not.toBe(views);
    expect(next.a).not.toBe(views.a);
    expect(next.b).toBe(views.b);
    expect(isSessionRunning(next.a)).toBe(true);
    expect(next.a?.run?.runId).toBe("run-1");
    expect(next.a?.status).toBe("running");
  });

  it("turn_finished 后 running 标记消失", () => {
    const views: Record<string, SessionView> = { a: idleView() };
    const started = applyTurnEnvelope(views, envelope("a", { type: "turn_started" }), NOW);
    expect(isSessionRunning(started.a)).toBe(true);
    const finished = applyTurnEnvelope(started, envelope("a", { type: "turn_finished", status: "completed" }), NOW + 500);
    expect(isSessionRunning(finished.a)).toBe(false);
    expect(finished.a?.status).toBe("done");
  });

  it("无影响的事件不会凭空造会话", () => {
    const views: Record<string, SessionView> = {};
    expect(applyTurnEnvelope(views, envelope("ghost", { type: "text_delta", text: "" }), NOW)).toBe(views);
  });
});

describe("startUserTurn", () => {
  it("乐观插入用户块并立即标记 running", () => {
    const view = startUserTurn(idleView(), "跑测试", { runId: "run-9", now: NOW });
    expect(view.blocks).toHaveLength(1);
    expect(view.blocks[0]?.kind).toBe("user");
    expect(view.loaded).toBe(true);
    expect(view.status).toBe("running");
    expect(isSessionRunning(view)).toBe(true);
    expect(view.run?.runId).toBe("run-9");
  });
});

describe("applyTurnEvent 收尾", () => {
  it("aborted 追加系统块并回到 idle", () => {
    const running = startUserTurn(idleView(), "停掉", { now: NOW });
    const stopped = applyTurnEvent(running, { type: "turn_finished", status: "aborted", reason: { kind: "aborted", by: "user" } }, NOW + 1000);
    expect(stopped.status).toBe("idle");
    expect(isSessionRunning(stopped)).toBe(false);
    expect(stopped.blocks[stopped.blocks.length - 1]?.kind).toBe("system");
    expect(stopped.errorBar).toBeNull();
  });

  it("error 收尾写入错误提示条", () => {
    const running = startUserTurn(idleView(), "跑一下", { now: NOW });
    const failed = applyTurnEvent(running, { type: "turn_finished", status: "error", reason: { kind: "error", message: "上游 429" } }, NOW + 1000);
    expect(failed.status).toBe("error");
    expect(failed.errorBar?.title).toBe("本轮执行失败");
    expect(failed.errorBar?.text).toBe("上游 429");
  });
});

describe("runTitle", () => {
  it("schedule 轮优先用 title，其次拼 schedule: <id>", () => {
    expect(runTitle(runInfo("session-1", { kind: "schedule", scheduleId: "sch-1" }))).toBe("schedule: sch-1");
    expect(runTitle(runInfo("session-1234567890abcdef", { kind: "schedule" }))).toBe("schedule: …90abcdef");
    expect(runTitle(runInfo("s", { title: "日报汇总", kind: "schedule" }))).toBe("日报汇总");
    expect(runTitle(runInfo("s", { kind: "user" }))).toBe("");
  });
});

describe("shortSessionId", () => {
  it("长 id 只留尾 8 位，空值有兜底", () => {
    expect(shortSessionId("abc")).toBe("abc");
    expect(shortSessionId("session-1234567890abcdef")).toBe("…90abcdef");
    expect(shortSessionId("")).toBe("未知会话");
  });
});

describe("backgroundFinishedToast", () => {
  it("只有后台会话的 turn_finished 才提示", () => {
    const done = envelope("s2", { type: "turn_finished", status: "completed", reason: { kind: "completed" } });
    const notice = backgroundFinishedToast(done, "s1", "日报");
    expect(notice).not.toBeNull();
    expect(notice).toContain("后台会话");
    expect(notice).toContain("已完成");
    expect(notice).toContain("日报");
    expect(backgroundFinishedToast(done, "s2", "日报")).toBeNull();
    expect(backgroundFinishedToast(envelope("s2", { type: "text_delta", text: "x" }), "s1")).toBeNull();
    const aborted = envelope("s2", { type: "turn_finished", status: "aborted", reason: { kind: "aborted" } });
    expect(backgroundFinishedToast(aborted, "s1")).toContain("已停止");
  });
});

describe("mergeLiveView", () => {
  it("运行中的会话以内存流式视图为准，并去重已落盘的乐观 user 块", () => {
    const loaded = viewFromLoad(load("s1", "继续做"));
    const live = startUserTurn(idleView(), "继续做", { now: NOW });
    const merged = mergeLiveView(loaded, live);
    expect(merged.loaded).toBe(true);
    expect(merged.blocks).toHaveLength(1);
    expect(merged.blocks[0]?.kind).toBe("user");
    expect(merged.run).toBe(live.run);
    expect(isSessionRunning(merged)).toBe(true);
  });

  it("已结束的内存视图只回填状态，不追加块", () => {
    const loaded = viewFromLoad(load("s1", "旧消息"));
    const finished: SessionView = { ...startUserTurn(idleView(), "新消息", { now: NOW }), run: null, status: "done" };
    const merged = mergeLiveView(loaded, finished);
    expect(merged.blocks).toHaveLength(1);
    expect(merged.status).toBe("done");
    expect(isSessionRunning(merged)).toBe(false);
  });
});

describe("rekeyViews", () => {
  it("草稿轮拿到真实 id 后迁移视图且不修改原表", () => {
    const view = startUserTurn(idleView(), "hi", { now: NOW });
    const views: Record<string, SessionView> = { "draft-1": view };
    const moved = rekeyViews(views, "draft-1", "real-1");
    expect(moved["real-1"]).toBe(view);
    expect("draft-1" in moved).toBe(false);
    expect(views["draft-1"]).toBe(view);
    expect(rekeyViews(views, "missing", "x")).toBe(views);
  });
});

describe("runningSessionIds / isSessionRunning", () => {
  it("只列出真正在跑的会话", () => {
    const views: Record<string, SessionView> = {
      a: startUserTurn(idleView(), "a", { now: NOW }),
      b: idleView(),
      c: startUserTurn(idleView(), "c", { now: NOW }),
    };
    expect(runningSessionIds(views)).toEqual(["a", "c"]);
    expect(runningSessionIds({})).toEqual([]);
    expect(isSessionRunning(null)).toBe(false);
    expect(emptySessionView().loaded).toBe(false);
  });
});

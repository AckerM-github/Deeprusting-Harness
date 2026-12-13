/** projections 投影解析层单测：Rust 文档投影随版本变化，解析必须降级而不是抛错。
 * 覆盖 tasks（文档对象/旧数组形状/状态映射/缺字段）、todos（items 收窄）、workspace（行级求和与兜底）。
 */
import { describe, expect, it } from "vitest";
import {
  SUBAGENT_STATUS_LABEL,
  projectionTasks,
  projectionTodos,
  projectionWorkspace,
  todoStatusOf,
} from "../src/lib/projections";

/** 最小合法任务投影；测试按需覆盖字段。 */
function task(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    taskId: "session-abcdef1234567890",
    title: "整理投影",
    status: "running",
    assignee: "p5",
    detail: "细节",
    handoffs: [],
    ...overrides,
  };
}

describe("projectionTasks", () => {
  it("从 Rust 文档对象 {tasks:[...]} 解析多行任务", () => {
    const rows = projectionTasks({
      tasks: {
        tasks: [
          task({ handoffs: [{ from: "lead", to: "p5", note: "交接", result: true, resultDetail: "完成" }] }),
          task({ taskId: "session-0123456789", title: "第二条", status: "pending" }),
        ],
      },
    });
    expect(rows).toHaveLength(2);
    expect(rows[0].taskId).toBe("session-abcdef1234567890");
    expect(rows[0].title).toBe("整理投影");
    expect(rows[0].status).toBe("running");
    expect(rows[0].assignee).toBe("p5");
    expect(rows[0].detail).toBe("细节");
    expect(rows[0].handoffs[0].from).toBe("lead");
    expect(rows[0].handoffs[0].to).toBe("p5");
    expect(rows[0].handoffs[0].note).toBe("交接");
    expect(rows[0].handoffs[0].result).toBe(true);
    expect(rows[0].handoffs[0].resultDetail).toBe("完成");
    expect(rows[1].status).toBe("pending");
  });

  it("空值、缺 tasks、旧数组形状都不报错", () => {
    expect(projectionTasks(undefined)).toEqual([]);
    expect(projectionTasks(null)).toEqual([]);
    expect(projectionTasks({})).toEqual([]);
    expect(projectionTasks({ tasks: {} })).toEqual([]);
    expect(projectionTasks({ tasks: [] })).toEqual([]);
    const legacy = projectionTasks({ tasks: [task({ title: "数组形状" })] });
    expect(legacy).toHaveLength(1);
    expect(legacy[0].title).toBe("数组形状");
  });

  it("缺字段时降级：标题回退短 id、状态 pending、可空字段 null", () => {
    const rows = projectionTasks({ tasks: { tasks: [{ taskId: "session-0123456789abc" }] } });
    expect(rows).toHaveLength(1);
    expect(rows[0].title).toBe("…01234567");
    expect(rows[0].status).toBe("pending");
    expect(rows[0].assignee).toBeNull();
    expect(rows[0].detail).toBeNull();
    expect(rows[0].handoffs).toEqual([]);
  });

  it("没有 taskId 的条目被丢弃，snake_case 字段可用", () => {
    const rows = projectionTasks({ tasks: { tasks: [{}, { taskId: "" }, { task_id: "t-1" }] } });
    expect(rows).toHaveLength(1);
    expect(rows[0].taskId).toBe("t-1");
  });

  it("状态映射：五种合法状态保留，未知状态降级 pending", () => {
    const rows = projectionTasks({
      tasks: {
        tasks: [
          task({ status: "running" }),
          task({ status: "completed" }),
          task({ status: "failed" }),
          task({ status: "cancelled" }),
          task({ status: "pending" }),
          task({ status: "meeting" }),
        ],
      },
    });
    expect(rows.map((row) => row.status)).toEqual([
      "running",
      "completed",
      "failed",
      "cancelled",
      "pending",
      "pending",
    ]);
    expect(SUBAGENT_STATUS_LABEL.completed).toBe("已完成");
    expect(SUBAGENT_STATUS_LABEL.pending).toBe("等待");
  });

  it("handoff 字段收窄：非布尔 result 记 null，空 note 记 null", () => {
    const rows = projectionTasks({
      tasks: {
        tasks: [task({ handoffs: [{ from: 1, to: true, note: "  ", result: "yes", resultDetail: 2 }] })],
      },
    });
    expect(rows[0].handoffs).toHaveLength(1);
    expect(rows[0].handoffs[0].from).toBe("1");
    expect(rows[0].handoffs[0].to).toBe("true");
    expect(rows[0].handoffs[0].note).toBeNull();
    expect(rows[0].handoffs[0].result).toBeNull();
    expect(rows[0].handoffs[0].resultDetail).toBe("2");
  });
});

describe("projectionWorkspace", () => {
  it("有文件明细时按行级 additions/deletions 求和", () => {
    const diff = projectionWorkspace({
      workspace: {
        additions: 999,
        deletions: 999,
        files: [
          { path: "crates/a.rs", status: "M", additions: 3, deletions: 1 },
          { path: "ui/src/b.ts", additions: "5", deletions: -2 },
        ],
      },
    });
    expect(diff.files).toHaveLength(2);
    expect(diff.files[0]).toEqual({ path: "crates/a.rs", status: "M", additions: 3, deletions: 1 });
    expect(diff.files[1].status).toBe("modified");
    expect(diff.files[1].additions).toBe(5);
    expect(diff.files[1].deletions).toBe(0);
    expect(diff.additions).toBe(8);
    expect(diff.deletions).toBe(1);
  });

  it("files 为空时退回文档顶层汇总值，小数点截断", () => {
    const diff = projectionWorkspace({ workspace: { additions: 12.9, deletions: "7" } });
    expect(diff.files).toEqual([]);
    expect(diff.additions).toBe(12);
    expect(diff.deletions).toBe(7);
  });

  it("空投影 / null / 缺 workspace 一律归零", () => {
    expect(projectionWorkspace(undefined)).toEqual({ files: [], additions: 0, deletions: 0 });
    expect(projectionWorkspace(null)).toEqual({ files: [], additions: 0, deletions: 0 });
    expect(projectionWorkspace({})).toEqual({ files: [], additions: 0, deletions: 0 });
  });

  it("非法文件条目被跳过：没有 path 的、非对象的", () => {
    const diff = projectionWorkspace({
      workspace: {
        files: [null, "crates/a.rs", { status: "A" }, { path: "ok.rs", additions: 2.9 }],
      },
    });
    expect(diff.files).toHaveLength(1);
    expect(diff.files[0].path).toBe("ok.rs");
    expect(diff.files[0].additions).toBe(2);
    expect(diff.additions).toBe(2);
  });

  it("负数与不能解析的数字按 0 处理，不把 NaN/负数带进界面", () => {
    const diff = projectionWorkspace({
      workspace: { files: [{ path: "a.rs", additions: -3, deletions: "abc" }] },
    });
    expect(diff.files[0].additions).toBe(0);
    expect(diff.files[0].deletions).toBe(0);
    expect(diff.additions).toBe(0);
    expect(diff.deletions).toBe(0);
  });
});

describe("projectionTodos", () => {
  it("从 {items:[...]} 文档解析待办行", () => {
    const rows = projectionTodos({
      todos: {
        items: [
          { content: "写测试", status: "completed" },
          { content: "跑门禁", status: "in_progress" },
          { content: "回报", status: "pending" },
        ],
      },
    });
    expect(rows).toHaveLength(3);
    expect(rows.map((row) => row.content)).toEqual(["写测试", "跑门禁", "回报"]);
    expect(rows.map((row) => row.status)).toEqual(["completed", "in_progress", "pending"]);
  });

  it("未知状态降级 pending，非字符串 content 转文本", () => {
    const rows = projectionTodos({
      todos: { items: [{ content: 42, status: "done" }, { content: true, status: null }] },
    });
    expect(rows[0].status).toBe("pending");
    expect(rows[0].content).toBe("42");
    expect(rows[1].status).toBe("pending");
    expect(rows[1].content).toBe("true");
  });

  it("空值 / 缺字段一律返回空数组", () => {
    expect(projectionTodos(undefined)).toEqual([]);
    expect(projectionTodos(null)).toEqual([]);
    expect(projectionTodos({})).toEqual([]);
    expect(projectionTodos({ todos: {} })).toEqual([]);
    expect(projectionTodos({ todos: { items: null } })).toEqual([]);
  });

  it("非对象条目保留为空行，不静默丢位置", () => {
    const rows = projectionTodos({ todos: { items: [null, 3] } });
    expect(rows).toHaveLength(2);
    expect(rows.every((row) => row.status === "pending" && row.content === "")).toBe(true);
  });

  it("todoStatusOf 只放行三种合法状态", () => {
    expect(todoStatusOf("completed")).toBe("completed");
    expect(todoStatusOf("in_progress")).toBe("in_progress");
    expect(todoStatusOf("pending")).toBe("pending");
    expect(todoStatusOf("done")).toBe("pending");
    expect(todoStatusOf(undefined)).toBe("pending");
  });
});

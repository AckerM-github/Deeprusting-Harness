/** 投影（projections）解析层：Rust 侧把工具结果投影成 JSON 文档，形状随版本变化，
 * 这里逐字段收窄成前端类型，组件只消费本文件导出的结构、不碰 any。
 * 目前承载 workspace（git 改动）与 agent team 的 tasks 投影。
 * 约定：解析失败一律降级为空值/默认值，旧会话、mock 数据都不能让界面报错。
 */

import type { SubagentHandoff, SubagentTask, SubagentTaskStatus } from "../types";

/** 单个被改动文件的摘要（来自 Rust 的 workspace 投影）。 */
export interface WorkspaceFileChange {
  /** 仓库相对路径。 */
  path: string;
  /** git 状态字母（M/A/D…）；缺省时按 modified 展示。 */
  status: string;
  /** 新增行数；单位：行。 */
  additions: number;
  /** 删除行数；单位：行。 */
  deletions: number;
}

/** 一轮 turn 结束后的 git 改动汇总，供检查器与状态栏展示。 */
export interface WorkspaceDiff {
  files: WorkspaceFileChange[];
  /** 所有文件新增行数之和；没有明细时退回投影自带的总数。 */
  additions: number;
  deletions: number;
}

/** 统计值收窄：字符串数字也接受，但只保留正的整数，防止负数/NaN 传到界面。 */
function countOf(value: unknown): number {
  const n = typeof value === "number" ? value : Number(value);
  return Number.isFinite(n) && n > 0 ? Math.trunc(n) : 0;
}

/** projections.workspace → 最近一轮的 git 改动；空对象表示这一轮没改文件。
 * additions/deletions 优先按文件明细求和，明细缺失时才用投影顶层的汇总值。 */
export function projectionWorkspace(
  projections: Record<string, unknown> | undefined | null,
): WorkspaceDiff {
  const doc = recordOf(recordOf(projections)?.workspace) ?? {};
  const files: WorkspaceFileChange[] = [];
  listOf(doc.files).forEach((raw) => {
    const item = recordOf(raw);
    if (!item) return;
    const path = textOf(item.path);
    if (!path) return;
    files.push({
      path,
      status: textOf(item.status) || "modified",
      additions: countOf(item.additions),
      deletions: countOf(item.deletions),
    });
  });
  return {
    files,
    additions: files.length ? files.reduce((sum, file) => sum + file.additions, 0) : countOf(doc.additions),
    deletions: files.length ? files.reduce((sum, file) => sum + file.deletions, 0) : countOf(doc.deletions),
  };
}

/** 合法的子代理任务状态；不在表内的未知状态一律降级成 pending。 */
const TASK_STATUSES: SubagentTaskStatus[] = ["running", "completed", "failed", "cancelled", "pending"];

/** 待办行的三态；与 Rust todo 投影里的 status 字符串一一对应。 */
export type TodoStatus = "completed" | "in_progress" | "pending";

/** 渲染用的一条待办；content 允许空串（模型可能写下空条目）。 */
export interface TodoRow {
  status: TodoStatus;
  content: string;
}

/** 待办状态收窄；未知值一律 pending（宁可显示未完成，也不误标完成）。 */
export function todoStatusOf(value: unknown): TodoStatus {
  if (value === "completed" || value === "in_progress") return value;
  return "pending";
}

/** projections.todos → 待办行；文档形状是 {items:[{content,status}]}。
 * 空投影、旧会话、非对象条目都降级成空行/空数组，组件不必判空。 */
export function projectionTodos(
  projections: Record<string, unknown> | undefined | null,
): TodoRow[] {
  return listOf(recordOf(recordOf(projections)?.todos)?.items).map((raw) => {
    const item = recordOf(raw) ?? {};
    return { status: todoStatusOf(item.status), content: textOf(item.content) };
  });
}

/** 任务状态 → 中文标签；与 types.ts 的 SubagentTaskStatus 一一对应。 */
export const SUBAGENT_STATUS_LABEL: Record<SubagentTaskStatus, string> = {
  running: "运行中",
  completed: "已完成",
  failed: "失败",
  cancelled: "已取消",
  pending: "等待",
};

/** 收窄成普通对象；数组、null、基本类型都返回 null（数组要单独用 listOf）。 */
export function recordOf(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

/** 收窄成数组；非数组一律当空数组，调用方不必判空。 */
export function listOf(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

/** 收窄成文本：字符串原样，数字/布尔转字符串，其余非字符串值一律空串。 */
export function textOf(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  return "";
}

/** 可空文本：trim 后为空就返回 null，便于 UI 用 truthy 判断是否展示。 */
function nullableText(value: unknown): string | null {
  const text = textOf(value).trim();
  return text ? text : null;
}

/** 状态收窄；未知值降级成 pending，交给 SUBAGENT_STATUS_LABEL 显示“等待”。 */
function taskStatusOf(value: unknown): SubagentTaskStatus {
  if (typeof value === "string" && (TASK_STATUSES as readonly string[]).includes(value)) {
    return value as SubagentTaskStatus;
  }
  return "pending";
}

/** 单条交接记录收窄：from/to 缺失显示空串，result 只认布尔值，其余为 null（未知）。 */
function handoffOf(value: unknown): SubagentHandoff {
  const item = recordOf(value) ?? {};
  return {
    from: textOf(item.from),
    to: textOf(item.to),
    note: nullableText(item.note),
    result: typeof item.result === "boolean" ? item.result : null,
    resultDetail: nullableText(item.resultDetail),
  };
}

/** projections.tasks → 可渲染的行；缺字段时降级，旧会话也不报错。 */
export function projectionTasks(projections: Record<string, unknown> | undefined | null): SubagentTask[] {
  const rows: SubagentTask[] = [];
  /* Rust 的投影是文档对象（{tasks:[...]}）；mock 直接给数组。两种都接受，
   * 否则真实数据的 `projections.tasks` 会被当成空数组，子代理一块永远不显示。 */
  const documentValue = recordOf(projections)?.tasks;
  const items = Array.isArray(documentValue) ? documentValue : listOf(recordOf(documentValue)?.tasks);
  items.forEach((raw) => {
    const item = recordOf(raw);
    if (!item) return;
    const taskId = textOf(item.taskId) || textOf(item["task_id"]);
    if (!taskId) return;
    rows.push({
      taskId,
      title: textOf(item.title) || shortSessionId(taskId),
      status: taskStatusOf(item.status),
      assignee: nullableText(item.assignee),
      detail: nullableText(item.detail),
      handoffs: listOf(item.handoffs).map(handoffOf),
    });
  });
  return rows;
}

/** 行内只留一眼能认出的 id 片段；完整 id 放在 title 里。
 * “session-” 前缀不算信息量，先剥掉；剩余不超过 10 字符就原样返回，否则截前 8 字符加省略号。 */
export function shortSessionId(id: string): string {
  const raw = textOf(id).trim();
  if (!raw) return "";
  const bare = raw.startsWith("session-") ? raw.slice("session-".length) : raw;
  if (bare.length <= 10) return raw;
  return "…" + bare.slice(0, 8);
}

/** 子代理行 → 请求 App 走 sessionLoad 打开子会话（不直接 invoke）。
 * 用 CustomEvent 而不是 import App 的回调，避免 projections 与 App 互相依赖；
 * App 里监听 "dr:open-session" 后统一处理会话切换。 */
export function openSubagentSession(taskId: string): void {
  const sessionId = textOf(taskId).trim();
  if (!sessionId) return;
  window.dispatchEvent(new CustomEvent("dr:open-session", { detail: { sessionId } }));
}

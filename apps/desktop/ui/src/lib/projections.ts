/* projections 来自 Rust，形状不保证；这里逐个 field 收窄，组件不碰 any。
 * 除了 todos / deliverables，还承载 agent team 的 tasks 投影。 */

import type { SubagentHandoff, SubagentTask, SubagentTaskStatus } from "../types";

export interface WorkspaceFileChange {
  path: string;
  status: string;
  additions: number;
  deletions: number;
}

export interface WorkspaceDiff {
  files: WorkspaceFileChange[];
  additions: number;
  deletions: number;
}

function countOf(value: unknown): number {
  const n = typeof value === "number" ? value : Number(value);
  return Number.isFinite(n) && n > 0 ? Math.trunc(n) : 0;
}

/** projections.workspace → 最近一轮的 git 改动；空对象表示这一轮没改文件。 */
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

const TASK_STATUSES: SubagentTaskStatus[] = ["running", "completed", "failed", "cancelled", "pending"];

export const SUBAGENT_STATUS_LABEL: Record<SubagentTaskStatus, string> = {
  running: "运行中",
  completed: "已完成",
  failed: "失败",
  cancelled: "已取消",
  pending: "等待",
};

export function recordOf(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

export function listOf(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

export function textOf(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  return "";
}

function nullableText(value: unknown): string | null {
  const text = textOf(value).trim();
  return text ? text : null;
}

function taskStatusOf(value: unknown): SubagentTaskStatus {
  if (typeof value === "string" && (TASK_STATUSES as readonly string[]).includes(value)) {
    return value as SubagentTaskStatus;
  }
  return "pending";
}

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

/** 行内只留一眼能认出的 id 片段；完整 id 放在 title 里。 */
export function shortSessionId(id: string): string {
  const raw = textOf(id).trim();
  if (!raw) return "";
  const bare = raw.startsWith("session-") ? raw.slice("session-".length) : raw;
  if (bare.length <= 10) return raw;
  return "…" + bare.slice(0, 8);
}

/** 子代理行 → 请求 App 走 sessionLoad 打开子会话（不直接 invoke）。 */
export function openSubagentSession(taskId: string): void {
  const sessionId = textOf(taskId).trim();
  if (!sessionId) return;
  window.dispatchEvent(new CustomEvent("dr:open-session", { detail: { sessionId } }));
}

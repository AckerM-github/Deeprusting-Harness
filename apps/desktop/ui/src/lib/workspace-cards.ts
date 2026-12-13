/** 「工作区改动」卡片的外部 store：改动投影是会话级状态，卡片挂在 transcript 的 Turn 里，
 * 拿不到 App 的 props（App.tsx 不在本次修复范围内），所以由 store.ts 的 reducer 在
 * session/select、session/projections 时把最新投影推进来，卡片用 useSyncExternalStore 订阅。
 *
 * 这里只存纯数据并同步通知订阅者：不读时钟、不发 IPC；取某条文件的 diff 是卡片点击时的事。
 */

import { useSyncExternalStore } from "react";

import type { WorkspaceDiff } from "./projections";

/** 卡片需要的最小状态。 */
export interface WorkspaceCardState {
  /** 当前会话 id；空串表示没有可用会话，卡片不显示。 */
  sessionId: string;
  /** 会话最近一轮的 git 改动；files 为空表示这一轮没改文件。 */
  diff: WorkspaceDiff;
}

const EMPTY_DIFF: WorkspaceDiff = { files: [], additions: 0, deletions: 0 };
const EMPTY: WorkspaceCardState = { sessionId: "", diff: EMPTY_DIFF };

let snapshot: WorkspaceCardState = EMPTY;
const listeners = new Set<() => void>();

/** 逐字段比较两份改动汇总；用来避免同一份投影重复发布时触发无意义的重渲染。 */
function sameDiff(left: WorkspaceDiff, right: WorkspaceDiff): boolean {
  if (left.additions !== right.additions || left.deletions !== right.deletions) return false;
  if (left.files.length !== right.files.length) return false;
  for (let index = 0; index < left.files.length; index += 1) {
    const a = left.files[index];
    const b = right.files[index];
    if (a.path !== b.path || a.status !== b.status) return false;
    if (a.additions !== b.additions || a.deletions !== b.deletions) return false;
  }
  return true;
}

/** 用最新投影替换卡片数据；没有变化时不通知，避免每次 session 刷新都重渲染。 */
export function publishWorkspaceCard(
  sessionId: string,
  diff: WorkspaceDiff | null | undefined,
): void {
  const nextId = String(sessionId || "");
  const nextDiff: WorkspaceDiff = diff && Array.isArray(diff.files) ? diff : EMPTY_DIFF;
  if (snapshot.sessionId === nextId && sameDiff(snapshot.diff, nextDiff)) return;
  /* 复制文件条目：投影来自别的模块的解析结果，避免外部后续原地修改改到快照。 */
  snapshot = {
    sessionId: nextId,
    diff: {
      files: nextDiff.files.map((file) => ({ ...file })),
      additions: nextDiff.additions,
      deletions: nextDiff.deletions,
    },
  };
  listeners.forEach((listener) => listener());
}

/** 清空卡片（新会话草稿、还没有投影时）。 */
export function resetWorkspaceCard(): void {
  publishWorkspaceCard("", EMPTY_DIFF);
}

/** 当前快照；`useSyncExternalStore` 的 getSnapshot。 */
export function workspaceCardSnapshot(): WorkspaceCardState {
  return snapshot;
}

/** 订阅快照变化；返回取消订阅函数。 */
export function subscribeWorkspaceCard(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** 卡片组件用的 hook。 */
export function useWorkspaceCard(): WorkspaceCardState {
  return useSyncExternalStore(subscribeWorkspaceCard, workspaceCardSnapshot, workspaceCardSnapshot);
}

/** 工作区改动卡片的数据契约与取数：对应 Rust 侧 `WorkspaceDiffView`（apps/desktop/src/workspace.rs）。
 *
 * 为什么单独成文件：共享类型层 types.ts 不在本次修复范围内；卡片与单测只依赖本文件导出的
 * 收窄函数，旧后端或字段缺失的 IPC 负载一律降级，绝不让界面报错。
 */

/** Rust `workspace_diff` 命令的返回：点开一条改动时看到的补丁。 */
export interface WorkspaceDiffView {
  /** 仓库根（绝对路径）。 */
  root: string;
  /** 请求的文件路径（相对仓库）。 */
  path: string;
  /** unified diff 文本；可能已被字节预算截断。 */
  diff: string;
  /** diff 是否被截断。 */
  truncated: boolean;
  /** diff 的完整字节数。 */
  bytes: number;
}

/** git 状态 → 中文标签；兼容 porcelain 字母（M/A/D/R/C/U/??）与投影里的英文单词。
 * 未知状态原样返回：宁可让用户看到字母，也不吞掉信息。 */
export function workspaceStatusLabel(status: string): string {
  const raw = String(status || "").trim();
  if (!raw) return "修改";
  const upper = raw.toUpperCase();
  /* 未跟踪必须最先判断："UNTRACKED" 也以 U 开头，但语义是新增文件而不是冲突。 */
  if (upper === "??" || upper === "UNTRACKED" || upper === "NEW") return "未跟踪";
  if (upper.startsWith("R") || upper === "RENAMED") return "重命名";
  if (upper.startsWith("C") || upper === "COPIED") return "复制";
  if (upper.startsWith("A") || upper === "ADDED") return "新增";
  if (upper.startsWith("D") || upper === "DELETED") return "删除";
  if (upper.startsWith("U") || upper === "CONFLICT") return "冲突";
  if (upper.startsWith("M") || upper === "MODIFIED" || upper === "CHANGED") return "修改";
  return raw;
}

/** 增删行数的紧凑文案：`+12 -3`；两边都是 0 时返回空串，界面不显示占位。 */
export function formatWorkspaceDelta(additions: number, deletions: number): string {
  const added = Number.isFinite(additions) && additions > 0 ? Math.trunc(additions) : 0;
  const removed = Number.isFinite(deletions) && deletions > 0 ? Math.trunc(deletions) : 0;
  if (!added && !removed) return "";
  return "+" + added + " -" + removed;
}

/** 把未知的 IPC 返回值收窄成 `WorkspaceDiffView`；缺 diff 文本就无法展示，直接返回 null。 */
export function parseWorkspaceDiffView(value: unknown): WorkspaceDiffView | null {
  if (typeof value !== "object" || value === null) return null;
  const record = value as Record<string, unknown>;
  if (typeof record.diff !== "string") return null;
  const bytes = Number(record.bytes);
  return {
    root: typeof record.root === "string" ? record.root : "",
    path: typeof record.path === "string" ? record.path : "",
    diff: record.diff,
    truncated: record.truncated === true,
    bytes: Number.isFinite(bytes) && bytes > 0 ? bytes : 0,
  };
}

/** Tauri IPC 的 invoke 最小形状（与 bridge/tauri.ts 一致，但不引入它的类型依赖）。 */
type WorkspaceInvoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;

/** 运行期探测 `window.__TAURI__.core.invoke`；Mock 模式（纯浏览器）下返回 null。 */
function readInvoke(): WorkspaceInvoke | null {
  if (typeof window === "undefined") return null;
  const tauri = (window as unknown as { __TAURI__?: unknown }).__TAURI__;
  if (typeof tauri !== "object" || tauri === null) return null;
  const core = (tauri as { core?: unknown }).core;
  if (typeof core !== "object" || core === null) return null;
  const candidate = (core as { invoke?: unknown }).invoke;
  if (typeof candidate !== "function") return null;
  return (candidate as WorkspaceInvoke).bind(core);
}

/** 调 Rust 的 `workspace_diff` 取一条改动的补丁；Mock 模式下显式报错，卡片按错误态展示。
 *
 * 参数名用 camelCase：Tauri 2 的命令参数默认按 camelCase 反序列化到 Rust 的 snake_case 形参。
 */
export async function requestWorkspaceDiff(
  sessionId: string,
  path: string,
): Promise<WorkspaceDiffView> {
  const invoke = readInvoke();
  if (!invoke) throw new Error("Mock 模式没有真实的 git 工作区，无法展示 diff");
  const raw = await invoke("workspace_diff", { sessionId, path });
  const view = parseWorkspaceDiffView(raw);
  if (!view) throw new Error("workspace_diff 返回了无法解析的结果");
  return view;
}

/** 「工作区改动」卡片：这一轮会话在 git 工作树里改了什么，点开某一行看 unified diff。
 *
 * 数据来自 store.ts 推进外部 store 的 `projections.workspace`；某个文件的补丁在点开时才
 * 通过 `workspace_diff` 命令读取（懒加载），并由 Rust 侧按字节预算截断，避免把大仓库的
 * 整个 diff 一次拖进界面。实时生成中的一轮不显示：投影还是上一轮的，展示会误导。
 */
import { useState } from "react";

import type { WorkspaceFileChange } from "../../lib/projections";
import { useWorkspaceCard } from "../../lib/workspace-cards";
import {
  formatWorkspaceDelta,
  requestWorkspaceDiff,
  workspaceStatusLabel,
} from "../../types-workspace";
import styles from "./WorkspaceDiffCard.module.css";

/** 一条文件改动的展开态：加载中、错误、已取到的补丁与截断标记。 */
interface RowState {
  /** 取数时的会话 id；会话切换后旧结果不能显示在新会话里。 */
  sessionId: string;
  loading: boolean;
  error: string;
  diff: string;
  truncated: boolean;
}

/** 把未知异常转成可展示的一行文本；IPC 拒绝值不一定是 Error。 */
function errorText(err: unknown): string {
  if (err instanceof Error && err.message) return err.message;
  const text = typeof err === "string" ? err : "";
  return text || "读取 git diff 失败";
}

/** 工作区改动卡片；`live` 为真（本轮正在生成）时不渲染。 */
export function WorkspaceDiffCard({ live }: { live: boolean }) {
  const { sessionId, diff } = useWorkspaceCard();
  const [openPath, setOpenPath] = useState("");
  const [rows, setRows] = useState<Record<string, RowState>>({});

  if (live || !sessionId || diff.files.length === 0) return null;

  /** 点行：已展开就收起；否则展开并在首次点击时拉取补丁。 */
  function toggle(file: WorkspaceFileChange): void {
    if (openPath === file.path) {
      setOpenPath("");
      return;
    }
    setOpenPath(file.path);
    const cached = rows[file.path];
    /* 取到结果（含“没有可展示的改动”这类空 diff）就复用；失败过的重试一次，避免一次网络/进程抖动永久锁死。 */
    if (cached && cached.sessionId === sessionId && !cached.error) return;
    setRows((current) => ({
      ...current,
      [file.path]: { sessionId, loading: true, error: "", diff: "", truncated: false },
    }));
    requestWorkspaceDiff(sessionId, file.path)
      .then((view) => {
        setRows((current) => ({
          ...current,
          [file.path]: {
            sessionId,
            loading: false,
            error: "",
            diff: view.diff,
            truncated: view.truncated,
          },
        }));
      })
      .catch((err: unknown) => {
        setRows((current) => ({
          ...current,
          [file.path]: {
            sessionId,
            loading: false,
            error: errorText(err),
            diff: "",
            truncated: false,
          },
        }));
      });
  }

  const additions = diff.additions;
  const deletions = diff.deletions;

  return (
    <section className={styles.card} aria-label="工作区改动">
      <header className={styles.head}>
        <span className={styles.title}>工作区改动</span>
        <span className={styles.meta}>{diff.files.length + " 个文件"}</span>
        <span className={styles.meta}>{formatWorkspaceDelta(additions, deletions)}</span>
        <span className={styles.hint}>点开看 diff</span>
      </header>
      <ul className={styles.list}>
        {diff.files.map((file) => {
          const open = openPath === file.path;
          const row = rows[file.path];
          /* 只显示当前会话取到的结果，避免切会话后闪出上一个仓库的补丁。 */
          const current = row && row.sessionId === sessionId ? row : null;
          return (
            <li key={file.path} className={styles.item} data-open={open ? "true" : "false"}>
              <button
                type="button"
                className={styles.row}
                aria-expanded={open}
                title={open ? "收起 diff" : "查看 git diff"}
                onClick={() => toggle(file)}
              >
                <span className={styles.status}>{workspaceStatusLabel(file.status)}</span>
                <span className={styles.path}>{file.path}</span>
                <span className={styles.delta}>
                  {formatWorkspaceDelta(file.additions, file.deletions)}
                </span>
                <svg className={"icon " + styles.chev} aria-hidden="true">
                  <use href="#i-chevron" />
                </svg>
              </button>
              {open ? (
                <div className={styles.body}>
                  {current?.loading ? <span className={styles.note}>正在读取 diff…</span> : null}
                  {current?.error ? <span className={styles.error}>{current.error}</span> : null}
                  {current && current.diff ? <pre className={styles.diff}>{current.diff}</pre> : null}
                  {current?.truncated ? (
                    <span className={styles.note}>diff 太大，已按字节上限截断</span>
                  ) : null}
                </div>
              ) : null}
            </li>
          );
        })}
      </ul>
    </section>
  );
}

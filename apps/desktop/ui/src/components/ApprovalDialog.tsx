/** 工具调用确认弹窗：App 收到 bridge 的 approval 请求后，把请求塞进队列，本组件一次展示一条。
 * 交互约束（fail-closed）：Esc、关闭按钮、点击背景、超时未答都按“拒绝”处理；
 * 只有显式点“允许”才放行。展示上只做参数格式化，不做任何判断逻辑。
 */
import { useEffect, useRef } from "react";
import type { ApprovalRequestPayload } from "../types";

/** 弹窗入参：request 为 null 表示没有待确认的调用，弹窗关闭。 */
export interface ApprovalDialogProps {
  /** 当前要展示的审批请求；队列由 App 负责串行化。 */
  request: ApprovalRequestPayload | null;
  /** allowed=true 表示允许，false 表示拒绝/取消。 */
  onDecide(allowed: boolean): void;
}

/** 工具参数格式化：能解析成 JSON 就缩进展示，否则原样输出，保证任何输入都能显示。 */
function prettyArguments(raw: string): string {
  if (!raw) return "(无参数)";
  try {
    return JSON.stringify(JSON.parse(raw), null, 2) ?? raw;
  } catch {
    return raw;
  }
}

/** 来源会话的展示名：优先会话标题，其次短 id（多会话并行时要能分清算谁的确认）。 */
function sessionLabel(title: string | null | undefined, sessionId: string): string {
  const name = (title || "").trim();
  if (name) return name;
  const raw = (sessionId || "").trim();
  if (!raw) return "";
  if (raw.length <= 10) return raw;
  return "…" + raw.slice(-8);
}

/** 工具调用确认弹窗。请求切换时用 showModal/close 同步原生 dialog 状态。 */
export function ApprovalDialog({ request, onDecide }: ApprovalDialogProps) {
  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const denyRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (request) {
      /* 队列里的下一个请求可能在上一个 close 前就到达：已开就只刷新内容并重新聚焦拒绝按钮。 */
      if (!dialog.open) dialog.showModal();
      denyRef.current?.focus();
    } else if (dialog.open) {
      dialog.close();
    }
  }, [request]);

  const toolName = request && request.toolName ? request.toolName : "工具";
  const text = request ? "允许 " + toolName + " 执行这次调用吗？" : "允许这次工具调用吗？";
  const argumentsText = request ? prettyArguments(request.arguments || "") : "";
  const reason = request && request.reason ? String(request.reason).trim() : "";
  const sessionName = request ? sessionLabel(request.sessionTitle, request.sessionId) : "";

  return (
    <dialog
      className="settings approval-dialog"
      id="approvalDialog"
      aria-label="工具调用确认"
      ref={dialogRef}
      onCancel={(event) => {
        event.preventDefault();
        onDecide(false);
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget) onDecide(false);
      }}
    >
      <form className="settings-card" method="dialog">
        <header className="settings-head">
          <h2 className="settings-title">需要确认</h2>
          {sessionName ? (
            <span className="dialog-session" id="approvalSession" title={sessionName}>
              {sessionName}
            </span>
          ) : null}
          <button className="icon-btn" id="approvalClose" type="button" aria-label="拒绝并关闭" onClick={() => onDecide(false)}>
            <svg className="icon" aria-hidden="true"><use href="#i-x" /></svg>
          </button>
        </header>
        <p className="confirm-text" id="approvalText">{text}</p>
        <div className="approval-meta">
          <span className="approval-label">工具</span>
          <code className="approval-tool" id="approvalTool">{request ? toolName : "—"}</code>
        </div>
        <p className="approval-reason" id="approvalReason" hidden={!reason}>{reason}</p>
        <pre className="approval-args" id="approvalArgs">{argumentsText}</pre>
        <p className="approval-hint">拒绝或按 Esc 会取消这次调用；超时未回答同样按拒绝处理。</p>
        <div className="settings-actions">
          <button className="ghost-btn" id="approvalDeny" type="button" ref={denyRef} onClick={() => onDecide(false)}>拒绝</button>
          <button className="primary-btn" id="approvalAllow" type="button" onClick={() => onDecide(true)}>允许</button>
        </div>
      </form>
    </dialog>
  );
}

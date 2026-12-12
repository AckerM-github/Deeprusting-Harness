import { useEffect, useRef } from "react";
import type { ApprovalRequestPayload } from "../types";

export interface ApprovalDialogProps {
  request: ApprovalRequestPayload | null;
  onDecide(allowed: boolean): void;
}

/* 旧 prettyArguments：能解析成 JSON 就缩进，否则原样展示。 */
function prettyArguments(raw: string): string {
  if (!raw) return "(无参数)";
  try {
    return JSON.stringify(JSON.parse(raw), null, 2) ?? raw;
  } catch {
    return raw;
  }
}

/* 工具调用确认：Esc / 关闭按钮 / 背景点击都按拒绝处理（fail-closed）。 */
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
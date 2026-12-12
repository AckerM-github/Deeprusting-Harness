import { useEffect, useRef } from "react";

export interface ConfirmDialogProps {
  open: boolean;
  title: string;
  text: string;
  confirmLabel: string;
  onCancel(): void;
  onConfirm(): void;
}

/* 确认框：关闭时机交给父层（旧代码也是先关再执行 action）。 */
export function ConfirmDialog({ open, title, text, confirmLabel, onCancel, onConfirm }: ConfirmDialogProps) {
  const dialogRef = useRef<HTMLDialogElement | null>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open) {
      if (!dialog.open) dialog.showModal();
    } else if (dialog.open) {
      dialog.close();
    }
  }, [open]);

  return (
    <dialog
      className="settings confirm-dialog"
      id="confirmDialog"
      aria-label="确认操作"
      ref={dialogRef}
      onCancel={onCancel}
      onClick={(event) => {
        if (event.target === event.currentTarget) onCancel();
      }}
    >
      <form className="settings-card" method="dialog">
        <header className="settings-head">
          <h2 className="settings-title" id="confirmTitle">{title || "确认"}</h2>
          <button className="icon-btn" id="confirmClose" type="button" aria-label="关闭确认框" onClick={onCancel}>
            <svg className="icon" aria-hidden="true"><use href="#i-x" /></svg>
          </button>
        </header>
        <p className="confirm-text" id="confirmText">{text || ""}</p>
        <div className="settings-actions">
          <button className="ghost-btn" id="confirmCancel" type="button" onClick={onCancel}>取消</button>
          <button className="primary-btn danger-btn" id="confirmOk" type="button" onClick={onConfirm}>{confirmLabel || "确定"}</button>
        </div>
      </form>
    </dialog>
  );
}
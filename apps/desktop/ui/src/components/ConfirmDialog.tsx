/** 通用确认弹窗（删除会话、切换工作区等破坏性操作前使用）。
 * 约定：组件不执行操作，只把 onConfirm/onCancel 回抛；关闭时机也由父层决定，
 * 因为旧逻辑是“先关弹窗再执行 action”。
 */
import { useEffect, useRef } from "react";

/** 确认弹窗入参；文案全部由调用方提供，组件内不写死业务语句。 */
export interface ConfirmDialogProps {
  open: boolean;
  /** 标题；空值回退成“确认”。 */
  title: string;
  /** 正文说明；允许为空。 */
  text: string;
  /** 确认按钮文案；空值回退成“确定”。 */
  confirmLabel: string;
  onCancel(): void;
  onConfirm(): void;
}

/** 确认框。open 变化时同步原生 dialog 的 showModal/close。 */
export function ConfirmDialog({ open, title, text, confirmLabel, onCancel, onConfirm }: ConfirmDialogProps) {
  const dialogRef = useRef<HTMLDialogElement | null>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open) {
      /* 与原生 dialog 幂等：已经是打开状态就不要再 showModal（重复调用会抛错）。 */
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

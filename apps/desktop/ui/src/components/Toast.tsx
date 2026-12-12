export interface ToastProps {
  message: string | null;
}

/* transient one-liner; showing/hiding and the auto-dismiss timer live in the
 * parent, the way DR.render.toast() owned them in the legacy page */
export function Toast({ message }: ToastProps) {
  return (
    <div className="toast" id="toast" role="status" aria-live="polite" hidden={message === null}>
      {message ?? ""}
    </div>
  );
}

export default Toast;

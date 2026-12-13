/** 一次性轻提示（右下角浮层）：例如“已复制”“会话已删除”。
 * 显示/隐藏与自动消失计时器都在父层（App），组件只渲染一行文字，
 * 与旧页面 DR.render.toast() 的职责划分保持一致。
 */
export interface ToastProps {
  /** 文案；null 表示隐藏（节点保留，避免布局抖动）。 */
  message: string | null;
}

/** 轻提示；role="status" + aria-live="polite"，读屏软件会播报但不打断。 */
export function Toast({ message }: ToastProps) {
  return (
    <div className="toast" id="toast" role="status" aria-live="polite" hidden={message === null}>
      {message ?? ""}
    </div>
  );
}

export default Toast;

/** 本轮执行失败的错误条：展示 bridge 事件里带来的标题与详情，可手动关闭。
 * 与 toast 的区别：toast 是转瞬即逝的提示，错误条常驻到用户关掉或开始新一轮。
 * 组件无状态，error 为 null 时整体 hidden。
 */
import type { ErrorBar as ErrorBarState } from "../types";

/** 错误条入参；error 为 null 时隐藏但保留 DOM 节点。 */
export interface ErrorBarProps {
  /** 错误内容；tone 决定配色（error/warn）。 */
  error: ErrorBarState | null;
  /** 用户点关闭时回调，App 负责清空 state。 */
  onClose(): void;
}

/** 错误条；role="alert" 让读屏软件立即播报。 */
export function ErrorBar({ error, onClose }: ErrorBarProps) {
  return (
    <div
      className="error-bar"
      id="errorBar"
      role="alert"
      hidden={error === null}
      data-tone={(error && error.tone) || "error"}
    >
      <svg className="icon error-bar-icon" aria-hidden="true">
        <use href="#i-alert" />
      </svg>
      <div className="error-bar-body">
        <span className="error-bar-title" id="errorBarTitle">
          {(error && error.title) || "本轮执行失败"}
        </span>
        <span className="error-bar-text" id="errorBarText">
          {(error && error.text) || ""}
        </span>
      </div>
      <button
        className="icon-btn"
        id="errorBarClose"
        type="button"
        aria-label="关闭错误提示"
        onClick={onClose}
      >
        <svg className="icon" aria-hidden="true">
          <use href="#i-x" />
        </svg>
      </button>
    </div>
  );
}

export default ErrorBar;

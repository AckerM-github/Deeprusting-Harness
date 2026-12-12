import type { ErrorBar as ErrorBarState } from "../types";

export interface ErrorBarProps {
  error: ErrorBarState | null;
  onClose(): void;
}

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

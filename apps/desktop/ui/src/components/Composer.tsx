import { useLayoutEffect } from "react";
import type { KeyboardEvent, RefObject } from "react";

export interface ComposerProps {
  value: string;
  onChange(value: string): void;
  onSend(): void;
  onStop(): void;
  running: boolean;
  tokenLabel: string;
  inputRef: RefObject<HTMLTextAreaElement | null>;
  onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>): void;
}

/* 输入区：只有 .composer 本身，任务面板和错误条是独立组件。 */
export function Composer(props: ComposerProps) {
  const { value, onChange, onSend, onStop, running, tokenLabel, inputRef, onKeyDown } = props;

  /* 旧 autoGrow()：先归零再按 scrollHeight 夹到 36-336px，高度是动态数值。 */
  useLayoutEffect(() => {
    const input = inputRef.current;
    if (!input) return;
    input.style.height = "auto";
    const next = Math.min(336, Math.max(36, input.scrollHeight));
    input.style.height = next + "px";
  }, [value, inputRef]);

  return (
    <div className="composer" id="composer">
      <label className="sr-only" htmlFor="promptInput">
        消息输入
      </label>
      <textarea
        id="promptInput"
        className="composer-input"
        rows={1}
        placeholder="给 DeepRusting 一个任务，粘贴一段代码也行…"
        aria-label="消息输入"
        autoComplete="off"
        autoCapitalize="off"
        spellCheck={false}
        ref={inputRef}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        onKeyDown={onKeyDown}
      />
      <div className="composer-row">
        <div className="composer-hint">
          <span className="composer-key composer-key-enter"><kbd>Enter</kbd> 发送</span>
          <span className="token-count" id="tokenCount" aria-live="off">{tokenLabel}</span>
        </div>
        <div className="composer-actions">
          <span className="composer-key"><kbd>Shift</kbd><span className="hint-plus">+</span><kbd>Enter</kbd> 换行</span>
          <button
            className="send-btn stop-btn"
            id="stopBtn"
            type="button"
            aria-label="停止本轮"
            title="停止（Esc）"
            hidden={!running}
            onClick={onStop}
          >
            <svg className="icon" aria-hidden="true"><use href="#i-stop" /></svg>
          </button>
          <button
            className="send-btn"
            id="sendBtn"
            type="button"
            aria-label="发送消息"
            title="发送"
            disabled={!value.trim()}
            onClick={onSend}
          >
            <svg className="icon" aria-hidden="true"><use href="#i-send" /></svg>
          </button>
        </div>
      </div>
    </div>
  );
}
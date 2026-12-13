/** 底部输入区：整块圆角卡片 = textarea + 控制行（权限 / 模型 / 上下文占用 / 停止与发送）。
 * 高度自增在这里（useLayoutEffect 直接写 style.height），输入状态始终由 App 持有；
 * #modelChip 从顶栏迁到这里、#tokenCount 保留原 id，供 e2e 与调试读取。
 */
import { useLayoutEffect } from "react";
import type { CSSProperties, KeyboardEvent, RefObject } from "react";

/** 输入区入参；value/onChange 受控，发送与按键语义由 App 决定。 */
export interface ComposerProps {
  /** 当前草稿文本。 */
  value: string;
  /** 草稿变化回调（每次按键都触发）。 */
  onChange(value: string): void;
  /** 点击发送/回车时的回调；是否允许发送由 App 判断。 */
  onSend(): void;
  /** 中止本轮的回调；仅 running 时按钮可见。 */
  onStop(): void;
  /** 本轮是否在跑：决定停止按钮显隐。 */
  running: boolean;
  /** 当前模型名，显示在控制行的模型 chip 上。 */
  model: string;
  /** 上下文占用估算文案（App 用 estimateTokens 计算后传入，不含模型名）。 */
  tokenLabel: string;
  /** 上下文占用比例 0–1，控制行左侧小环按它填充。 */
  contextRatio: number;
  /** 指向 textarea，App 需要在切会话/发送后聚焦或清空。 */
  inputRef: RefObject<HTMLTextAreaElement | null>;
  /** 键盘语义（Enter 发送、Shift+Enter 换行、Esc 中止）由 App 统一处理。 */
  onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>): void;
}

/** 输入区；任务面板和错误条是独立组件，不在这里渲染。 */
export function Composer(props: ComposerProps) {
  const { value, onChange, onSend, onStop, running, model, tokenLabel, contextRatio, inputRef, onKeyDown } = props;

  /* 旧 autoGrow()：先归零再按 scrollHeight 夹到 36-336px，高度是动态数值。
   * 必须先设 auto，否则 scrollHeight 受上一次高度影响，删行后输入框不会回缩。 */
  useLayoutEffect(() => {
    const input = inputRef.current;
    if (!input) return;
    input.style.height = "auto";
    const next = Math.min(336, Math.max(36, input.scrollHeight));
    input.style.height = next + "px";
  }, [value, inputRef]);

  /* 环形填充比例：内联成数字变量，颜色与轨道全走 tokens。 */
  const ringStyle = { "--token-fill": Math.min(1, Math.max(0, contextRatio)) } as CSSProperties;

  return (
    <div className="composer" id="composer">
      <label className="sr-only" htmlFor="promptInput">
        消息输入
      </label>
      <textarea
        id="promptInput"
        className="composer-input"
        rows={1}
        placeholder="给 DeepRusting 一个任务，粘贴一段代码也行…（Enter 发送 · Shift+Enter 换行）"
        title="Enter 发送 · Shift+Enter 换行 · Esc 停止本轮"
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
          {/* 权限占位：目前只有「工作区可写」一种档位，等审批策略接上再换真控件。 */}
          <span className="perm-chip" title="当前权限：工作区内可写，越界操作会被拒绝">
            工作区可写
          </span>
          <span className="model-chip" id="modelChip" title={"当前模型：" + model}>
            {model}
          </span>
          <span className="token-count" id="tokenCount" aria-live="off" title="上下文占用估算">
            <span className="token-ring" style={ringStyle} aria-hidden="true"></span>
            {tokenLabel}
          </span>
        </div>
        <div className="composer-actions">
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
            title="发送（Enter）"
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

export default Composer;

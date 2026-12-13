/** 底部状态栏：消息数、工具调用数、token 估算、工作目录，以及引擎状态点。
 * 全部数值由 App 从 blocks 派生后传入，本组件无状态、不订阅。
 */
import type { TurnStatus } from "../types";

/** 状态栏入参；数值均为已统计好的绝对值。 */
export interface StatusbarProps {
  /** 当前会话的消息条数。 */
  messages: number;
  /** 工具卡片数量（一个工具调用算一次）。 */
  tools: number;
  /** 估算 token 总量（estimateTokens 累加）。 */
  tokens: number;
  /** 当前会话工作目录，过长时用省略号截断。 */
  cwd: string;
  /** 本轮状态，驱动引擎状态点的颜色。 */
  status: TurnStatus;
}

/** token 数量缩写，与旧渲染器一致：1.2k / 12k；不足 1000 显示原数。 */
function formatTokens(count: number): string {
  const n = Number(count) || 0;
  if (n < 1000) return String(n);
  return (n / 1000).toFixed(1).replace(/\.0$/, "") + "k";
}

/** 状态栏；右侧“rust · single-writer”是架构声明，不是动态数据。 */
export function Statusbar({ messages, tools, tokens, cwd, status }: StatusbarProps) {
  return (
    <footer className="statusbar" aria-label="运行状态">
      <div className="statusbar-left">
        <span className="statusbar-item">
          <span className="statusbar-num" id="statMessages">{messages}</span> 条消息
        </span>
        <span className="statusbar-sep" aria-hidden="true" />
        <span className="statusbar-item">
          <span className="statusbar-num" id="statTools">{tools}</span> 次工具
        </span>
        <span className="statusbar-sep" aria-hidden="true" />
        <span className="statusbar-item">
          <span className="statusbar-num" id="statTokens">{formatTokens(tokens)}</span> tokens
        </span>
        <span className="statusbar-sep" aria-hidden="true" />
        <span className="statusbar-item statusbar-cwd" id="statCwd" title={cwd}>
          {cwd || "—"}
        </span>
      </div>
      <div className="statusbar-right">
        <span className="statusbar-item statusbar-mono">rust · single-writer</span>
        <span className="statusbar-sep" aria-hidden="true" />
        <span className="statusbar-engine">
          <span className="statusbar-dot" id="engineDot" data-state={status} aria-hidden="true" />
          <span className="statusbar-engine-name">CORE</span>
        </span>
      </div>
    </footer>
  );
}

export default Statusbar;

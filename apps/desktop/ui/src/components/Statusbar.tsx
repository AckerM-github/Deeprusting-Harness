import type { TurnStatus } from "../types";

export interface StatusbarProps {
  messages: number;
  tools: number;
  tokens: number;
  cwd: string;
  status: TurnStatus;
}

/* same abbreviation as the legacy renderer: 1.2k tokens */
function formatTokens(count: number): string {
  const n = Number(count) || 0;
  if (n < 1000) return String(n);
  return (n / 1000).toFixed(1).replace(/\.0$/, "") + "k";
}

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

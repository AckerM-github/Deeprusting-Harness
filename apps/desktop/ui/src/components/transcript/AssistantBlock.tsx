import { useState } from "react";
import type { AssistantBlock as AssistantBlockModel } from "../../types";
import { Markdown } from "./Markdown";
import { formatDuration, formatTokens, ToolCard } from "./ToolCard";

function Icon({ name }: { name: string }) {
  return (
    <svg className="icon" aria-hidden="true">
      <use href={"#i-" + name} />
    </svg>
  );
}

/* 旧 render.js 的 reasoningRow：默认收起，点 head 展开。 */
function Reasoning({ text, seconds }: { text: string; seconds: number }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="reasoning" data-open={open ? "true" : "false"}>
      <button
        type="button"
        className="reasoning-head"
        aria-expanded={open}
        onClick={() => setOpen((current) => !current)}
      >
        <Icon name="brain" />
        {seconds > 0 ? "思考了 " + seconds + " 秒" : "思考过程"}
        <span className="reasoning-chevron">
          <Icon name="chevron" />
        </span>
      </button>
      <div className="reasoning-body">
        <div className="reasoning-body-inner">
          <div className="reasoning-text">{text}</div>
        </div>
      </div>
    </div>
  );
}

/* 一条已提交的 assistant 消息：reasoning → tools → 正文 → usage，顺序同旧 assistantBody。 */
export function AssistantBlock({ block }: { block: AssistantBlockModel }) {
  const usage = block.usage;
  return (
    <div className="blk blk-assistant" data-kind="assistant">
      <div className="msg-assistant">
        {block.reasoning ? <Reasoning text={block.reasoning} seconds={block.reasoningSeconds || 0} /> : null}
        {block.tools.length > 0 ? (
          <div className="tool-group">
            {block.tools.map((tool) => (
              <ToolCard key={tool.callId} tool={tool} />
            ))}
          </div>
        ) : null}
        {block.text ? <Markdown text={block.text} /> : null}
        {usage ? (
          <div className="msg-usage">
            <span className="usage-pill">{"输入 " + formatTokens(usage.inputTokens)}</span>
            <span className="usage-pill">{"输出 " + formatTokens(usage.outputTokens)}</span>
            {block.durationMs != null ? (
              <span className="usage-pill">{formatDuration(block.durationMs)}</span>
            ) : null}
          </div>
        ) : null}
      </div>
    </div>
  );
}

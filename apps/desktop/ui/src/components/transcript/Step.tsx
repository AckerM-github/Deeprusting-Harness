/** 一轮里的“一步”渲染：轨道 + 步号 + 内容（思考/工具/正文/用量）。
 * 工具数 ≥2 时合并成“工具调用 ×N”分组；状态色（done/warn/running/note）由内容推导。
 */
import { useState } from "react";
import type { ReactNode } from "react";
import type { AssistantBlock, Block, ToolState } from "../../types";
import { Markdown } from "./Markdown";
import { formatDuration, formatTokens, ToolCard } from "./ToolCard";

function Icon({ name }: { name: string }) {
  return (
    <svg className="icon" aria-hidden="true">
      <use href={"#i-" + name} />
    </svg>
  );
}

/** 一步里的思考：默认收起，点一行展开。DSH 里这一行叫「思考」。 */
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
        <span className="reasoning-label">思考</span>
        {seconds > 0 ? <span className="reasoning-meta">{seconds} 秒</span> : null}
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

/** 同一轮里的一组工具调用：只有一条时直接放卡片，避免多套一层标题。 */
function ToolCalls({ tools }: { tools: ToolState[] }) {
  if (tools.length === 0) return null;
  if (tools.length === 1) return <ToolCard tool={tools[0]} />;
  return (
    <div className="tool-calls">
      <div className="tool-calls-head">
        <Icon name="tool" />
        <span>{"工具调用 ×" + tools.length}</span>
      </div>
      <div className="tool-group">
        {tools.map((tool) => (
          <ToolCard key={tool.callId} tool={tool} />
        ))}
      </div>
    </div>
  );
}

/** 一条已提交的 assistant 消息 = 一步：思考 → 工具 → 正文 → 用量。 */
export function AssistantStep({ block }: { block: AssistantBlock }) {
  const usage = block.usage;
  return (
    <>
      {block.reasoning ? (
        <Reasoning text={block.reasoning} seconds={block.reasoningSeconds || 0} />
      ) : null}
      <ToolCalls tools={block.tools} />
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
    </>
  );
}

/** 一步：左边一条轨道 + 步号，右边是这一步的内容。
 * data-state 决定轨道圆点颜色；user 块不单独成步（气泡在轮头），直接返回 null。 */
export function Step({ block, index }: { block: Block; index: number }) {
  let body: ReactNode = null;
  let state: string = "done";
  switch (block.kind) {
    case "assistant":
      body = <AssistantStep block={block} />;
      if (block.tools.some((tool) => tool.isError)) state = "warn";
      break;
    case "tool":
      body = <ToolCard tool={block} />;
      if (block.isError) state = "warn";
      if (block.status === "running") state = "running";
      break;
    case "system":
      body = <div className="msg-system">{block.text}</div>;
      state = "note";
      break;
    case "compaction":
      body = (
        <div className="blk-compaction">
          <span className="compaction-text">
            {"上下文已压缩（覆盖 " + block.covered + " 条，摘要 " + formatTokens(block.summaryTokens) + " tokens）"}
          </span>
        </div>
      );
      state = "note";
      break;
    case "user":
      return null;
  }
  return (
    <li className="step" data-state={state}>
      <span className="step-rail" aria-hidden="true">
        <span className="step-index">{index}</span>
      </span>
      <div className="step-body">{body}</div>
    </li>
  );
}

import { useState } from "react";
import type { Block, RunState, UserBlock } from "../../types";
import { LiveBlock } from "./LiveBlock";
import { Step } from "./Step";
import { formatDuration, formatTokens } from "./ToolCard";
import { UserBubble } from "./UserBubble";

function Icon({ name }: { name: string }) {
  return (
    <svg className="icon" aria-hidden="true">
      <use href={"#i-" + name} />
    </svg>
  );
}

function toolCount(blocks: Block[]): number {
  let total = 0;
  for (const block of blocks) {
    if (block.kind === "assistant") total += block.tools.length;
    else if (block.kind === "tool") total += 1;
  }
  return total;
}

function usageTotals(blocks: Block[]): { input: number; output: number } | null {
  let input = 0;
  let output = 0;
  let seen = false;
  for (const block of blocks) {
    if (block.kind !== "assistant" || !block.usage) continue;
    seen = true;
    input += block.usage.inputTokens;
    output += block.usage.outputTokens;
  }
  return seen ? { input, output } : null;
}

function durationTotals(blocks: Block[]): number | null {
  let total = 0;
  let seen = false;
  for (const block of blocks) {
    if (block.kind !== "assistant" || block.durationMs == null) continue;
    seen = true;
    total += block.durationMs;
  }
  return seen ? total : null;
}

/* 一轮对话：用户气泡永远可见，下面的步骤可以整体折叠；点标题展开每一步。
 * 步骤粒度与 DSH 一致：思考、工具调用（两条以上给「工具调用 ×N」）、正文、用量。 */
export function Turn({
  user,
  blocks,
  live,
}: {
  user: UserBlock;
  blocks: Block[];
  live: RunState | null;
}) {
  const [open, setOpen] = useState(true);
  const tools = toolCount(blocks);
  const usage = usageTotals(blocks);
  const duration = durationTotals(blocks);
  const aborted = blocks.some(
    (block) => block.kind === "system" && block.text.indexOf("已停止") >= 0,
  );
  const running = live != null;
  const steps = blocks.length;
  const hasBody = steps > 0 || running;

  let title: string;
  if (running) title = "正在处理";
  else if (aborted) title = "已中止";
  else title = "已处理 " + steps + " 步";

  return (
    <div
      className="turn"
      data-open={open ? "true" : "false"}
      data-state={running ? "running" : aborted ? "aborted" : "done"}
    >
      <UserBubble block={user} />
      {hasBody ? (
        <button
          type="button"
          className="turn-head"
          aria-expanded={open}
          title={open ? "折叠这一轮" : "展开这一轮"}
          onClick={() => setOpen((current) => !current)}
        >
          <span className="turn-chev">
            <Icon name="chevron" />
          </span>
          <span className="turn-title">{title}</span>
          {steps > 0 ? <span className="turn-meta">{tools + " 次工具"}</span> : null}
          {duration != null ? <span className="turn-meta">{formatDuration(duration)}</span> : null}
          {usage ? (
            <span className="turn-usage">
              {"输入 " + formatTokens(usage.input) + " · 输出 " + formatTokens(usage.output)}
            </span>
          ) : null}
          {running ? <span className="spinner turn-spinner" /> : null}
        </button>
      ) : null}
      {hasBody ? (
        <div className="turn-body">
          <div className="turn-body-inner">
            <ol className="steps">
              {blocks.map((block, index) => (
                <Step
                  key={block.kind === "tool" ? "tool:" + block.callId : block.id}
                  block={block}
                  index={index + 1}
                />
              ))}
              {live ? (
                <li className="step step-live" data-state="running">
                  <span className="step-rail" aria-hidden="true">
                    <span className="spinner" />
                  </span>
                  <div className="step-body">
                    <LiveBlock run={live} />
                  </div>
                </li>
              ) : null}
            </ol>
          </div>
        </div>
      ) : null}
    </div>
  );
}

/** 正在生成的一轮（尚未提交成 assistant block）：思考条 + 按顺序的正文/工具段 + 状态行。
 * 状态行文案由 segments 的当前形态推导，只用 run 里的实时数据，不发 IPC。
 */
import type { RunState } from "../../types";
import { formatTokens, ToolCard } from "./ToolCard";

function Icon({ name }: { name: string }) {
  return (
    <svg className="icon" aria-hidden="true">
      <use href={"#i-" + name} />
    </svg>
  );
}

/* 对齐旧 ensureLive/paintLive 的 .live 结构。
 * 旧页面在这里不渲染 usage（usage 只在提交后的 assistant 消息上出现），这里保持一致。 */
/** 实时生成块；segments 里的工具段去 run.tools 里取最新状态，取不到就不渲染。 */
export function LiveBlock({ run }: { run: RunState }) {
  const reasoningText = run.reasoning || "";
  const hasText = run.segments.some((segment) => segment.kind === "text" && segment.text !== "");
  /* 一旦开始输出正文就收起“思考中”条，否则两个都在会显得重复；思考内容已折叠在正文上方。 */
  const reasoningHidden = !reasoningText || hasText;
  const reasoningLabel = reasoningText
    ? "思考中… " + formatTokens(Math.round(reasoningText.length / 2)) + " 字"
    : "思考中…";
  const last = run.segments[run.segments.length - 1];
  const statusLabel =
    run.status === "aborting"
      ? "正在停止"
      : last && last.kind === "tool"
        ? "正在执行工具"
        : !hasText && reasoningText
          ? "正在思考"
          : "正在生成";

  return (
    <div className="blk blk-assistant">
      <div className="msg-assistant">
        <div className="live">
          <div className="live-reasoning" hidden={reasoningHidden}>
            <Icon name="brain" />
            <span className="live-reasoning-text">{reasoningLabel}</span>
          </div>
          <div className="live-segments">
            {run.segments.map((segment, index) => {
              const key = index + ":" + segment.kind;
              if (segment.kind === "tool") {
                const tool = run.tools[segment.callId];
                return tool ? <ToolCard key={key} tool={tool} /> : null;
              }
              return (
                <div className="live-text" key={key}>
                  {segment.text}
                </div>
              );
            })}
            <span className="caret" />
          </div>
          <div className="live-status" data-state={run.status === "aborting" ? "aborting" : "running"}>
            <span className="dots">
              <i />
              <i />
              <i />
            </span>
            <span className="live-status-text">{statusLabel}</span>
          </div>
        </div>
      </div>
    </div>
  );
}

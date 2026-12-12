import { useEffect, useRef, useState } from "react";
import type { ToolState } from "../../types";

function Icon({ name }: { name: string }) {
  return (
    <svg className="icon" aria-hidden="true">
      <use href={"#i-" + name} />
    </svg>
  );
}

export function formatTokens(value: number): string {
  return value < 1000 ? String(value) : (value / 1000).toFixed(1).replace(/\.0$/, "") + "k";
}

export function formatDuration(ms: number): string {
  return ms < 1000 ? Math.round(ms) + "ms" : (ms / 1000).toFixed(1).replace(/\.0$/, "") + "s";
}

const SUMMARY_KEYS = ["path", "file", "filePath", "pathPattern", "cmd", "command", "pattern", "query", "url", "name", "prompt"];

/* 与旧 render.js 一致：从参数 JSON 里挑一个最有信息量的字段做折叠摘要。 */
function summarizeArguments(raw: string): string {
  if (!raw) return "";
  const text = String(raw);
  try {
    const value: unknown = JSON.parse(text);
    if (value && typeof value === "object" && !Array.isArray(value)) {
      const record = value as Record<string, unknown>;
      for (const key of SUMMARY_KEYS) {
        const candidate = record[key];
        if (typeof candidate === "string" && candidate) return candidate;
      }
      return JSON.stringify(value);
    }
  } catch {
    /* 解析失败：落到下面的一行摘要 */
  }
  return text.replace(/\s+/g, " ").slice(0, 88);
}

function prettyArguments(raw: string): string {
  if (!raw) return "(无参数)";
  try {
    return JSON.stringify(JSON.parse(raw), null, 2);
  } catch {
    return String(raw);
  }
}

/* 工具卡片：对齐旧 paintToolCard 的 DOM 与状态推导；结果文本优先 content（旧版还有 text 兜底，类型里没有）。 */
export function ToolCard({ tool, defaultOpen }: { tool: ToolState; defaultOpen?: boolean }) {
  /* 旧 paintToolCard 在构建时就把错误卡片展开；初始值直接带上，避免首帧闪一下。 */
  const [open, setOpen] = useState(defaultOpen === true || (tool.status !== "running" && tool.isError));
  const userToggled = useRef(false);
  const state = tool.status === "running" ? "running" : tool.isError ? "error" : "done";
  const summary = summarizeArguments(tool.arguments);
  const argsText = prettyArguments(tool.arguments);
  const resultText = tool.content != null ? String(tool.content) : "";
  const hasResult = resultText !== "";

  useEffect(() => {
    if (!userToggled.current && tool.status !== "running" && tool.isError) setOpen(true);
  }, [tool.status, tool.isError]);

  function toggle(): void {
    userToggled.current = true;
    setOpen((current) => !current);
  }

  return (
    <div className="tool-card" data-state={state} data-open={open ? "true" : "false"}>
      <button type="button" className="tool-head" aria-expanded={open} onClick={toggle}>
        <span className="tool-glyph">
          <Icon name="tool" />
        </span>
        <span className="tool-name">{tool.name || "tool"}</span>
        <span className="tool-arg-summary" title={summary}>
          {summary}
        </span>
        <span className="tool-status">
          {state === "running" ? (
            <>
              <span className="spinner" />
              运行中
            </>
          ) : state === "error" ? (
            <>
              <Icon name="alert" />
              失败
            </>
          ) : (
            <>
              <Icon name="check" />
              {tool.durationMs != null ? formatDuration(tool.durationMs) : "完成"}
            </>
          )}
        </span>
        <span className="tool-chevron">
          <Icon name="chevron" />
        </span>
      </button>
      <div className="tool-body">
        <div className="tool-body-inner">
          <div className="tool-section">
            <div className="tool-section-label">参数</div>
            <pre className="tool-pre">{argsText}</pre>
          </div>
          <div
            className="tool-section tool-result"
            data-error={state === "error" ? "true" : "false"}
            data-empty={hasResult ? "false" : "true"}
          >
            <div className="tool-section-label">{state === "error" ? "错误" : "结果"}</div>
            <pre className="tool-pre" hidden={!hasResult}>
              {resultText}
            </pre>
            <span className="tool-empty" hidden={hasResult}>
              没有输出
            </span>
          </div>
        </div>
      </div>
    </div>
  );
}

/** 工具调用卡片：头部一行摘要（工具名 + 关键参数 + 状态），展开后显示完整参数与结果。
 * 状态推导（running/error/done）与旧 paintToolCard 一致；本组件不自带数据请求，
 * 全部状态来自上层的 ToolState（store 里按 toolCallId 合并事件更新）。
 */
import { useEffect, useRef, useState } from "react";
import type { ToolState } from "../../types";

function Icon({ name }: { name: string }) {
  return (
    <svg className="icon" aria-hidden="true">
      <use href={"#i-" + name} />
    </svg>
  );
}

/** token 缩写：1.2k；不足 1000 原样显示。多处共用，口径与 App 的 formatTokens 一致。 */
export function formatTokens(value: number): string {
  return value < 1000 ? String(value) : (value / 1000).toFixed(1).replace(/\.0$/, "") + "k";
}

/** 时长格式化：不足 1 秒显示毫秒，否则保留一位小数的秒。 */
export function formatDuration(ms: number): string {
  return ms < 1000 ? Math.round(ms) + "ms" : (ms / 1000).toFixed(1).replace(/\.0$/, "") + "s";
}

/** 折叠摘要的候选字段，按信息量排序；命中第一个非空字符串就用它。 */
const SUMMARY_KEYS = ["path", "file", "filePath", "pathPattern", "cmd", "command", "pattern", "query", "url", "name", "prompt"];

/* 与旧 render.js 一致：从参数 JSON 里挑一个最有信息量的字段做折叠摘要。
 * 不是 JSON 时压成单行截 88 字符，保证头部永远只占一行。 */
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

/** 展开区的参数展示：能解析成 JSON 就缩进，否则原样输出。 */
function prettyArguments(raw: string): string {
  if (!raw) return "(无参数)";
  try {
    return JSON.stringify(JSON.parse(raw), null, 2);
  } catch {
    return String(raw);
  }
}

/* 工具卡片：对齐旧 paintToolCard 的 DOM 与状态推导；结果文本优先 content（旧版还有 text 兜底，类型里没有）。 */
/** 工具卡片。 */
export function ToolCard({ tool, defaultOpen }: { tool: ToolState; defaultOpen?: boolean }) {
  /* 修复占位的语义是「用户停了」而不是「工具坏了」：不自动展开，也不画成失败。 */
  const stopped = !!tool.repair && tool.isError;
  /* 真正的错误卡片在构建时就展开；初始值直接带上，避免首帧闪一下。 */
  const [open, setOpen] = useState(defaultOpen === true || (tool.status !== "running" && tool.isError && !stopped));
  /* 用户手动折叠过之后，后续状态更新不再自动展开，否则会跟用户抢控制权。 */
  const userToggled = useRef(false);
  const state = tool.status === "running" ? "running" : stopped ? "stopped" : tool.isError ? "error" : "done";
  const summary = summarizeArguments(tool.arguments);
  const argsText = prettyArguments(tool.arguments);
  const resultText = tool.content != null ? String(tool.content) : "";
  const hasResult = resultText !== "";

  useEffect(() => {
    if (!userToggled.current && tool.status !== "running" && tool.isError && !stopped) setOpen(true);
  }, [tool.status, tool.isError, stopped]);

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
          ) : state === "stopped" ? (
            <>
              <Icon name="stop" />
              已停止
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
            <div className="tool-section-label">
              {state === "stopped" ? "说明" : state === "error" ? "错误" : "结果"}
            </div>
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

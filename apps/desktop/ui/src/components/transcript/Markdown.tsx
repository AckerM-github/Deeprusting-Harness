/** markdown 正文渲染 + 代码块复制按钮的事件委托（旧版把委托绑在 #flow 上）。
 * 复制成功用 CustomEvent("dr:toast") 让外壳弹提示，本组件不直接操作 App state。
 * 安全性依赖 lib/markdown 的“先转义再拼标签”约定。
 */
import type { MouseEvent } from "react";
import { renderMarkdown } from "../../lib/markdown";

/* 旧页面把 .code-copy 的点击委托在 #flow 上（app.js bindFlow），这里收进 Markdown 自己：
 * 复制成功后通过 dr:toast 事件让外壳弹提示，外壳不需要再绑定 .code-copy。 */
/** 旧式复制兜底：navigator.clipboard 不可用（http 或选区限制）时用 execCommand。 */
function legacyCopy(text: string): boolean {
  const area = document.createElement("textarea");
  area.value = text;
  area.setAttribute("readonly", "");
  area.style.position = "fixed";
  area.style.opacity = "0";
  document.body.appendChild(area);
  area.select();
  let ok = false;
  try {
    ok = document.execCommand("copy");
  } catch {
    ok = false;
  }
  document.body.removeChild(area);
  return ok;
}

/** 优先异步剪贴板 API，失败再退回 legacyCopy；始终 resolve 成布尔值。 */
function copyText(text: string): Promise<boolean> {
  const clipboard = navigator.clipboard;
  if (clipboard && typeof clipboard.writeText === "function") {
    return clipboard.writeText(text).then(
      () => true,
      () => legacyCopy(text)
    );
  }
  return Promise.resolve(legacyCopy(text));
}

/** 事件委托：从最近一次点击的 .code-copy 读 data-code，成功后给按钮打 1.4s 的已复制标记。 */
function onCodeCopyClick(event: MouseEvent<HTMLDivElement>): void {
  const target = event.target;
  if (!(target instanceof Element)) return;
  const copyButton = target.closest<HTMLElement>(".code-copy");
  if (!copyButton) return;
  event.preventDefault();
  const code = copyButton.getAttribute("data-code") || "";
  void copyText(code).then((ok) => {
    copyButton.setAttribute("data-copied", "true");
    window.dispatchEvent(
      new CustomEvent("dr:toast", {
        detail: ok
          ? { message: "代码已复制", tone: "info" }
          : { message: "复制失败，请手动选择", tone: "warn" },
      })
    );
    window.setTimeout(() => {
      copyButton.removeAttribute("data-copied");
    }, 1400);
  });
}

/** 渲染一段 markdown；文本变化时整块 HTML 重算（量小，暂不做 diff）。 */
export function Markdown({ text }: { text: string }) {
  return (
    <div
      className="md"
      onClick={onCodeCopyClick}
      dangerouslySetInnerHTML={{ __html: renderMarkdown(text) }}
    />
  );
}

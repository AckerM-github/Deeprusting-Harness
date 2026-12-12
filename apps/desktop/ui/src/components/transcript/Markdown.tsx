import type { MouseEvent } from "react";
import { renderMarkdown } from "../../lib/markdown";

/* 旧页面把 .code-copy 的点击委托在 #flow 上（app.js bindFlow），这里收进 Markdown 自己：
 * 复制成功后通过 dr:toast 事件让外壳弹提示，外壳不需要再绑定 .code-copy。 */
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

export function Markdown({ text }: { text: string }) {
  return (
    <div
      className="md"
      onClick={onCodeCopyClick}
      dangerouslySetInnerHTML={{ __html: renderMarkdown(text) }}
    />
  );
}

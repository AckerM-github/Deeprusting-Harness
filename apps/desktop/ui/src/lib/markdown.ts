/** Markdown 渲染器：把模型输出的 markdown 转成 HTML 字符串，供 transcript 组件展示。
 * 安全约定：所有用户文本先 escape，再拼接本文件自己生成的标签，因此返回值可以安全地
 * 交给 dangerouslySetInnerHTML；不引入第三方 markdown 库（零构建、离线可用）。
 * 反引号用 String.fromCharCode(96) 构造，避免与模板字符串/旧页面的转义规则冲突。
 */

/* 行内代码占位符：先把代码片段挖出来，避免其中的 * _ 等被后面的行内语法误匹配。 */
const PH = "\u0001";
const BT = String.fromCharCode(96);
const ESC: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" };
const IDENT = /^[A-Za-z_$\u4e00-\u9fa5][\w$\u4e00-\u9fa5]*/;
const KEYWORD = /^(?:as|async|await|break|case|catch|class|const|continue|crate|def|do|dyn|elif|else|enum|except|export|extern|false|fn|for|from|func|if|impl|import|in|interface|let|loop|match|mod|move|mut|new|None|null|package|pass|pub|raise|ref|return|self|Self|static|struct|super|switch|throw|trait|true|try|type|un|unsafe|use|var|void|where|while|yield)$/;
const HASH_COMMENT = /^(?:py|python|sh|bash|shell|zsh|toml|yaml|yml|rb|ruby|r|ini|conf|dockerfile|makefile)$/;
const FENCE_OPEN = new RegExp("^\\s{0,3}(" + BT + "{3,}|~{3,})\\s*([^\\s" + BT + "]*)\\s*$");
const FENCE_CLOSE = new RegExp("^\\s{0,3}(?:" + BT + "{3,}|~{3,})\\s*$");
const INLINE_CODE = new RegExp(BT + "([^" + BT + "]+)" + BT, "g");
const COPY_ICON =
  '<svg class="icon" aria-hidden="true" viewBox="0 0 16 16"><rect x="5.9" y="5.9" width="7.3" height="7.3" rx="1.6"/>' +
  '<path d="M10.4 5.7V4.2c0-.8-.6-1.4-1.4-1.4H4.2c-.8 0-1.4.6-1.4 1.4V9c0 .8.6 1.4 1.4 1.4h1.5"/></svg>';

/** HTML 转义；null/undefined 当空串。 */
function esc(text: unknown): string {
  return String(text == null ? "" : text).replace(/[&<>"]/g, (c) => ESC[c]);
}

/** 高亮 token 的 span；内容一律转义。 */
function span(cls: string, text: string): string {
  return '<span class="tok-' + cls + '">' + esc(text) + "</span>";
}

/* 很小的语法高亮；不认识的内容一律转义后原样输出。
 * 只区分注释/字符串/数字/关键字/函数名，够读代码即可，不追求语言完整性。 */
function highlight(code: string, lang: string): string {
  const hash = HASH_COMMENT.test(lang);
  let out = "";
  let i = 0;
  const n = code.length;
  while (i < n) {
    const ch = code.charAt(i);
    const pair = code.slice(i, i + 2);
    if (pair === "/*") {
      let blockEnd = code.indexOf("*/", i + 2);
      blockEnd = blockEnd < 0 ? n : blockEnd + 2;
      out += span("comment", code.slice(i, blockEnd));
      i = blockEnd;
    } else if (pair === "//" || (hash && ch === "#")) {
      let lineEnd = code.indexOf("\n", i);
      lineEnd = lineEnd < 0 ? n : lineEnd;
      out += span("comment", code.slice(i, lineEnd));
      i = lineEnd;
    } else if (ch === '"' || ch === "'" || ch === BT) {
      let j = i + 1;
      while (j < n && code.charAt(j) !== ch && code.charAt(j) !== "\n") {
        j += code.charAt(j) === "\\" ? 2 : 1;
      }
      out += span("string", code.slice(i, Math.min(j + 1, n)));
      i = Math.min(j + 1, n);
    } else if (/[0-9]/.test(ch) && !/[\w$.]/.test(code.charAt(i - 1))) {
      /* 前一个字符是标识符字符时不当数字：避免把 v1、a2b 里的 2 高亮成数字。 */
      const number = /^(?:0x[\da-fA-F_]+|\d[\d_]*\.?[\d_]*(?:[eE][+-]?\d+)?)/.exec(code.slice(i));
      if (number) {
        out += span("number", number[0]);
        i += number[0].length;
      } else {
        out += esc(ch);
        i += 1;
      }
    } else {
      const ident = IDENT.exec(code.slice(i));
      if (ident) {
        if (KEYWORD.test(ident[0])) out += span("keyword", ident[0]);
        else if (/^\s*\(/.test(code.slice(i + ident[0].length))) out += span("function", ident[0]);
        else out += esc(ident[0]);
        i += ident[0].length;
      } else {
        out += esc(ch);
        i += 1;
      }
    }
  }
  return out;
}

/** 代码块：带语言标签与复制按钮；代码原文塞进 data-code 交给事件委托读取。 */
function codeBlock(code: string, lang: string): string {
  const label = String(lang || "text").toLowerCase();
  return (
    '<div class="code-block"><div class="code-head"><span class="code-lang">' + esc(label) + "</span>" +
    '<button type="button" class="code-copy" data-code="' + esc(code) +
    '" aria-label="复制代码" title="复制代码">' + COPY_ICON + "<span>复制</span></button></div>" +
    '<pre class="code-pre scroll-elevated"><code>' + highlight(code, label) + "</code></pre></div>"
  );
}

/** 行内语法：先把代码整段替换成占位符，再处理链接/加粗/斜体/删除线，最后还原代码。 */
function inline(raw: unknown): string {
  const codes: string[] = [];
  let text = String(raw == null ? "" : raw).replace(INLINE_CODE, (_whole: string, code: string) => {
    codes.push(code);
    return PH + "C" + (codes.length - 1) + PH;
  });
  text = esc(text);
  text = text.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (_whole: string, label: string, url: string) =>
    /* 只放行 http(s)/mailto，其余协议（javascript: 等）只留文字。 */
    /^(?:https?:|mailto:)/i.test(url)
      ? '<a href="' + esc(url) + '" target="_blank" rel="noreferrer noopener">' + label + "</a>"
      : label
  );
  text = text.replace(/\*\*([^*\n]+)\*\*/g, "<strong>$1</strong>");
  text = text.replace(/(^|[^*])\*([^*\n]+)\*(?=[^*]|$)/g, "$1<em>$2</em>");
  text = text.replace(/~~([^~\n]+)~~/g, "<del>$1</del>");
  return text.replace(new RegExp(PH + "C(\\d+)" + PH, "g"), (_whole: string, index: string) =>
    "<code>" + esc(codes[Number(index)]) + "</code>"
  );
}

/** 段落是否到此为止：下一行能开启新的块级结构时，当前段落收尾。 */
function isBlockStart(line: string): boolean {
  return FENCE_OPEN.test(line) ||
    /^\s{0,3}#{1,4}\s+/.test(line) ||
    /^\s{0,3}>\s?/.test(line) ||
    /^\s{0,3}(?:[-*+]|\d{1,3}[.)])\s+/.test(line) ||
    /^\s{0,3}(?:-{3,}|\*{3,}|_{3,})\s*$/.test(line);
}

/** 块级解析：围栏代码、标题、分隔线、引用、有序/无序列表、段落。行级状态机。 */
function blocks(text: string): string {
  const lines = text.split("\n");
  let out = "";
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const fence = FENCE_OPEN.exec(line);
    if (fence) {
      const body: string[] = [];
      i += 1;
      while (i < lines.length && !FENCE_CLOSE.test(lines[i])) {
        body.push(lines[i]);
        i += 1;
      }
      i += 1;
      out += codeBlock(body.join("\n"), fence[2]);
      continue;
    }
    if (!line.trim()) {
      i += 1;
      continue;
    }
    const heading = /^\s{0,3}(#{1,4})\s+(.*)$/.exec(line);
    if (heading) {
      out += "<h" + heading[1].length + ">" + inline(heading[2]) + "</h" + heading[1].length + ">";
      i += 1;
      continue;
    }
    if (/^\s{0,3}(?:-{3,}|\*{3,}|_{3,})\s*$/.test(line)) {
      out += "<hr/>";
      i += 1;
      continue;
    }
    if (/^\s{0,3}>\s?/.test(line)) {
      const quote: string[] = [];
      while (i < lines.length && /^\s{0,3}>\s?/.test(lines[i])) {
        quote.push(lines[i].replace(/^\s{0,3}>\s?/, ""));
        i += 1;
      }
      out += "<blockquote>" + blocks(quote.join("\n")) + "</blockquote>";
      continue;
    }
    const item = /^\s{0,3}([-*+]|\d{1,3}[.)])\s+/.exec(line);
    if (item) {
      const ordered = /\d/.test(item[1]);
      const tag = ordered ? "ol" : "ul";
      const items: string[] = [];
      while (i < lines.length) {
        const bullet = /^\s{0,3}(?:[-*+]|\d{1,3}[.)])\s+(.*)$/.exec(lines[i]);
        if (!bullet) {
          if (!lines[i].trim()) {
            i += 1;
            continue;
          }
          break;
        }
        let content = bullet[1];
        i += 1;
        while (i < lines.length && /^\s{2,}\S/.test(lines[i]) &&
               !/^\s{0,3}(?:[-*+]|\d{1,3}[.)])\s+/.test(lines[i])) {
          content += " " + lines[i].trim();
          i += 1;
        }
        items.push("<li>" + inline(content) + "</li>");
      }
      out += "<" + tag + ">" + items.join("") + "</" + tag + ">";
      continue;
    }
    const para = [line];
    i += 1;
    while (i < lines.length && lines[i].trim() && !isBlockStart(lines[i])) {
      para.push(lines[i]);
      i += 1;
    }
    out += "<p>" + inline(para.join("\n")) + "</p>";
  }
  return out;
}

/** 渲染一段 markdown 为 HTML 字符串。空输入返回空串。 */
export function renderMarkdown(source: string): string {
  return source ? blocks(String(source).replace(/\r\n?/g, "\n")) : "";
}

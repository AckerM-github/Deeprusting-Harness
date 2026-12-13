/** markdown 渲染器单测：renderMarkdown 只负责把文本转成 HTML 字符串。
 * 重点在边界：围栏 / 行内代码 / 加粗 / 链接的识别范围、HTML 转义、未闭合围栏与空输入。
 * 反引号用 String.fromCharCode(96) 构造，与渲染器自身的写法保持一致。
 */
import { describe, expect, it } from "vitest";
import { renderMarkdown } from "../src/lib/markdown";

const BT = String.fromCharCode(96);
const fence = (lang: string, body: string) => BT + BT + BT + lang + "\n" + body + "\n" + BT + BT + BT;

describe("renderMarkdown 块级边界", () => {
  it("空字符串返回空串", () => {
    expect(renderMarkdown("")).toBe("");
  });

  it("围栏代码块生成 code-block 与语言标签，不当段落", () => {
    const html = renderMarkdown(fence("rust", "fn main() {\n    let x = 1;\n}"));
    expect(html).toContain('<div class="code-block">');
    expect(html).toContain('<span class="code-lang">rust</span>');
    expect(html).toContain('<span class="tok-keyword">fn</span>');
    expect(html).toContain('<span class="tok-function">main</span>');
    expect(html).toContain('<span class="tok-number">1</span>');
    expect(html).not.toContain("<p>");
  });

  it("语言标签大写转小写，无语言时退回 text", () => {
    expect(renderMarkdown(fence("JS", "let a = 1;"))).toContain('<span class="code-lang">js</span>');
    expect(renderMarkdown(BT + BT + BT + "\nplain\n" + BT + BT + BT)).toContain(
      '<span class="code-lang">text</span>',
    );
  });

  it("未闭合围栏把剩余内容都当代码，不产生段落", () => {
    const html = renderMarkdown(BT + BT + BT + "py\nprint(1)");
    expect(html).toContain('<span class="code-lang">py</span>');
    expect(html).toContain('<span class="tok-function">print</span>');
    expect(html).not.toContain("<p>");
  });

  it("标题与分隔线各自成块", () => {
    expect(renderMarkdown("## 标题")).toBe("<h2>标题</h2>");
    expect(renderMarkdown("---")).toBe("<hr/>");
  });
});

describe("renderMarkdown 行内边界", () => {
  it("行内代码优先于加粗/斜体，星号不被误解析", () => {
    const html = renderMarkdown("行内 " + BT + "a*b*c" + BT + " 代码");
    expect(html).toContain("<code>a*b*c</code>");
    expect(html).not.toContain("<em>");
    expect(html).not.toContain("<strong>");
  });

  it("行内代码内容也做 HTML 转义", () => {
    expect(renderMarkdown(BT + "<b>" + BT)).toBe("<p><code>&lt;b&gt;</code></p>");
  });

  it("双星号渲染为 strong，不残留星号", () => {
    const html = renderMarkdown("这是 **重点** 内容");
    expect(html).toContain("<strong>重点</strong>");
    expect(html).not.toContain("**");
  });

  it("http(s) 与 mailto 链接放行，其他协议只留文字", () => {
    const link = renderMarkdown("[官网](https://example.com/docs)");
    expect(link).toContain('<a href="https://example.com/docs"');
    expect(link).toContain('target="_blank"');
    expect(link).toContain('rel="noreferrer noopener"');
    expect(renderMarkdown("[邮件](mailto:a@b.c)")).toContain('href="mailto:a@b.c"');
    const bad = renderMarkdown("[点我](javascript:void)");
    expect(bad).toBe("<p>点我</p>");
    expect(bad).not.toContain("<a ");
  });

  it("HTML 特殊字符一律转义，不产生可执行标签", () => {
    const html = renderMarkdown('<script>alert("x")</script>');
    expect(html).toContain("&lt;script&gt;");
    expect(html).toContain("&quot;x&quot;");
    expect(html).not.toContain("<script>");
  });
});

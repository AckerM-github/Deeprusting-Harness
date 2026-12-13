//! `web_fetch`：把网页读成文本。
//!
//! 工具只发一次 GET，返回一个紧凑 JSON：最终 URL、状态码、Content-Type、
//! 抽取出的文本与截断标记。只接受 `http`/`https`，其它协议在尝试连接前就拒绝。
//! 请求不经过工作区沙箱：机器防火墙是唯一边界。
//! 关键不变量：失败也是结构化 JSON（带 error 字段），而非 Err；
//! 响应体与返回文本都有硬上限，命中任一项即 truncated=true。

use std::sync::OnceLock;
use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use reqwest::{Client, Url};
use serde_json::{json, Value};

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// 单次请求的总超时 30 秒，含重定向与读取 body 的时间。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// 最多跟随 5 次重定向，超过即失败。
const MAX_REDIRECTS: usize = 5;
/// 从响应体读取的字节硬上限（512 KiB），超出部分直接丢弃。
const MAX_BODY_BYTES: usize = 512 * 1024;
/// 声明的 `Content-Length` 超过该值（16 MiB）时，在 body 到达前就拒绝。
///
/// 只靠读取上限仍会开始下载一个声称几 GB 的响应，所以对荒谬声明直接报 `too_large`。
const MAX_DECLARED_BYTES: u64 = 16 * 1024 * 1024;
/// 返回给模型的默认文本字符数（20000）。
const DEFAULT_MAX_CHARS: usize = 20_000;
/// 每个请求携带的 User-Agent，版本号来自 crate 元数据。
const USER_AGENT: &str = concat!("DeepRusting/", env!("CARGO_PKG_VERSION"));
/// 内容永远不算可见文本的标签名（小写比较），整体丢弃而不是只去标签。
const HIDDEN_ELEMENTS: [&str; 6] = ["script", "style", "nav", "header", "footer", "aside"];

// 统一的参数错误构造：保持文案一致。
fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(message.into())
}

/// 进程内共享的 HTTP 客户端，只构建一次。
///
/// 构建可能失败（TLS provider、resolver），失败信息保存成可读字符串返回给模型，
/// 而不是 panic；之后每次调用都复用同一个客户端。
fn client() -> std::result::Result<&'static Client, String> {
    static CLIENT: OnceLock<std::result::Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
                .user_agent(USER_AGENT)
                // 小的空闲连接池让连续调用便宜，又不会长期攥着一堆 keep-alive 连接。
                .pool_max_idle_per_host(2)
                .build()
                .map_err(|err| err.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

// url 只做形状校验；协议与主机交给后面的 Url 解析，便于给出更精确的错误码。
fn parse_url(args: &Value) -> Result<String> {
    let raw = args
        .get("url")
        .ok_or_else(|| invalid("url is required"))?
        .as_str()
        .ok_or_else(|| invalid("url must be a string"))?;
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(invalid("url must not be empty"));
    }
    Ok(raw.to_string())
}

// max_chars 可选；0 视为非法，超出 usize 的取值饱和为 usize::MAX。
fn parse_max_chars(args: &Value) -> Result<usize> {
    let Some(value) = args.get("max_chars") else {
        return Ok(DEFAULT_MAX_CHARS);
    };
    let chars = value
        .as_u64()
        .ok_or_else(|| invalid("max_chars must be a non-negative integer"))?;
    if chars == 0 {
        return Err(invalid("max_chars must be at least 1"));
    }
    Ok(usize::try_from(chars).unwrap_or(usize::MAX))
}

// 失败也返回结构化 JSON（url/error/message），模型可以稳定地按字段判断。
fn error_result(url: &str, code: &str, message: impl Into<String>) -> ToolOutcome {
    ToolOutcome::error(
        json!({
            "url": url,
            "error": code,
            "message": message.into(),
        })
        .to_string(),
    )
}

// HTTP 非 2xx 单独一种错误形状：额外带上 status 与 content_type。
fn http_error_result(
    url: &str,
    status: u16,
    content_type: &str,
    message: impl Into<String>,
) -> ToolOutcome {
    ToolOutcome::error(
        json!({
            "url": url,
            "status": status,
            "content_type": content_type,
            "error": "http_error",
            "message": message.into(),
        })
        .to_string(),
    )
}

// 把 reqwest 错误细分成 timeout / 连接失败 / 重定向过多，便于模型区分重试策略。
fn request_error(url: &str, err: &reqwest::Error) -> ToolOutcome {
    if err.is_timeout() {
        return error_result(
            url,
            "timeout",
            format!(
                "the request timed out after {} seconds",
                REQUEST_TIMEOUT.as_secs()
            ),
        );
    }
    let message = if err.is_connect() {
        format!("could not connect to the server: {err}")
    } else if err.is_redirect() {
        format!("too many redirects (the limit is {MAX_REDIRECTS}): {err}")
    } else {
        format!("request failed: {err}")
    };
    error_result(url, "http_error", message)
}

// 缺失或非 ASCII 时退化为空串，后续按非 HTML 处理。
fn content_type_of(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

// 只看 MIME 主类型，忽略 `charset` 等参数。
fn is_html(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("text/html"))
}

// 按字符（char_indices）裁剪，绝不切开 UTF-8 多字节字符。
fn clip_text(text: &str, max_chars: usize) -> (String, bool) {
    match text.char_indices().nth(max_chars) {
        Some((index, _)) => (text[..index].to_string(), true),
        None => (text.to_string(), false),
    }
}

/// 把 HTML 降级成可读文本。
///
/// 这是有意的近似而不是解析器：隐藏元素整体丢弃、标签变成空格、常见实体解码、
/// 空白折叠；再精确就需要引入 HTML 解析依赖，超出本工具职责。
fn extract_text(html: &str) -> String {
    let visible = remove_hidden_elements(html);
    let stripped = strip_tags(&visible);
    let decoded = decode_entities(&stripped);
    normalize_whitespace(&decoded)
}

/// 删除注释与隐藏元素的内容。
///
/// 扫描在 ASCII 小写副本上进行，因此字节偏移对原串同样有效
/// （ASCII 小写不改变长度），切片始终落在字符边界上。
fn remove_hidden_elements(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut pos = 0;
    let mut copied = 0;
    while pos < bytes.len() {
        let Some(offset) = lower[pos..].find('<') else {
            break;
        };
        let start = pos + offset;
        if lower[start..].starts_with("<!--") {
            out.push_str(&html[copied..start]);
            match lower[start + 4..].find("-->") {
                Some(end) => {
                    copied = start + 4 + end + 3;
                    pos = copied;
                }
                // 找不到闭合标签说明页面被截断，保守地丢弃到文末。
                None => {
                    copied = bytes.len();
                    pos = bytes.len();
                }
            }
            continue;
        }
        let Some((name, name_end)) = tag_name(&lower, start) else {
            pos = start + 1;
            continue;
        };
        let Some(tag_end) = tag_end(&lower, name_end) else {
            pos = start + 1;
            continue;
        };
        let closing = bytes.get(start + 1) == Some(&b'/');
        let self_closing = tag_end >= start + 2 && bytes.get(tag_end - 2) == Some(&b'/');
        if !closing && !self_closing && HIDDEN_ELEMENTS.contains(&name.as_str()) {
            out.push_str(&html[copied..start]);
            match find_closing(&lower, tag_end, &name) {
                Some(end) => {
                    copied = end;
                    pos = end;
                }
                None => {
                    copied = bytes.len();
                    pos = bytes.len();
                }
            }
        } else {
            pos = tag_end;
        }
    }
    out.push_str(&html[copied..]);
    out
}

/// 从 `start` 处的 `<` 解析出（已小写的）标签名及其结束下标；
/// `<` 不像标签开头（如 `a < b`）时返回 None。
fn tag_name(lower: &str, start: usize) -> Option<(String, usize)> {
    let bytes = lower.as_bytes();
    let mut index = start + 1;
    if bytes.get(index) == Some(&b'/') {
        index += 1;
    }
    let name_start = index;
    while let Some(&byte) = bytes.get(index) {
        let is_name_byte = byte.is_ascii_alphanumeric() || byte == b'-' || byte == b':';
        if !is_name_byte {
            break;
        }
        index += 1;
    }
    if index == name_start {
        return None;
    }
    Some((lower[name_start..index].to_string(), index))
}

/// 返回结束当前标签的 `>` 之后的下标；没有 `>` 时返回 None。
fn tag_end(lower: &str, from: usize) -> Option<usize> {
    lower[from..].find('>').map(|end| from + end + 1)
}

/// 若存在，返回 `name` 对应闭合标签之后的下标。
///
/// 必须校验标签名边界：`</scripts` 不能被当作 `</script`。
fn find_closing(lower: &str, from: usize, name: &str) -> Option<usize> {
    let pattern = format!("</{name}");
    let mut search = from;
    while let Some(offset) = lower[search..].find(&pattern) {
        let index = search + offset;
        let after = index + pattern.len();
        match lower.as_bytes().get(after) {
            None => return None,
            Some(&byte) if byte == b'>' || byte == b'/' || byte.is_ascii_whitespace() => {
                let end = lower[after..].find('>')?;
                return Some(after + end + 1);
            }
            Some(_) => search = after,
        }
    }
    None
}

/// 把每个标签替换成一个空格，保留标签之间的文本。
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        out.push(' ');
        match rest[start..].find('>') {
            Some(end) => rest = &rest[start + end + 1..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// 只解码工具承诺理解的一小撮实体。
///
/// `&amp;` 最后解码，因此 `&amp;lt;` 这类编码实体得到的是字面量 `&lt;`，
/// 而不会被解码两次。
fn decode_entities(text: &str) -> String {
    let mut decoded = text.to_string();
    for (entity, replacement) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&nbsp;", " "),
        ("&mdash;", "—"),
        ("&ndash;", "–"),
    ] {
        decoded = decoded.replace(entity, replacement);
    }
    decoded.replace("&amp;", "&")
}

// 折叠所有空白为单个空格：HTML 排版用的空白对阅读理解没有意义。
fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 抓取 URL 并返回其文本的工具。
pub struct WebFetch;

#[async_trait::async_trait]
impl Tool for WebFetch {
    fn name(&self) -> &str {
        "web_fetch"
    }

    fn description(&self) -> &str {
        "Fetch a URL over HTTP or HTTPS and return its text. Only GET is sent, up to 5 redirects are followed, and the request does not pass through the workspace sandbox: any host this machine can reach can be read. HTML is reduced to visible text by dropping script/style/nav/header/footer/aside content, stripping tags, decoding common entities, and collapsing whitespace. The response body is capped at 512 KiB and the returned text at max_chars characters (default 20000), with truncated=true when either cap was hit. The result is a JSON object with url, status, content_type, text, and truncated; a failure is a JSON object with error set to bad_url, http_error, timeout, too_large, or unsupported_scheme."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "Absolute http or https URL to fetch."
                },
                "max_chars": {
                    "type": "integer",
                    "minimum": 1,
                    "default": DEFAULT_MAX_CHARS,
                    "description": "Maximum number of text characters to return. Defaults to 20000."
                }
            },
            "required": ["url"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutcome> {
        let raw_url = parse_url(&args)?;
        let max_chars = parse_max_chars(&args)?;

        let url = match Url::parse(&raw_url) {
            Ok(url) => url,
            Err(err) => {
                return Ok(error_result(
                    &raw_url,
                    "bad_url",
                    format!("not a valid URL: {err}"),
                ));
            }
        };
        match url.scheme() {
            "http" | "https" => {}
            other => {
                // 不支持的协议在建立连接之前就拒绝，避免 file:// 读到本地文件。
                return Ok(error_result(
                    &raw_url,
                    "unsupported_scheme",
                    format!(
                        "the {other} scheme is not supported; only http and https URLs are fetched"
                    ),
                ));
            }
        }
        if url.host_str().is_none_or(str::is_empty) {
            return Ok(error_result(&raw_url, "bad_url", "the URL has no host"));
        }

        let client = match client() {
            Ok(client) => client,
            Err(err) => {
                return Ok(error_result(
                    &raw_url,
                    "http_error",
                    format!("could not build the HTTP client: {err}"),
                ));
            }
        };
        let mut response = match client.get(url).send().await {
            Ok(response) => response,
            Err(err) => return Ok(request_error(&raw_url, &err)),
        };

        let status = response.status();
        let final_url = response.url().to_string();
        let content_type = content_type_of(&response);
        if !status.is_success() {
            return Ok(http_error_result(
                &final_url,
                status.as_u16(),
                &content_type,
                format!(
                    "the server answered with HTTP {} {}",
                    status.as_u16(),
                    status.canonical_reason().unwrap_or("unknown status")
                ),
            ));
        }
        if let Some(length) = response
            .content_length()
            .filter(|length| *length > MAX_DECLARED_BYTES)
        {
            // 先按声明长度快速拒绝，避免为超大文件真的开始下载。
            return Ok(error_result(
                &final_url,
                "too_large",
                format!(
                    "the server declared {length} bytes, above the {MAX_DECLARED_BYTES}-byte limit"
                ),
            ));
        }

        let mut body = Vec::new();
        let mut truncated = false;
        // 边读边计数：超过 MAX_BODY_BYTES 就截断并标记 truncated，不再继续读。
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let remaining = MAX_BODY_BYTES.saturating_sub(body.len());
                    if chunk.len() > remaining {
                        body.extend_from_slice(&chunk[..remaining]);
                        truncated = true;
                        break;
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(err) => return Ok(request_error(&final_url, &err)),
            }
        }

        let raw_text = String::from_utf8_lossy(&body);
        // HTML 走降级抽取，其余（text/plain、JSON 等）原样返回。
        let text = if is_html(&content_type) {
            extract_text(&raw_text)
        } else {
            raw_text.into_owned()
        };
        let (text, clipped) = clip_text(&text, max_chars);
        let truncated = truncated || clipped;

        Ok(ToolOutcome::ok(
            json!({
                "url": final_url,
                "status": status.as_u16(),
                "content_type": content_type,
                "text": text,
                "truncated": truncated,
            })
            .to_string(),
        ))
    }
}

// 测试用回环 TCP 服务器覆盖文本抽取、重定向、错误分类、大小上限与请求形状。
#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use drust_tools::{Registry, ToolContext, ToolError};
    use serde_json::{json, Value};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    use super::*;

    // 通过完整注册表调用，顺带验证工具名与注册路径。
    fn registry() -> Registry {
        let mut registry = Registry::new();
        crate::register_builtin(&mut registry).unwrap();
        registry
    }

    /// 在一个测试的生命周期内启动回环 HTTP 服务器。
    ///
    /// `handler` 收到原始请求文本、返回原始响应字节，让测试完全掌控状态行与响应头。
    async fn serve(
        handler: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static,
    ) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 4096];
                    loop {
                        match socket.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => {
                                request.extend_from_slice(&buffer[..read]);
                                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                                    break;
                                }
                            }
                        }
                    }
                    let request = String::from_utf8_lossy(&request);
                    let response = (*handler)(&request);
                    let _ = socket.write_all(&response).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), task)
    }

    // 拼一个带 Content-Length 与 Connection: close 的最小 HTTP 响应。
    fn response(status: &str, content_type: &str, body: &str) -> Vec<u8> {
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(body.as_bytes());
        bytes
    }

    // 拼一个 302 重定向响应。
    fn redirect(location: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes()
    }

    // 从请求行取路径，供 handler 按路径分流。
    fn path_of(request: &str) -> String {
        request.split_whitespace().nth(1).unwrap_or("/").to_string()
    }

    // 用临时 cwd 调用一次 web_fetch，返回原始结果。
    async fn fetch(args: Value) -> ToolOutcome {
        let dir = tempfile::tempdir().unwrap();
        registry()
            .call("web_fetch", args, &ToolContext::new(dir.path()))
            .await
            .unwrap()
    }

    // 把工具结果的 JSON 正文解析回来，便于按字段断言。
    fn payload(outcome: &ToolOutcome) -> Value {
        serde_json::from_str(&outcome.content).unwrap()
    }

    // HTML 的可见文本被保留，隐藏元素（脚本/样式/导航/页眉页脚）被丢弃。
    #[tokio::test]
    async fn fetches_html_and_extracts_visible_text() {
        let body = "<html><head><title>T</title><script>var leak = LEAK;</script><style>.hidden{}</style></head><body><header>TOP-HEADER</header><nav>SIDE-NAV</nav><main><h1>Hello &amp; welcome</h1><p>DeepRusting &mdash; fetch works.</p></main><footer>BOTTOM-FOOTER</footer><aside>ASIDE-NOTE</aside></body></html>";
        let (base, _server) =
            serve(move |_request| response("200 OK", "text/html; charset=utf-8", body)).await;

        let url = format!("{base}/page");
        let outcome = fetch(json!({ "url": url })).await;
        assert!(!outcome.is_error, "{}", outcome.content);
        let value = payload(&outcome);
        assert_eq!(value["status"], json!(200));
        assert_eq!(value["url"], json!(url));
        assert_eq!(value["truncated"], json!(false));
        assert!(value["content_type"]
            .as_str()
            .unwrap()
            .starts_with("text/html"));
        let text = value["text"].as_str().unwrap();
        assert!(text.contains("Hello & welcome"), "{text}");
        assert!(text.contains("DeepRusting — fetch works."), "{text}");
        for hidden in [
            "LEAK",
            "TOP-HEADER",
            "SIDE-NAV",
            "BOTTOM-FOOTER",
            "ASIDE-NOTE",
            "<h1>",
            "<script",
        ] {
            assert!(!text.contains(hidden), "{hidden:?} leaked into {text}");
        }
    }

    // 跟随重定向，返回的 url 是最终地址。
    #[tokio::test]
    async fn follows_redirects_to_the_final_url() {
        let (base, _server) = serve(|request| match path_of(request).as_str() {
            "/start" => redirect("/final"),
            "/final" => response("200 OK", "text/html", "<p>final destination</p>"),
            _ => response("404 Not Found", "text/plain", "missing"),
        })
        .await;

        let outcome = fetch(json!({ "url": format!("{base}/start") })).await;
        assert!(!outcome.is_error, "{}", outcome.content);
        let value = payload(&outcome);
        assert_eq!(value["status"], json!(200));
        assert_eq!(value["url"], json!(format!("{base}/final")));
        assert!(value["text"]
            .as_str()
            .unwrap()
            .contains("final destination"));
    }

    // 非 2xx 状态码映射为 http_error，并带上状态码。
    #[tokio::test]
    async fn http_error_status_is_reported() {
        let (base, _server) =
            serve(|_request| response("404 Not Found", "text/plain", "nope")).await;
        let outcome = fetch(json!({ "url": format!("{base}/missing") })).await;
        assert!(outcome.is_error, "{}", outcome.content);
        let value = payload(&outcome);
        assert_eq!(value["error"], json!("http_error"));
        assert_eq!(value["status"], json!(404));
        assert!(value["message"].as_str().unwrap().contains("404"));
    }

    // 响应体超过 512 KiB 时截断并置 truncated。
    #[tokio::test]
    async fn oversized_response_body_is_truncated() {
        let body = "a".repeat(600 * 1024);
        let (base, _server) = serve(move |_request| response("200 OK", "text/plain", &body)).await;
        let outcome = fetch(json!({ "url": format!("{base}/big"), "max_chars": 600_000 })).await;
        assert!(!outcome.is_error, "{}", outcome.content);
        let value = payload(&outcome);
        assert_eq!(value["truncated"], json!(true));
        assert_eq!(value["text"].as_str().unwrap().len(), MAX_BODY_BYTES);
    }

    // 声明长度超过 16 MiB 时直接 refused，不下载 body。
    #[tokio::test]
    async fn declared_oversized_body_is_refused() {
        let (base, _server) = serve(|_request| {
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 104857600\r\nConnection: close\r\n\r\n"
                .as_bytes()
                .to_vec()
        })
        .await;
        let outcome = fetch(json!({ "url": format!("{base}/huge") })).await;
        assert!(outcome.is_error, "{}", outcome.content);
        assert_eq!(payload(&outcome)["error"], json!("too_large"));
    }

    // 非 http/https 协议在连接前被拒绝。
    #[tokio::test]
    async fn unsupported_schemes_are_refused() {
        for url in ["file:///C:/Windows/win.ini", "ftp://example.com/file"] {
            let outcome = fetch(json!({ "url": url })).await;
            assert!(outcome.is_error, "{}", outcome.content);
            let value = payload(&outcome);
            assert_eq!(value["error"], json!("unsupported_scheme"));
            assert_eq!(value["url"], json!(url));
        }
    }

    // 参数形状错误：坏 URL 走 JSON 错误，缺 url 与坏 max_chars 走 InvalidArgs。
    #[tokio::test]
    async fn malformed_arguments_are_invalid_args_errors() {
        let outcome = fetch(json!({ "url": "not a url" })).await;
        assert!(outcome.is_error, "{}", outcome.content);
        assert_eq!(payload(&outcome)["error"], json!("bad_url"));

        let dir = tempfile::tempdir().unwrap();
        let error = registry()
            .call("web_fetch", json!({}), &ToolContext::new(dir.path()))
            .await
            .expect_err("url is required");
        assert!(matches!(error, ToolError::InvalidArgs(_)), "got {error:?}");

        let error = registry()
            .call(
                "web_fetch",
                json!({ "url": "http://127.0.0.1:1/", "max_chars": -1 }),
                &ToolContext::new(dir.path()),
            )
            .await
            .expect_err("max_chars must be a non-negative integer");
        assert!(matches!(error, ToolError::InvalidArgs(_)), "got {error:?}");
    }

    // 连接失败给出可读的 http_error 消息。
    #[tokio::test]
    async fn connection_failures_are_readable_errors() {
        let outcome = fetch(json!({ "url": "http://127.0.0.1:1/" })).await;
        assert!(outcome.is_error, "{}", outcome.content);
        let value = payload(&outcome);
        assert_eq!(value["error"], json!("http_error"));
        let message = value["message"].as_str().unwrap();
        assert!(message.contains("127.0.0.1"), "{message}");
    }

    // max_chars 超限裁剪文本并置 truncated。
    #[tokio::test]
    async fn max_chars_clips_the_text() {
        let (base, _server) =
            serve(|_request| response("200 OK", "text/plain", "abcdefghij")).await;
        let outcome = fetch(json!({ "url": format!("{base}/clip"), "max_chars": 4 })).await;
        assert!(!outcome.is_error, "{}", outcome.content);
        let value = payload(&outcome);
        assert_eq!(value["text"], json!("abcd"));
        assert_eq!(value["truncated"], json!(true));
    }

    // schema 声明 url 必填、对象封闭、max_chars 有下限与默认值。
    #[test]
    fn schema_describes_the_arguments() {
        let registry = registry();
        let spec = registry
            .specs()
            .into_iter()
            .find(|spec| spec.name == "web_fetch")
            .expect("web_fetch is registered");
        assert!(spec.description.contains("http"));
        assert_eq!(spec.schema["required"], json!(["url"]));
        assert_eq!(spec.schema["additionalProperties"], json!(false));
        assert_eq!(spec.schema["properties"]["url"]["type"], json!("string"));
        assert_eq!(
            spec.schema["properties"]["max_chars"]["type"],
            json!("integer")
        );
        assert_eq!(spec.schema["properties"]["max_chars"]["minimum"], json!(1));
        assert_eq!(
            spec.schema["properties"]["max_chars"]["default"],
            json!(DEFAULT_MAX_CHARS)
        );
    }

    // 只发 GET，并带上项目自己的 User-Agent。
    #[tokio::test]
    async fn sends_only_get_with_the_project_user_agent() {
        let (base, _server) = serve(|request| response("200 OK", "text/plain", request)).await;
        let outcome = fetch(json!({ "url": format!("{base}/probe") })).await;
        assert!(!outcome.is_error, "{}", outcome.content);
        let value = payload(&outcome);
        let request = value["text"].as_str().unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get "), "{request}");
        assert!(request.contains("/probe http/1.1"), "{request}");
        assert!(request.contains("user-agent: deeprusting/"), "{request}");
    }
}

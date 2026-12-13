//! `web_fetch`: read a web page as text.
//!
//! The tool sends a single GET request and returns a compact JSON document with
//! the final URL, the status, the content type, the extracted text, and a
//! truncation flag. Only `http` and `https` URLs are accepted; anything else is
//! refused before a connection is attempted. A request is not routed through the
//! workspace sandbox: the machine firewall is the only boundary.

use std::sync::OnceLock;
use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use reqwest::{Client, Url};
use serde_json::{json, Value};

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// Maximum time a whole request may take, redirects and body included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum number of redirects followed before the request fails.
const MAX_REDIRECTS: usize = 5;
/// Hard cap on bytes read from a response body; the excess is discarded.
const MAX_BODY_BYTES: usize = 512 * 1024;
/// A declared `Content-Length` above this is refused before the body arrives.
///
/// The body cap alone would still start downloading a declared multi-gigabyte
/// response, so an absurd declaration is reported as `too_large` instead.
const MAX_DECLARED_BYTES: u64 = 16 * 1024 * 1024;
/// Default number of text characters returned to the model.
const DEFAULT_MAX_CHARS: usize = 20_000;
/// User agent sent with every request.
const USER_AGENT: &str = concat!("DeepRusting/", env!("CARGO_PKG_VERSION"));
/// Tags whose contents are never visible text.
const HIDDEN_ELEMENTS: [&str; 6] = ["script", "style", "nav", "header", "footer", "aside"];

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(message.into())
}

/// The shared HTTP client, built once.
///
/// Building the client is fallible (TLS provider, resolver), so the failure is
/// kept as a readable string and returned to the model instead of panicking.
fn client() -> std::result::Result<&'static Client, String> {
    static CLIENT: OnceLock<std::result::Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
                .user_agent(USER_AGENT)
                // A small idle pool keeps sequential calls cheap without holding
                // many keep-alive connections open.
                .pool_max_idle_per_host(2)
                .build()
                .map_err(|err| err.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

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

fn content_type_of(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

fn is_html(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("text/html"))
}

fn clip_text(text: &str, max_chars: usize) -> (String, bool) {
    match text.char_indices().nth(max_chars) {
        Some((index, _)) => (text[..index].to_string(), true),
        None => (text.to_string(), false),
    }
}

/// Reduce HTML to readable text.
///
/// This is a deliberate approximation, not a parser: hidden elements are
/// dropped whole, tags become spaces, the common entities are decoded, and
/// whitespace is collapsed. Anything more would need an HTML parser dependency.
fn extract_text(html: &str) -> String {
    let visible = remove_hidden_elements(html);
    let stripped = strip_tags(&visible);
    let decoded = decode_entities(&stripped);
    normalize_whitespace(&decoded)
}

/// Drop comments and the contents of hidden elements.
///
/// The scan works on an ASCII-lowercased copy so byte offsets stay valid in the
/// original string for every byte (ASCII lowercasing never changes the length).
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

/// The lowercased tag name starting at the `<` at `start`, plus the index just
/// after it. `None` when the `<` does not begin a plausible tag.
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

/// The index just past the `>` closing the tag whose name ends at `from`.
fn tag_end(lower: &str, from: usize) -> Option<usize> {
    lower[from..].find('>').map(|end| from + end + 1)
}

/// The index just past the closing tag for `name`, if one exists.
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

/// Replace every tag with a space, keeping the text between tags.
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

/// Decode the small set of entities the tool promises to understand.
///
/// `&amp;` is decoded last so an encoded entity such as `&amp;lt;` comes out as
/// the literal text `&lt;` instead of being decoded twice.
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

fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Fetch a URL and return its text.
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use drust_tools::{Registry, ToolContext, ToolError};
    use serde_json::{json, Value};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    use super::*;

    fn registry() -> Registry {
        let mut registry = Registry::new();
        crate::register_builtin(&mut registry).unwrap();
        registry
    }

    /// Start a loopback HTTP server for the duration of one test.
    ///
    /// `handler` receives the raw request text and returns the raw response
    /// bytes, which keeps the test in control of status lines and headers.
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

    fn response(status: &str, content_type: &str, body: &str) -> Vec<u8> {
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(body.as_bytes());
        bytes
    }

    fn redirect(location: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes()
    }

    fn path_of(request: &str) -> String {
        request.split_whitespace().nth(1).unwrap_or("/").to_string()
    }

    async fn fetch(args: Value) -> ToolOutcome {
        let dir = tempfile::tempdir().unwrap();
        registry()
            .call("web_fetch", args, &ToolContext::new(dir.path()))
            .await
            .unwrap()
    }

    fn payload(outcome: &ToolOutcome) -> Value {
        serde_json::from_str(&outcome.content).unwrap()
    }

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

    #[tokio::test]
    async fn connection_failures_are_readable_errors() {
        let outcome = fetch(json!({ "url": "http://127.0.0.1:1/" })).await;
        assert!(outcome.is_error, "{}", outcome.content);
        let value = payload(&outcome);
        assert_eq!(value["error"], json!("http_error"));
        let message = value["message"].as_str().unwrap();
        assert!(message.contains("127.0.0.1"), "{message}");
    }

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

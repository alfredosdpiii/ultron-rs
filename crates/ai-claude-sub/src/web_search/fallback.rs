//! DuckDuckGo HTML search fallback and built-in HTTP page fetcher.

use std::sync::LazyLock;
use std::time::Duration;
use ultron_http::{Client, Method, Request};
use ultron_json::stringify_pretty;
use ultron_regex::Regex;

const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_FETCH_BYTES: usize = 50 * 1024;
const MAX_FETCH_LINES: usize = 2000;

fn compile_re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|_| unreachable!())
}

static DDG_TITLE_RE: LazyLock<Regex> = LazyLock::new(|| {
    compile_re(r#"(?is)<a[^>]+class="result__a"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#)
});
static DDG_SNIPPET_RE: LazyLock<Regex> =
    LazyLock::new(|| compile_re(r#"(?is)<a[^>]+class="result__snippet"[^>]*>(.*?)</a>"#));
static SCRIPT_RE: LazyLock<Regex> =
    LazyLock::new(|| compile_re(r"(?is)<script[^>]*>.*?</script>"));
static STYLE_RE: LazyLock<Regex> =
    LazyLock::new(|| compile_re(r"(?is)<style[^>]*>.*?</style>"));
static TAG_RE: LazyLock<Regex> = LazyLock::new(|| compile_re(r"<[^>]+>"));
static WS_RE: LazyLock<Regex> = LazyLock::new(|| compile_re(r"[ \t\r\n]+"));

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else if byte == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[index + 1..index + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            index += 3;
            continue;
        }
        out.push(if bytes[index] == b'+' {
            b' '
        } else {
            bytes[index]
        });
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn unescape_html(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

fn extract_ddg_url(raw: &str) -> String {
    if let Some(idx) = raw.find("uddg=") {
        let rest = &raw[idx + 5..];
        let encoded = rest.split('&').next().unwrap_or(rest);
        return percent_decode(encoded);
    }
    if raw.starts_with("//") {
        return format!("https:{raw}");
    }
    unescape_html(raw)
}

fn clean_html_fragment(raw: &str) -> String {
    unescape_html(&TAG_RE.replace_all(raw, ""))
        .trim()
        .to_string()
}

fn collect_ddg_titles(html: &str, max_results: usize) -> Vec<(String, String)> {
    DDG_TITLE_RE
        .captures_iter(html)
        .take(max_results)
        .filter_map(|cap| {
            let href = cap.get(1)?.as_str();
            let raw_title = cap.get(2)?.as_str();
            Some((clean_html_fragment(raw_title), extract_ddg_url(href)))
        })
        .collect()
}

pub(super) fn parse_ddg_html(html: &str, query: &str, max_results: usize) -> String {
    let titles = collect_ddg_titles(html, max_results);
    if titles.is_empty() {
        return format!("No results found for \"{query}\".");
    }

    let snippets: Vec<String> = DDG_SNIPPET_RE
        .captures_iter(html)
        .take(max_results)
        .filter_map(|cap| Some(clean_html_fragment(cap.get(1)?.as_str())))
        .collect();

    titles
        .into_iter()
        .enumerate()
        .map(|(index, (title, url))| {
            match snippets.get(index).filter(|val| !val.is_empty()) {
                Some(snippet) => format!("{}. **{title}**\n   {url}\n   {snippet}", index + 1),
                None => format!("{}. **{title}**\n   {url}", index + 1),
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(super) async fn ddg_search(query: &str, max_results: usize) -> Result<String, String> {
    let url = format!(
        "https://html.duckduckgo.com/html/?q={}",
        percent_encode(query)
    );
    let query_owned = query.to_string();

    ultron_async::spawn_blocking(move || {
        let client = Client::new()
            .map(|inner| inner.with_timeout(FETCH_TIMEOUT))
            .map_err(|err| format!("HTTP client error: {err}"))?;
        let mut request = Request::build(Method::Get, &url, Vec::new())
            .map_err(|err| format!("DuckDuckGo request build failed: {err}"))?;
        request.headers.remove("User-Agent");
        request
            .headers
            .append("User-Agent", "Mozilla/5.0 (compatible; UltronSearch/1.0)");

        let response = client
            .send(&request)
            .map_err(|err| format!("DuckDuckGo request failed: {err}"))?;
        if !response.status.is_success() {
            return Err(format!("DuckDuckGo {}", response.status.0));
        }
        let html = String::from_utf8_lossy(&response.body).into_owned();
        Ok(parse_ddg_html(&html, &query_owned, max_results))
    })
    .await
    .ok_or_else(|| "DuckDuckGo search worker failed unexpectedly".to_string())?
}

pub(super) fn strip_html(html: &str) -> String {
    let no_script = SCRIPT_RE.replace_all(html, " ");
    let no_style = STYLE_RE.replace_all(&no_script, " ");
    let no_tags = TAG_RE.replace_all(&no_style, " ");
    let unescaped = unescape_html(&no_tags);
    WS_RE.replace_all(&unescaped, " ").trim().to_string()
}

pub(super) fn truncate_fetch(text: &str) -> (String, bool) {
    let mut out = String::new();
    let mut truncated = false;
    for (lines, line) in text.lines().enumerate() {
        if lines >= MAX_FETCH_LINES || out.len() + line.len() + 1 > MAX_FETCH_BYTES {
            truncated = true;
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }

    if out.is_empty() && !text.is_empty() {
        let mut end = MAX_FETCH_BYTES.min(text.len());
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&text[..end]);
        truncated = end < text.len();
    }
    if truncated {
        out.push_str("\n\n[Truncated]");
    }
    (out, truncated)
}

pub(super) async fn http_fetch(url: &str) -> Result<(String, bool), String> {
    let url_owned = url.to_string();
    ultron_async::spawn_blocking(move || {
        let client = Client::new()
            .map(|inner| inner.with_timeout(FETCH_TIMEOUT))
            .map_err(|err| format!("HTTP client error: {err}"))?;
        let mut request = Request::build(Method::Get, &url_owned, Vec::new())
            .map_err(|err| format!("HTTP fetch request build failed: {err}"))?;
        request.headers.remove("User-Agent");
        request
            .headers
            .append("User-Agent", "Mozilla/5.0 (compatible; UltronSearch/1.0)");
        request.headers.remove("Accept");
        request
            .headers
            .append("Accept", "text/html,text/plain,application/json");

        let response = client
            .send(&request)
            .map_err(|err| format!("HTTP fetch failed: {err}"))?;
        if !response.status.is_success() {
            return Err(format!("Fetch {}", response.status.0));
        }

        let content_type = response
            .headers
            .get("content-type")
            .unwrap_or("")
            .to_ascii_lowercase();
        let body = String::from_utf8_lossy(&response.body).into_owned();
        let cleaned = if content_type.contains("application/json") {
            ultron_json::parse(&body)
                .ok()
                .map(|val| stringify_pretty(&val))
                .unwrap_or(body)
        } else if content_type.contains("text/html") {
            strip_html(&body)
        } else {
            body
        };
        Ok(truncate_fetch(&cleaned))
    })
    .await
    .ok_or_else(|| "HTTP fetch worker failed unexpectedly".to_string())?
}

#[cfg(test)]
mod tests {
    use super::super::http_providers as providers;
    use super::super::{SearchMode, capability_for};
    use super::*;
    use crate::json_ext::json_obj;
    use ultron_json::JsonValue;

    #[test]
    fn parses_ddg_html_and_decodes_uddg() {
        let html = concat!(
            r#"<a class="result__a" href="//duckduckgo.com/l/?uddg="#,
            r#"https%3A%2F%2Frust-lang.org%2F&rut=1">Rust <b>Lang</b></a>"#,
            r#"<a class="result__snippet">Systems &amp; safe concurrency</a>"#,
        );
        let out = parse_ddg_html(html, "rust", 5);
        assert!(out.contains("1. **Rust Lang**"), "{out}");
        assert!(out.contains("https://rust-lang.org/"), "{out}");
        assert!(out.contains("Systems & safe concurrency"), "{out}");
    }

    #[test]
    fn strips_html_and_truncates() {
        let raw = concat!(
            "<html><style>body{}</style>",
            "<script>x()</script><p>Hello &amp; world</p></html>",
        );
        assert_eq!(strip_html(raw), "Hello & world");
        let big = "a".repeat(MAX_FETCH_BYTES + 100);
        let (cut, truncated) = truncate_fetch(&big);
        assert!(truncated);
        assert!(cut.ends_with("[Truncated]"));
    }

    #[test]
    fn formats_provider_payloads() {
        let search_result = json_obj([
            ("type", JsonValue::from("web_search_result")),
            ("title", JsonValue::from("Docs")),
            ("url", JsonValue::from("https://example.com")),
        ]);
        let tool_block = json_obj([
            ("type", JsonValue::from("web_search_tool_result")),
            ("content", JsonValue::Array(vec![search_result])),
        ]);

        let text_block = json_obj([
            ("type", JsonValue::from("text")),
            ("text", JsonValue::from("Answer")),
        ]);
        let anthropic = json_obj([("content", JsonValue::Array(vec![text_block, tool_block]))]);
        let anthropic_out = providers::format_anthropic_response(&anthropic, 5);
        assert!(
            anthropic_out.contains("Answer")
                && anthropic_out.contains("[Docs](https://example.com)")
        );

        let citation = json_obj([
            ("type", JsonValue::from("url_citation")),
            ("title", JsonValue::from("Spec")),
            ("url", JsonValue::from("https://spec.test")),
        ]);
        let content_item = json_obj([
            ("text", JsonValue::from("Found it")),
            ("annotations", JsonValue::Array(vec![citation])),
        ]);
        let msg_item = json_obj([
            ("type", JsonValue::from("message")),
            ("content", JsonValue::Array(vec![content_item])),
        ]);
        let openai = json_obj([("output", JsonValue::Array(vec![msg_item]))]);
        let openai_out = providers::format_openai_responses(&openai, 5);
        assert!(openai_out.contains("Found it") && openai_out.contains("[Spec](https://spec.test)"));

        let sse = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi \"}\n\
                   data: {\"type\":\"response.output_text.delta\",\"delta\":\"there\"}\n\
                   data: [DONE]\n";
        assert_eq!(providers::parse_codex_sse(sse, 5), "Hi there");

        let chunk = json_obj([(
            "web",
            json_obj([
                ("title", JsonValue::from("G")),
                ("uri", JsonValue::from("https://g.test")),
            ]),
        )]);
        let part = json_obj([("text", JsonValue::from("Gemini says"))]);
        let candidate = json_obj([
            ("content", json_obj([("parts", JsonValue::Array(vec![part]))])),
            (
                "groundingMetadata",
                json_obj([("groundingChunks", JsonValue::Array(vec![chunk]))]),
            ),
        ]);
        let google = json_obj([("candidates", JsonValue::Array(vec![candidate]))]);
        assert!(providers::format_google_response(&google, 5).contains("[G](https://g.test)"));

        let inner = JsonValue::Array(vec![json_obj([
            ("title", JsonValue::from("Z")),
            ("link", JsonValue::from("https://z.test")),
            ("content", JsonValue::from("ok")),
        ])])
        .to_string();
        let zai_content = json_obj([("text", JsonValue::from(inner))]);
        let zai_payload = json_obj([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(2u64)),
            ("result", json_obj([("content", JsonValue::Array(vec![zai_content]))])),
        ]);
        let zai = format!("data: {zai_payload}\n");
        assert!(
            providers::parse_zai_mcp_body(&zai, 5)
                .expect("zai")
                .contains("https://z.test")
        );

        assert!(capability_for("claude-subscription").expect("cap").native_fetch);
        assert!(capability_for("openai-codex").expect("cap").native_search);
        assert!(capability_for("antigravity").expect("cap").native_search);
        assert_eq!(SearchMode::parse("native"), Some(SearchMode::Native));
    }
}

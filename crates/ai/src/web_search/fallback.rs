//! DuckDuckGo HTML search fallback and built-in HTTP page fetcher.

use regex::Regex;
use std::sync::LazyLock;
use std::time::Duration;

const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_FETCH_BYTES: usize = 50 * 1024;
const MAX_FETCH_LINES: usize = 2000;

fn compile_re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|_| unreachable!())
}

static DDG_TITLE_RE: LazyLock<Regex> =
    LazyLock::new(|| compile_re(r#"(?is)<a[^>]+class="result__a"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#));
static DDG_SNIPPET_RE: LazyLock<Regex> =
    LazyLock::new(|| compile_re(r#"(?is)<a[^>]+class="result__snippet"[^>]*>(.*?)</a>"#));
static SCRIPT_RE: LazyLock<Regex> = LazyLock::new(|| compile_re(r"(?is)<script[^>]*>.*?</script>"));
static STYLE_RE: LazyLock<Regex> = LazyLock::new(|| compile_re(r"(?is)<style[^>]*>.*?</style>"));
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
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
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

pub(super) fn parse_ddg_html(html: &str, query: &str, max_results: usize) -> String {
    let titles: Vec<(String, String)> = DDG_TITLE_RE
        .captures_iter(html)
        .take(max_results)
        .map(|cap| {
            let url = extract_ddg_url(&cap[1]);
            let title = unescape_html(&TAG_RE.replace_all(&cap[2], "")).trim().to_string();
            (title, url)
        })
        .collect();
    let snippets: Vec<String> = DDG_SNIPPET_RE
        .captures_iter(html)
        .take(max_results)
        .map(|cap| unescape_html(&TAG_RE.replace_all(&cap[1], "")).trim().to_string())
        .collect();

    if titles.is_empty() {
        return format!("No results found for \"{query}\".");
    }
    titles
        .into_iter()
        .enumerate()
        .map(|(i, (title, url))| match snippets.get(i).filter(|s| !s.is_empty()) {
            Some(snippet) => format!("{}. **{title}**\n   {url}\n   {snippet}", i + 1),
            None => format!("{}. **{title}**\n   {url}", i + 1),
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(super) async fn ddg_search(query: &str, max_results: usize) -> Result<String, String> {
    let url = format!("https://html.duckduckgo.com/html/?q={}", percent_encode(query));
    let client = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .user_agent("Mozilla/5.0 (compatible; UltronSearch/1.0)")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let res = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("DuckDuckGo request failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("DuckDuckGo {}", res.status()));
    }
    let html = res.text().await.map_err(|e| format!("DuckDuckGo read failed: {e}"))?;
    Ok(parse_ddg_html(&html, query, max_results))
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
    let client = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .user_agent("Mozilla/5.0 (compatible; UltronSearch/1.0)")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let res = client
        .get(url)
        .header("Accept", "text/html,text/plain,application/json")
        .send()
        .await
        .map_err(|e| format!("HTTP fetch failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("Fetch {}", res.status()));
    }
    let content_type = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let body = res.text().await.map_err(|e| format!("HTTP read failed: {e}"))?;
    let cleaned = if content_type.contains("application/json") {
        serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or(body)
    } else if content_type.contains("text/html") {
        strip_html(&body)
    } else {
        body
    };
    Ok(truncate_fetch(&cleaned))
}

#[cfg(test)]
mod tests {
    use super::super::http_providers as p;
    use super::super::{SearchMode, capability_for};
    use super::*;
    use serde_json::json;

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
        let anthropic = json!({
            "content": [
                {"type": "text", "text": "Answer"},
                {"type": "web_search_tool_result", "content": [
                    {"type": "web_search_result", "title": "Docs", "url": "https://example.com"}
                ]}
            ]
        });
        let a_out = p::format_anthropic_response(&anthropic, 5);
        assert!(a_out.contains("Answer") && a_out.contains("[Docs](https://example.com)"));

        let openai = json!({
            "output": [{
                "type": "message",
                "content": [{
                    "text": "Found it",
                    "annotations": [{"type": "url_citation", "title": "Spec", "url": "https://spec.test"}]
                }]
            }]
        });
        let o_out = p::format_openai_responses(&openai, 5);
        assert!(o_out.contains("Found it") && o_out.contains("[Spec](https://spec.test)"));

        let sse = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi \"}\n\
                   data: {\"type\":\"response.output_text.delta\",\"delta\":\"there\"}\n\
                   data: [DONE]\n";
        assert_eq!(p::parse_codex_sse(sse, 5), "Hi there");

        let chunk = json!({"web": {"title": "G", "uri": "https://g.test"}});
        let google = json!({
            "candidates": [{
                "content": {"parts": [{"text": "Gemini says"}]},
                "groundingMetadata": {"groundingChunks": [chunk]}
            }]
        });
        assert!(p::format_google_response(&google, 5).contains("[G](https://g.test)"));

        let inner = json!([{"title": "Z", "link": "https://z.test", "content": "ok"}]).to_string();
        let zai = format!(
            "data: {}\n",
            json!({"jsonrpc": "2.0", "id": 2, "result": {"content": [{"text": inner}]}})
        );
        assert!(p::parse_zai_mcp_body(&zai, 5).unwrap().contains("https://z.test"));

        assert!(capability_for("claude-subscription").unwrap().native_fetch);
        assert!(capability_for("openai-codex").unwrap().native_search);
        assert!(capability_for("antigravity").unwrap().native_search);
        assert_eq!(SearchMode::parse("native"), Some(SearchMode::Native));
    }
}

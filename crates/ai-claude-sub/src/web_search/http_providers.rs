//! HTTP-backed native search providers: OpenAI Codex, Anthropic, OpenAI, xAI, Google Gemini,
//! and ZAI MCP.

use super::SearchTarget;
use crate::json_ext::json_obj;
use std::time::Duration;
use ultron_http::{Client, Method, Request};
use ultron_json::{JsonMap, JsonValue, stringify_exact};

const HTTP_TIMEOUT: Duration = Duration::from_secs(45);
const ZAI_MCP_URL: &str = "https://api.z.ai/api/mcp/web_search_prime/mcp";
const DEFAULT_CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api";
const JWT_CLAIM_PATH: &str = "https://api.openai.com/auth";

fn http_client() -> Result<Client, String> {
    Client::new()
        .map(|client| client.with_timeout(HTTP_TIMEOUT))
        .map_err(|err| format!("HTTP client error: {err}"))
}

fn require_key<'a>(target: &'a SearchTarget, provider: &str) -> Result<&'a str, String> {
    target
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| format!("No API key or OAuth token available for provider '{provider}'"))
}

struct PostSpec {
    url: String,
    headers: Vec<(String, String)>,
    body: String,
    label: &'static str,
}

async fn send_json_post(spec: PostSpec) -> Result<(String, ultron_http::HeaderMap), String> {
    ultron_async::spawn_blocking(move || {
        let client = http_client()?;
        let mut request = Request::build(Method::Post, &spec.url, spec.body.into_bytes())
            .map_err(|err| format!("{} request build failed: {err}", spec.label))?;
        request.headers.remove("User-Agent");
        request.headers.append("User-Agent", "ultron-web-search/1.0");
        request.headers.remove("Content-Type");
        request.headers.append("Content-Type", "application/json");
        for (name, value) in &spec.headers {
            request.headers.remove(name);
            request.headers.append(name, value);
        }

        let response = client
            .send(&request)
            .map_err(|err| format!("{} search failed: {err}", spec.label))?;
        let text = String::from_utf8_lossy(&response.body).into_owned();
        if !response.status.is_success() {
            let preview: String = text.chars().take(200).collect();
            return Err(format!("{} {}: {preview}", spec.label, response.status.0));
        }
        Ok((text, response.headers))
    })
    .await
    .ok_or_else(|| "HTTP search worker failed unexpectedly".to_string())?
}

fn extract_account_id(token: &str) -> Result<String, String> {
    let fail = || "Failed to extract accountId from token".to_string();
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(fail());
    }
    let decoded = jsrt::base64::atob(parts[1]).ok_or_else(fail)?;
    let latin1: String = decoded.into_iter().map(char::from).collect();
    let payload = jsrt::json_parse::parse_json(&latin1).map_err(|_| fail())?;
    let claim = payload
        .get(JWT_CLAIM_PATH)
        .and_then(|val| val.get("chatgpt_account_id"));
    match claim {
        Some(JsonValue::String(id)) if !id.is_empty() => Ok(id.clone()),
        Some(value) if jsrt::value::truthy(Some(value)) => Ok(jsrt::value::string(Some(value))),
        _ => Err(fail()),
    }
}

fn resolve_codex_url(base_url: &str) -> String {
    let raw = if jsrt::string::trim(base_url).is_empty() {
        DEFAULT_CODEX_BASE_URL
    } else {
        base_url
    };
    let normalized = raw.trim_end_matches('/');
    if normalized.ends_with("/codex/responses") {
        normalized.to_string()
    } else if normalized.ends_with("/codex") {
        format!("{normalized}/responses")
    } else {
        format!("{normalized}/codex/responses")
    }
}

pub(super) async fn codex_search(
    query: &str,
    target: &SearchTarget,
    max_results: usize,
) -> Result<String, String> {
    let token = require_key(target, "openai-codex")?;
    let account_id = extract_account_id(token)?;
    let url = resolve_codex_url(target.base_url.as_deref().unwrap_or(""));
    let model = if target.model.trim().is_empty() {
        "gpt-5.1-codex"
    } else {
        target.model.trim()
    };

    let body = json_obj([
        ("model", JsonValue::from(model)),
        (
            "instructions",
            JsonValue::from(
                "Search the web and return concise results with titles, URLs, and key snippets.",
            ),
        ),
        (
            "input",
            JsonValue::Array(vec![json_obj([
                ("role", JsonValue::from("user")),
                (
                    "content",
                    JsonValue::Array(vec![json_obj([
                        ("type", JsonValue::from("input_text")),
                        ("text", JsonValue::from(query)),
                    ])]),
                ),
            ])]),
        ),
        (
            "tools",
            JsonValue::Array(vec![json_obj([("type", JsonValue::from("web_search"))])]),
        ),
        ("store", JsonValue::Bool(false)),
        ("stream", JsonValue::Bool(true)),
    ]);

    let (raw, _) = send_json_post(PostSpec {
        url,
        headers: vec![
            ("Authorization".into(), format!("Bearer {token}")),
            ("chatgpt-account-id".into(), account_id),
            ("OpenAI-Beta".into(), "responses=experimental".into()),
            ("Accept".into(), "text/event-stream".into()),
        ],
        body: stringify_exact(&body),
        label: "Codex",
    })
    .await?;
    Ok(parse_codex_sse(&raw, max_results))
}

pub(super) fn parse_codex_sse(raw: &str, max_results: usize) -> String {
    let mut streamed = String::new();
    let mut completed: Option<JsonValue> = None;
    for line in raw.lines() {
        let Some(payload) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(event) = ultron_json::parse(payload) else {
            continue;
        };
        match event.get("type").and_then(JsonValue::as_str) {
            Some("response.output_text.delta") => {
                if let Some(delta) = event.get("delta").and_then(JsonValue::as_str) {
                    streamed.push_str(delta);
                }
            }
            Some("response.completed" | "response.done") => {
                completed = event.get("response").cloned();
            }
            _ => {}
        }
    }

    if let Some(resp) = completed {
        let formatted = format_openai_responses(&resp, max_results);
        if formatted != "No results found." {
            return formatted;
        }
    }
    if streamed.trim().is_empty() {
        "No results found.".into()
    } else {
        streamed.trim().to_string()
    }
}

pub(super) async fn anthropic_search(
    query: &str,
    target: &SearchTarget,
    max_results: usize,
) -> Result<String, String> {
    let api_key = require_key(target, "anthropic")?;
    let base = target
        .base_url
        .as_deref()
        .filter(|val| !val.trim().is_empty())
        .unwrap_or("https://api.anthropic.com");
    let url = format!("{}/v1/messages", base.trim_end_matches('/'));
    let model = if target.model.trim().is_empty() {
        "claude-sonnet-4-5"
    } else {
        target.model.trim()
    };

    let body = json_obj([
        ("model", JsonValue::from(model)),
        ("max_tokens", JsonValue::from(4096u64)),
        (
            "messages",
            JsonValue::Array(vec![json_obj([
                ("role", JsonValue::from("user")),
                ("content", JsonValue::from(query)),
            ])]),
        ),
        (
            "tools",
            JsonValue::Array(vec![json_obj([
                ("type", JsonValue::from("web_search_20250305")),
                ("name", JsonValue::from("web_search")),
            ])]),
        ),
    ]);

    let (raw, _) = send_json_post(PostSpec {
        url,
        headers: vec![
            ("x-api-key".into(), api_key.into()),
            ("anthropic-version".into(), "2023-06-01".into()),
        ],
        body: stringify_exact(&body),
        label: "Anthropic",
    })
    .await?;
    let data = ultron_json::parse(&raw).map_err(|err| format!("Anthropic JSON error: {err}"))?;
    Ok(format_anthropic_response(&data, max_results))
}

fn push_typed_sources(
    items: Option<&Vec<JsonValue>>,
    kind: &str,
    sources: &mut Vec<(String, String)>,
) {
    for item in items.into_iter().flatten() {
        if item.get("type").and_then(JsonValue::as_str) != Some(kind) {
            continue;
        }
        if let Some(url) = item.get("url").and_then(JsonValue::as_str) {
            let title = item
                .get("title")
                .and_then(JsonValue::as_str)
                .unwrap_or(url);
            sources.push((title.to_string(), url.to_string()));
        }
    }
}

fn collect_anthropic_block(
    block: &JsonValue,
    parts: &mut Vec<String>,
    sources: &mut Vec<(String, String)>,
) {
    match block.get("type").and_then(JsonValue::as_str) {
        Some("text") => {
            if let Some(text) = block.get("text").and_then(JsonValue::as_str) {
                parts.push(text.to_string());
            }
            let citations = block.get("citations").and_then(JsonValue::as_array);
            push_typed_sources(citations, "web_search_result_location", sources);
        }
        Some("web_search_tool_result") => {
            let content = block.get("content").and_then(JsonValue::as_array);
            push_typed_sources(content, "web_search_result", sources);
        }
        _ => {}
    }
}

pub(super) fn format_anthropic_response(data: &JsonValue, max_results: usize) -> String {
    let mut parts = Vec::new();
    let mut sources = Vec::new();
    for block in data
        .get("content")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
    {
        collect_anthropic_block(block, &mut parts, &mut sources);
    }
    append_sources(&mut parts, &sources, max_results);
    join_or_empty(parts)
}

pub(super) async fn openai_responses_search(
    query: &str,
    target: &SearchTarget,
    max_results: usize,
) -> Result<String, String> {
    let api_key = require_key(target, &target.provider)?;
    let url = target
        .base_url
        .as_deref()
        .filter(|val| !val.trim().is_empty())
        .map_or_else(
            || "https://api.openai.com/v1/responses".to_string(),
            |base| format!("{}/responses", base.trim_end_matches('/')),
        );
    let model = if target.model.trim().is_empty() {
        "gpt-4o-mini"
    } else {
        target.model.trim()
    };

    let body = json_obj([
        ("model", JsonValue::from(model)),
        (
            "tools",
            JsonValue::Array(vec![json_obj([("type", JsonValue::from("web_search"))])]),
        ),
        ("input", JsonValue::from(query)),
    ]);

    let (raw, _) = send_json_post(PostSpec {
        url,
        headers: vec![("Authorization".into(), format!("Bearer {api_key}"))],
        body: stringify_exact(&body),
        label: "OpenAI",
    })
    .await?;
    let data = ultron_json::parse(&raw).map_err(|err| format!("OpenAI JSON error: {err}"))?;
    Ok(format_openai_responses(&data, max_results))
}

fn collect_openai_content(
    content: &JsonValue,
    parts: &mut Vec<String>,
    sources: &mut Vec<(String, String)>,
) {
    if let Some(text) = content.get("text").and_then(JsonValue::as_str) {
        parts.push(text.to_string());
    }
    let annotations = content.get("annotations").and_then(JsonValue::as_array);
    push_typed_sources(annotations, "url_citation", sources);
}

pub(super) fn format_openai_responses(data: &JsonValue, max_results: usize) -> String {
    let mut parts = Vec::new();
    let mut sources = Vec::new();
    let contents = data
        .get("output")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("type").and_then(JsonValue::as_str) == Some("message"))
        .filter_map(|item| item.get("content").and_then(JsonValue::as_array))
        .flatten();
    for content in contents {
        collect_openai_content(content, &mut parts, &mut sources);
    }
    append_sources(&mut parts, &sources, max_results);
    join_or_empty(parts)
}

pub(super) async fn xai_search(
    query: &str,
    target: &SearchTarget,
    max_results: usize,
) -> Result<String, String> {
    let api_key = require_key(target, "xai")?;
    let model = if target.model.trim().is_empty() {
        "grok-3-mini"
    } else {
        target.model.trim()
    };
    let body = json_obj([
        ("model", JsonValue::from(model)),
        (
            "tools",
            JsonValue::Array(vec![json_obj([("type", JsonValue::from("web_search"))])]),
        ),
        ("input", JsonValue::from(query)),
    ]);

    let (raw, _) = send_json_post(PostSpec {
        url: "https://api.x.ai/v1/responses".into(),
        headers: vec![("Authorization".into(), format!("Bearer {api_key}"))],
        body: stringify_exact(&body),
        label: "xAI",
    })
    .await?;
    let data = ultron_json::parse(&raw).map_err(|err| format!("xAI JSON error: {err}"))?;
    let mut text = format_openai_responses(&data, max_results);
    if let Some(citations) = data.get("citations").and_then(JsonValue::as_array)
        && !citations.is_empty()
        && !text.contains("## Sources:")
    {
        let mut lines = vec![text, "\n## Sources:".into()];
        for citation in citations.iter().take(max_results) {
            if let Some(url) = citation.as_str() {
                lines.push(format!("- {url}"));
            }
        }
        text = lines.join("\n");
    }
    Ok(text)
}

pub(super) async fn google_search(
    query: &str,
    target: &SearchTarget,
    max_results: usize,
) -> Result<String, String> {
    let api_key = require_key(target, "google")?;
    let model = if target.model.trim().is_empty() {
        "gemini-2.5-flash"
    } else {
        target.model.trim()
    };
    let base = "https://generativelanguage.googleapis.com/v1beta/models";
    let url = format!("{base}/{model}:generateContent?key={api_key}");
    let body = json_obj([
        (
            "contents",
            JsonValue::Array(vec![json_obj([(
                "parts",
                JsonValue::Array(vec![json_obj([("text", JsonValue::from(query))])]),
            )])]),
        ),
        (
            "tools",
            JsonValue::Array(vec![json_obj([(
                "google_search",
                JsonValue::Object(JsonMap::new()),
            )])]),
        ),
    ]);

    let (raw, _) = send_json_post(PostSpec {
        url,
        headers: Vec::new(),
        body: stringify_exact(&body),
        label: "Google",
    })
    .await?;
    let data = ultron_json::parse(&raw).map_err(|err| format!("Google JSON error: {err}"))?;
    Ok(format_google_response(&data, max_results))
}

pub(super) fn format_google_response(data: &JsonValue, max_results: usize) -> String {
    let mut parts = Vec::new();
    let mut sources = Vec::new();
    let candidate = data
        .get("candidates")
        .and_then(|val| val.get_index(0))
        .unwrap_or(&JsonValue::Null);
    if let Some(text) = candidate
        .get("content")
        .and_then(|val| val.get("parts"))
        .and_then(|val| val.get_index(0))
        .and_then(|val| val.get("text"))
        .and_then(JsonValue::as_str)
    {
        parts.push(text.to_string());
    }

    let chunks = candidate
        .get("groundingMetadata")
        .and_then(|val| val.get("groundingChunks"))
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten();
    for chunk in chunks {
        if let Some(web) = chunk.get("web")
            && let Some(uri) = web.get("uri").and_then(JsonValue::as_str)
        {
            let title = web
                .get("title")
                .and_then(JsonValue::as_str)
                .unwrap_or(uri);
            sources.push((title.to_string(), uri.to_string()));
        }
    }
    append_sources(&mut parts, &sources, max_results);
    join_or_empty(parts)
}

pub(super) async fn zai_search(
    query: &str,
    target: &SearchTarget,
    max_results: usize,
) -> Result<String, String> {
    let api_key = require_key(target, "zai")?;
    let init_body = json_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::from(1u64)),
        ("method", JsonValue::from("initialize")),
        (
            "params",
            json_obj([
                ("protocolVersion", JsonValue::from("2025-03-26")),
                ("capabilities", JsonValue::Object(JsonMap::new())),
                (
                    "clientInfo",
                    json_obj([
                        ("name", JsonValue::from("ultron-web-search")),
                        ("version", JsonValue::from("1.0.0")),
                    ]),
                ),
            ]),
        ),
    ]);

    let (_, init_headers) = send_json_post(PostSpec {
        url: ZAI_MCP_URL.into(),
        headers: vec![
            ("Authorization".into(), format!("Bearer {api_key}")),
            ("Accept".into(), "application/json, text/event-stream".into()),
        ],
        body: stringify_exact(&init_body),
        label: "ZAI MCP init",
    })
    .await?;

    let session_id = init_headers
        .get("mcp-session-id")
        .ok_or_else(|| "ZAI MCP: missing Mcp-Session-Id header".to_string())?
        .to_string();

    let call_body = json_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::from(2u64)),
        ("method", JsonValue::from("tools/call")),
        (
            "params",
            json_obj([
                ("name", JsonValue::from("web_search_prime")),
                (
                    "arguments",
                    json_obj([("search_query", JsonValue::from(query))]),
                ),
            ]),
        ),
    ]);

    let (body, _) = send_json_post(PostSpec {
        url: ZAI_MCP_URL.into(),
        headers: vec![
            ("Authorization".into(), format!("Bearer {api_key}")),
            ("Accept".into(), "application/json, text/event-stream".into()),
            ("Mcp-Session-Id".into(), session_id),
        ],
        body: stringify_exact(&call_body),
        label: "ZAI MCP",
    })
    .await?;
    parse_zai_mcp_body(&body, max_results)
}

pub(super) fn parse_zai_mcp_body(body: &str, max_results: usize) -> Result<String, String> {
    let rpc = body
        .lines()
        .find_map(|line| {
            line.strip_prefix("data:")
                .and_then(|data| ultron_json::parse(data.trim()).ok())
        })
        .or_else(|| ultron_json::parse(body.trim()).ok())
        .ok_or_else(|| "ZAI MCP: no JSON data in response".to_string())?;

    if let Some(err) = rpc.get("error") {
        return Err(format!("ZAI MCP error: {err}"));
    }
    let Some(raw) = rpc
        .get("result")
        .and_then(|val| val.get("content"))
        .and_then(|val| val.get_index(0))
        .and_then(|val| val.get("text"))
        .and_then(JsonValue::as_str)
    else {
        return Ok("No results found.".into());
    };

    let mut parsed = JsonValue::String(raw.to_string());
    for _ in 0..3 {
        let Some(text) = parsed.as_str() else { break };
        match ultron_json::parse(text) {
            Ok(next) => parsed = next,
            Err(_) => break,
        }
    }

    let Some(items) = parsed.as_array() else {
        return Ok(parsed.as_str().unwrap_or("No results found.").to_string());
    };
    let lines: Vec<String> = items
        .iter()
        .take(max_results)
        .enumerate()
        .map(|(index, entry)| {
            let title = entry
                .get("title")
                .and_then(JsonValue::as_str)
                .unwrap_or("Untitled");
            let link = entry.get("link").and_then(JsonValue::as_str).unwrap_or("");
            let content = entry
                .get("content")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            format!("{}. **{title}**\n   {link}\n   {content}", index + 1)
        })
        .collect();
    Ok(if lines.is_empty() {
        "No results found.".into()
    } else {
        lines.join("\n\n")
    })
}

fn append_sources(parts: &mut Vec<String>, sources: &[(String, String)], max_results: usize) {
    let mut seen = std::collections::HashSet::new();
    let deduped: Vec<&(String, String)> = sources
        .iter()
        .filter(|(_, url)| !url.is_empty() && seen.insert(url.as_str()))
        .take(max_results)
        .collect();
    if deduped.is_empty() {
        return;
    }
    parts.push("\n## Sources:".into());
    for (title, url) in deduped {
        parts.push(format!("- [{title}]({url})"));
    }
}

fn join_or_empty(parts: Vec<String>) -> String {
    let joined = parts.join("\n");
    if joined.trim().is_empty() {
        "No results found.".into()
    } else {
        joined
    }
}

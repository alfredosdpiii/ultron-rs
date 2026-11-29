//! HTTP-backed native search providers: OpenAI Codex, Anthropic, OpenAI, xAI, Google Gemini, ZAI MCP.

use super::SearchTarget;
use serde_json::{Value, json};
use std::time::Duration;

const HTTP_TIMEOUT: Duration = Duration::from_secs(45);
const ZAI_MCP_URL: &str = "https://api.z.ai/api/mcp/web_search_prime/mcp";

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .user_agent("ultron-web-search/1.0")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

fn require_key<'a>(target: &'a SearchTarget, provider: &str) -> Result<&'a str, String> {
    target
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .ok_or_else(|| format!("No API key or OAuth token available for provider '{provider}'"))
}

async fn send_json_post(req: reqwest::RequestBuilder, body: &Value, label: &str) -> Result<String, String> {
    let res = req
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| format!("{label} search failed: {e}"))?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        let preview: String = text.chars().take(200).collect();
        return Err(format!("{label} {status}: {preview}"));
    }
    Ok(text)
}

pub(super) async fn codex_search(query: &str, target: &SearchTarget, max_results: usize) -> Result<String, String> {
    let token = require_key(target, "openai-codex")?;
    let account_id = crate::openai_codex_responses::extract_account_id(token)?;
    let url = crate::openai_codex_responses::resolve_codex_url(target.base_url.as_deref().unwrap_or(""));
    let model = if target.model.trim().is_empty() {
        "gpt-5.1-codex"
    } else {
        target.model.trim()
    };

    let body = json!({
        "model": model,
        "instructions": "Search the web and return concise results with titles, URLs, and key snippets.",
        "input": [{"role": "user", "content": [{"type": "input_text", "text": query}]}],
        "tools": [{"type": "web_search"}],
        "store": false,
        "stream": true,
    });
    let req = http_client()?
        .post(&url)
        .bearer_auth(token)
        .header("chatgpt-account-id", account_id)
        .header("OpenAI-Beta", "responses=experimental")
        .header("Accept", "text/event-stream");
    let raw = send_json_post(req, &body, "Codex").await?;
    Ok(parse_codex_sse(&raw, max_results))
}

pub(super) fn parse_codex_sse(raw: &str, max_results: usize) -> String {
    let mut streamed = String::new();
    let mut completed: Option<Value> = None;
    for line in raw.lines() {
        let Some(payload) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        match event["type"].as_str() {
            Some("response.output_text.delta") => {
                if let Some(delta) = event["delta"].as_str() {
                    streamed.push_str(delta);
                }
            }
            Some("response.completed" | "response.done") => {
                completed = Some(event["response"].clone());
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

pub(super) async fn anthropic_search(query: &str, target: &SearchTarget, max_results: usize) -> Result<String, String> {
    let api_key = require_key(target, "anthropic")?;
    let base = target
        .base_url
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("https://api.anthropic.com");
    let url = format!("{}/v1/messages", base.trim_end_matches('/'));
    let model = if target.model.trim().is_empty() {
        "claude-sonnet-4-5"
    } else {
        target.model.trim()
    };

    let body = json!({
        "model": model,
        "max_tokens": 4096,
        "messages": [{"role": "user", "content": query}],
        "tools": [{"type": "web_search_20250305", "name": "web_search"}],
    });
    let req = http_client()?
        .post(&url)
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01");
    let raw = send_json_post(req, &body, "Anthropic").await?;
    let data: Value = serde_json::from_str(&raw).map_err(|e| format!("Anthropic JSON error: {e}"))?;
    Ok(format_anthropic_response(&data, max_results))
}

fn push_typed_sources(items: Option<&Vec<Value>>, kind: &str, sources: &mut Vec<(String, String)>) {
    for item in items.into_iter().flatten() {
        if item["type"].as_str() != Some(kind) {
            continue;
        }
        if let Some(url) = item["url"].as_str() {
            let title = item["title"].as_str().unwrap_or(url);
            sources.push((title.to_string(), url.to_string()));
        }
    }
}

fn collect_anthropic_block(block: &Value, parts: &mut Vec<String>, sources: &mut Vec<(String, String)>) {
    match block["type"].as_str() {
        Some("text") => {
            if let Some(text) = block["text"].as_str() {
                parts.push(text.to_string());
            }
            push_typed_sources(block["citations"].as_array(), "web_search_result_location", sources);
        }
        Some("web_search_tool_result") => {
            push_typed_sources(block["content"].as_array(), "web_search_result", sources);
        }
        _ => {}
    }
}

pub(super) fn format_anthropic_response(data: &Value, max_results: usize) -> String {
    let mut parts = Vec::new();
    let mut sources = Vec::new();
    for block in data["content"].as_array().into_iter().flatten() {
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
    let url = target.base_url.as_deref().filter(|s| !s.trim().is_empty()).map_or_else(
        || "https://api.openai.com/v1/responses".to_string(),
        |b| format!("{}/responses", b.trim_end_matches('/')),
    );
    let model = if target.model.trim().is_empty() {
        "gpt-4o-mini"
    } else {
        target.model.trim()
    };

    let body = json!({"model": model, "tools": [{"type": "web_search"}], "input": query});
    let req = http_client()?.post(&url).bearer_auth(api_key);
    let raw = send_json_post(req, &body, "OpenAI").await?;
    let data: Value = serde_json::from_str(&raw).map_err(|e| format!("OpenAI JSON error: {e}"))?;
    Ok(format_openai_responses(&data, max_results))
}

fn collect_openai_content(content: &Value, parts: &mut Vec<String>, sources: &mut Vec<(String, String)>) {
    if let Some(text) = content["text"].as_str() {
        parts.push(text.to_string());
    }
    push_typed_sources(content["annotations"].as_array(), "url_citation", sources);
}

pub(super) fn format_openai_responses(data: &Value, max_results: usize) -> String {
    let mut parts = Vec::new();
    let mut sources = Vec::new();
    let contents = data["output"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["type"].as_str() == Some("message"))
        .filter_map(|item| item["content"].as_array())
        .flatten();
    for content in contents {
        collect_openai_content(content, &mut parts, &mut sources);
    }
    append_sources(&mut parts, &sources, max_results);
    join_or_empty(parts)
}

pub(super) async fn xai_search(query: &str, target: &SearchTarget, max_results: usize) -> Result<String, String> {
    let api_key = require_key(target, "xai")?;
    let model = if target.model.trim().is_empty() {
        "grok-3-mini"
    } else {
        target.model.trim()
    };
    let body = json!({"model": model, "tools": [{"type": "web_search"}], "input": query});
    let req = http_client()?
        .post("https://api.x.ai/v1/responses")
        .bearer_auth(api_key);
    let raw = send_json_post(req, &body, "xAI").await?;
    let data: Value = serde_json::from_str(&raw).map_err(|e| format!("xAI JSON error: {e}"))?;
    let mut text = format_openai_responses(&data, max_results);
    if let Some(cits) = data["citations"].as_array()
        && !cits.is_empty()
        && !text.contains("## Sources:")
    {
        let mut lines = vec![text, "\n## Sources:".into()];
        for cit in cits.iter().take(max_results) {
            if let Some(url) = cit.as_str() {
                lines.push(format!("- {url}"));
            }
        }
        text = lines.join("\n");
    }
    Ok(text)
}

pub(super) async fn google_search(query: &str, target: &SearchTarget, max_results: usize) -> Result<String, String> {
    let api_key = require_key(target, "google")?;
    let model = if target.model.trim().is_empty() {
        "gemini-2.5-flash"
    } else {
        target.model.trim()
    };
    let base = "https://generativelanguage.googleapis.com/v1beta/models";
    let url = format!("{base}/{model}:generateContent?key={api_key}");
    let body = json!({
        "contents": [{"parts": [{"text": query}]}],
        "tools": [{"google_search": {}}],
    });
    let raw = send_json_post(http_client()?.post(&url), &body, "Google").await?;
    let data: Value = serde_json::from_str(&raw).map_err(|e| format!("Google JSON error: {e}"))?;
    Ok(format_google_response(&data, max_results))
}

pub(super) fn format_google_response(data: &Value, max_results: usize) -> String {
    let mut parts = Vec::new();
    let mut sources = Vec::new();
    let candidate = &data["candidates"][0];
    if let Some(text) = candidate["content"]["parts"][0]["text"].as_str() {
        parts.push(text.to_string());
    }
    for chunk in candidate["groundingMetadata"]["groundingChunks"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(uri) = chunk["web"]["uri"].as_str() {
            let title = chunk["web"]["title"].as_str().unwrap_or(uri);
            sources.push((title.to_string(), uri.to_string()));
        }
    }
    append_sources(&mut parts, &sources, max_results);
    join_or_empty(parts)
}

pub(super) async fn zai_search(query: &str, target: &SearchTarget, max_results: usize) -> Result<String, String> {
    let api_key = require_key(target, "zai")?;
    let client = http_client()?;
    let init_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "ultron-web-search", "version": "1.0.0"}
        }
    });
    let init = client
        .post(ZAI_MCP_URL)
        .bearer_auth(api_key)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(init_body.to_string())
        .send()
        .await
        .map_err(|e| format!("ZAI MCP init failed: {e}"))?;
    if !init.status().is_success() {
        return Err(format!("ZAI MCP init {}", init.status()));
    }
    let session_id = init
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| "ZAI MCP: missing Mcp-Session-Id header".to_string())?
        .to_string();

    let call_body = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {"name": "web_search_prime", "arguments": {"search_query": query}}
    });
    let req = client
        .post(ZAI_MCP_URL)
        .bearer_auth(api_key)
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", session_id);
    let body = send_json_post(req, &call_body, "ZAI MCP").await?;
    parse_zai_mcp_body(&body, max_results)
}

pub(super) fn parse_zai_mcp_body(body: &str, max_results: usize) -> Result<String, String> {
    let rpc: Value = body
        .lines()
        .find_map(|l| {
            l.strip_prefix("data:")
                .and_then(|d| serde_json::from_str(d.trim()).ok())
        })
        .or_else(|| serde_json::from_str(body.trim()).ok())
        .ok_or_else(|| "ZAI MCP: no JSON data in response".to_string())?;
    if let Some(err) = rpc.get("error") {
        return Err(format!("ZAI MCP error: {err}"));
    }
    let Some(raw) = rpc["result"]["content"][0]["text"].as_str() else {
        return Ok("No results found.".into());
    };
    let mut parsed = Value::String(raw.to_string());
    for _ in 0..3 {
        let Some(s) = parsed.as_str() else { break };
        match serde_json::from_str::<Value>(s) {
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
        .map(|(i, r)| {
            let title = r["title"].as_str().unwrap_or("Untitled");
            let link = r["link"].as_str().unwrap_or("");
            let content = r["content"].as_str().unwrap_or("");
            format!("{}. **{title}**\n   {link}\n   {content}", i + 1)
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

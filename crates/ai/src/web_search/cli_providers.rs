//! CLI-backed native search and fetch providers: Claude Code (`claude -p`) and Antigravity (`agy acp`).

use super::SearchTarget;
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

const CLI_TIMEOUT: Duration = Duration::from_secs(60);

async fn run_claude_cli(
    provider: &str,
    prompt: &str,
    allowed_tool: &str,
    target: &SearchTarget,
) -> Result<String, String> {
    let argv = crate::claude_subscription::process::resolve_claude(None, &target.env)
        .ok_or_else(|| "Claude Code CLI (`claude`) not found on PATH".to_string())?;
    let (bin, prefix) = argv
        .split_first()
        .ok_or_else(|| "Claude Code CLI command is empty".to_string())?;

    let mut env = target.env.clone();
    if provider == "claude-subscription" {
        for key in crate::claude_subscription::process::API_CREDENTIALS {
            env.remove(*key);
        }
    }
    for (k, v) in crate::claude_subscription::process::ALWAYS_QUIET
        .iter()
        .chain(crate::claude_subscription::process::CALLER_IDENTITY.iter())
        .chain(crate::claude_subscription::process::QUIET_TRAFFIC.iter())
    {
        env.insert((*k).to_string(), (*v).to_string());
    }

    let mut cmd = Command::new(bin);
    cmd.args(prefix)
        .args([
            "-p",
            prompt,
            "--allowedTools",
            allowed_tool,
            "--permission-mode",
            "bypassPermissions",
            "--output-format",
            "json",
            "--no-session-persistence",
        ])
        .current_dir(&target.cwd)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = tokio::time::timeout(CLI_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("Claude Code {allowed_tool} timed out"))?
        .map_err(|e| format!("Failed to spawn Claude Code CLI: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Claude Code exited with {}: {}", output.status, stderr.trim()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if let Ok(parsed) = serde_json::from_str::<Value>(&stdout)
        && let Some(text) = parsed["result"].as_str().map(str::trim).filter(|s| !s.is_empty())
    {
        return Ok(text.to_string());
    }
    Ok(if stdout.is_empty() {
        "No results found.".into()
    } else {
        stdout
    })
}

pub(super) async fn claude_cli_search(
    provider: &str,
    query: &str,
    target: &SearchTarget,
    max_results: usize,
) -> Result<String, String> {
    let prompt = format!(
        "Search the web for: {query}\n\n\
Use the WebSearch tool. Report at most {max_results} results as a numbered list with title, URL, \
and a brief snippet from each result. Do not add commentary beyond what the search returned."
    );
    run_claude_cli(provider, &prompt, "WebSearch", target).await
}

pub(super) async fn claude_cli_fetch(provider: &str, url: &str, target: &SearchTarget) -> Result<String, String> {
    let prompt = format!(
        "Fetch this URL: {url}\n\n\
Use the WebFetch tool. Return the page's main content as plain text or markdown. \
Do not summarize. Do not add commentary."
    );
    run_claude_cli(provider, &prompt, "WebFetch", target).await
}

pub(super) async fn antigravity_search(
    query: &str,
    target: &SearchTarget,
    max_results: usize,
) -> Result<String, String> {
    let bin = target
        .env
        .get("ULTRON_AGY_BIN")
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("agy");

    let mut child = Command::new(bin)
        .args(["acp"])
        .current_dir(&target.cwd)
        .env_clear()
        .envs(&target.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to spawn `{bin} acp`: {e}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "agy acp stdin unavailable".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "agy acp stdout unavailable".to_string())?;
    let mut reader = BufReader::new(stdout).lines();

    let result = tokio::time::timeout(
        CLI_TIMEOUT,
        run_agy_turn(&mut stdin, &mut reader, query, target, max_results),
    )
    .await
    .map_err(|_| "Antigravity web search timed out".to_string())?;

    let _ = child.kill().await;
    result
}

async fn run_agy_turn(
    stdin: &mut tokio::process::ChildStdin,
    reader: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    query: &str,
    target: &SearchTarget,
    max_results: usize,
) -> Result<String, String> {
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": 1, "clientCapabilities": {}}
    });
    send_json_line(stdin, &init).await?;
    wait_for_id(reader, stdin, 1, None).await?;

    let new_sess = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "session/new",
        "params": {"cwd": target.cwd.display().to_string(), "mcpServers": []}
    });
    send_json_line(stdin, &new_sess).await?;
    let new_resp = wait_for_id(reader, stdin, 2, None).await?;
    let session_id = new_resp["result"]["sessionId"]
        .as_str()
        .ok_or_else(|| "agy acp did not return sessionId".to_string())?;

    let prompt = format!(
        "Search the web for: {query}\n\n\
Use search_web. Report at most {max_results} results as a numbered list with title, URL, and brief snippet. \
Do not add extra commentary."
    );
    let ask = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "session/prompt",
        "params": {"sessionId": session_id, "prompt": [{"type": "text", "text": prompt}]}
    });
    send_json_line(stdin, &ask).await?;

    let mut collected = String::new();
    wait_for_id(reader, stdin, 3, Some(&mut collected)).await?;
    Ok(if collected.trim().is_empty() {
        "No results found.".into()
    } else {
        collected.trim().to_string()
    })
}

async fn send_json_line(stdin: &mut tokio::process::ChildStdin, value: &Value) -> Result<(), String> {
    let mut line = serde_json::to_string(value).map_err(|e| e.to_string())?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("agy acp write failed: {e}"))?;
    stdin.flush().await.map_err(|e| format!("agy acp flush failed: {e}"))
}

async fn wait_for_id(
    reader: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    stdin: &mut tokio::process::ChildStdin,
    expected_id: u64,
    mut text_out: Option<&mut String>,
) -> Result<Value, String> {
    while let Some(line) = reader
        .next_line()
        .await
        .map_err(|e| format!("agy acp read failed: {e}"))?
    {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if msg["id"].as_u64() == Some(expected_id) && msg.get("method").is_none() {
            if let Some(err) = msg.get("error") {
                return Err(format!("agy acp error: {err}"));
            }
            return Ok(msg);
        }
        if msg["method"].as_str() == Some("session/request_permission")
            && let Some(req_id) = msg.get("id")
        {
            let option_id = pick_search_permission_option(&msg["params"]);
            let reply = json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {"outcome": {"outcome": "selected", "optionId": option_id}}
            });
            send_json_line(stdin, &reply).await?;
            continue;
        }
        if msg["method"].as_str() == Some("session/update")
            && let Some(out) = text_out.as_deref_mut()
        {
            let update = &msg["params"]["update"];
            if update["sessionUpdate"].as_str() == Some("agent_message_chunk")
                && let Some(chunk) = update["content"]["text"].as_str()
            {
                out.push_str(chunk);
            }
        }
    }
    Err("agy acp exited before replying".into())
}

fn pick_search_permission_option(params: &Value) -> String {
    let tool = &params["toolCall"];
    let name = tool["name"]
        .as_str()
        .or_else(|| tool["title"].as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let allow = name.contains("search_web") || name.contains("web_search") || name.contains("search");
    let target_kind = if allow { "allow_once" } else { "reject_once" };
    params["options"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|o| o["kind"].as_str() == Some(target_kind))
                .or_else(|| arr.first())
                .and_then(|o| o["optionId"].as_str())
        })
        .unwrap_or(if allow { "allow-once" } else { "reject-once" })
        .to_string()
}

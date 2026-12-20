//! CLI-backed native search and fetch providers: Claude Code (`claude -p`) and Antigravity
//! (`agy acp`).

use super::SearchTarget;
use crate::json_ext::json_obj;
use std::io::{BufRead, BufReader, Write};
use proc_shim::command::{ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};
use ultron_json::{JsonMap, JsonValue, stringify_exact};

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
    for (key, value) in crate::claude_subscription::process::ALWAYS_QUIET
        .iter()
        .chain(crate::claude_subscription::process::CALLER_IDENTITY.iter())
        .chain(crate::claude_subscription::process::QUIET_TRAFFIC.iter())
    {
        env.insert((*key).to_string(), (*value).to_string());
    }

    let bin_owned = bin.clone();
    let prefix_owned = prefix.to_vec();
    let prompt_owned = prompt.to_string();
    let tool_owned = allowed_tool.to_string();
    let cwd_owned = target.cwd.clone();

    ultron_async::spawn_blocking(move || {
        let mut cmd = Command::new(&bin_owned);
        cmd.args(&prefix_owned)
            .args([
                "-p",
                &prompt_owned,
                "--allowedTools",
                &tool_owned,
                "--permission-mode",
                "bypassPermissions",
                "--output-format",
                "json",
                "--no-session-persistence",
            ])
            .current_dir(&cwd_owned)
            .env_clear()
            .envs(&env)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let bound = signals::child::Bound {
            timeout: Some(CLI_TIMEOUT),
            stop: signals::child::Stop {
                group: true,
                term_grace: Some(Duration::from_secs(2)),
            },
            keep: None,
        };
        let output = signals::child::run(&mut cmd, None, bound)
            .map_err(|err| format!("Failed to spawn Claude Code CLI: {err}"))?;

        if output.end == signals::child::End::TimedOut {
            return Err(format!("Claude Code {tool_owned} timed out"));
        }
        if !output.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let status_text = output
                .status()
                .map_or_else(|| "unknown status".into(), |status| status.to_string());
            return Err(format!(
                "Claude Code exited with {status_text}: {}",
                stderr.trim()
            ));
        }

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if let Ok(parsed) = ultron_json::parse(&stdout)
            && let Some(text) = parsed
                .get("result")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|val| !val.is_empty())
        {
            return Ok(text.to_string());
        }
        Ok(if stdout.is_empty() {
            "No results found.".into()
        } else {
            stdout
        })
    })
    .await
    .ok_or_else(|| format!("Claude Code {allowed_tool} worker failed unexpectedly"))?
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

pub(super) async fn claude_cli_fetch(
    provider: &str,
    url: &str,
    target: &SearchTarget,
) -> Result<String, String> {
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
        .filter(|val| !val.trim().is_empty())
        .unwrap_or("agy")
        .to_string();
    let query_owned = query.to_string();
    let target_owned = target.clone();

    ultron_async::spawn_blocking(move || {
        run_agy_blocking(&bin, &query_owned, &target_owned, max_results)
    })
    .await
    .ok_or_else(|| "Antigravity web search worker failed unexpectedly".to_string())?
}

fn run_agy_blocking(
    bin: &str,
    query: &str,
    target: &SearchTarget,
    max_results: usize,
) -> Result<String, String> {
    let mut child = Command::new(bin)
        .args(["acp"])
        .current_dir(&target.cwd)
        .env_clear()
        .envs(&target.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|err| format!("Failed to spawn `{bin} acp`: {err}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "agy acp stdin unavailable".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "agy acp stdout unavailable".to_string())?;
    let watched = signals::child::Watched::new(child);

    let watchdog = watched.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if done_rx.recv_timeout(CLI_TIMEOUT).is_err() {
            watchdog.stop(signals::child::Stop {
                group: true,
                term_grace: None,
            });
        }
    });

    let deadline = Instant::now() + CLI_TIMEOUT;
    let mut reader = BufReader::new(stdout);
    let result = run_agy_turn(&mut stdin, &mut reader, query, target, max_results, deadline);
    let _ = done_tx.send(());
    watched.stop(signals::child::Stop {
        group: true,
        term_grace: None,
    });
    watched.wait();

    if Instant::now() >= deadline && result.is_err() {
        return Err("Antigravity web search timed out".to_string());
    }
    result
}

fn agy_initialize(
    stdin: &mut ChildStdin,
    reader: &mut BufReader<proc_shim::command::ChildStdout>,
    deadline: Instant,
) -> Result<(), String> {
    let init = json_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::from(1u64)),
        ("method", JsonValue::from("initialize")),
        (
            "params",
            json_obj([
                ("protocolVersion", JsonValue::from(1u64)),
                ("clientCapabilities", JsonValue::Object(JsonMap::new())),
            ]),
        ),
    ]);
    send_json_line(stdin, &init)?;
    wait_for_id(reader, stdin, 1, None, deadline)?;
    Ok(())
}

fn agy_new_session(
    stdin: &mut ChildStdin,
    reader: &mut BufReader<proc_shim::command::ChildStdout>,
    cwd: &std::path::Path,
    deadline: Instant,
) -> Result<String, String> {
    let new_sess = json_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::from(2u64)),
        ("method", JsonValue::from("session/new")),
        (
            "params",
            json_obj([
                ("cwd", JsonValue::from(cwd.display().to_string())),
                ("mcpServers", JsonValue::Array(Vec::new())),
            ]),
        ),
    ]);
    send_json_line(stdin, &new_sess)?;
    let new_resp = wait_for_id(reader, stdin, 2, None, deadline)?;
    new_resp
        .get("result")
        .and_then(|res| res.get("sessionId"))
        .and_then(JsonValue::as_str)
        .map(str::to_string)
        .ok_or_else(|| "agy acp did not return sessionId".to_string())
}

fn run_agy_turn(
    stdin: &mut ChildStdin,
    reader: &mut BufReader<proc_shim::command::ChildStdout>,
    query: &str,
    target: &SearchTarget,
    max_results: usize,
    deadline: Instant,
) -> Result<String, String> {
    agy_initialize(stdin, reader, deadline)?;
    let session_id = agy_new_session(stdin, reader, &target.cwd, deadline)?;

    let prompt = format!(
        "Search the web for: {query}\n\n\
Use search_web. Report at most {max_results} results as a numbered list with title, URL, and brief snippet. \
Do not add extra commentary."
    );
    let ask = json_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::from(3u64)),
        ("method", JsonValue::from("session/prompt")),
        (
            "params",
            json_obj([
                ("sessionId", JsonValue::from(session_id)),
                (
                    "prompt",
                    JsonValue::Array(vec![json_obj([
                        ("type", JsonValue::from("text")),
                        ("text", JsonValue::from(prompt)),
                    ])]),
                ),
            ]),
        ),
    ]);
    send_json_line(stdin, &ask)?;

    let mut collected = String::new();
    wait_for_id(reader, stdin, 3, Some(&mut collected), deadline)?;
    Ok(if collected.trim().is_empty() {
        "No results found.".into()
    } else {
        collected.trim().to_string()
    })
}

fn send_json_line(stdin: &mut ChildStdin, value: &JsonValue) -> Result<(), String> {
    let mut line = stringify_exact(value);
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .map_err(|err| format!("agy acp write failed: {err}"))?;
    stdin
        .flush()
        .map_err(|err| format!("agy acp flush failed: {err}"))
}

fn permission_reply(req_id: &JsonValue, params: &JsonValue) -> JsonValue {
    let option_id = pick_search_permission_option(params);
    let outcome = json_obj([
        ("outcome", JsonValue::from("selected")),
        ("optionId", JsonValue::from(option_id)),
    ]);
    json_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", req_id.clone()),
        ("result", json_obj([("outcome", outcome)])),
    ])
}

fn wait_for_id(
    reader: &mut BufReader<proc_shim::command::ChildStdout>,
    stdin: &mut ChildStdin,
    expected_id: u64,
    mut text_out: Option<&mut String>,
    deadline: Instant,
) -> Result<JsonValue, String> {
    let mut line = String::new();
    loop {
        if Instant::now() >= deadline {
            return Err("Antigravity web search timed out".into());
        }
        line.clear();
        let count = reader
            .read_line(&mut line)
            .map_err(|err| format!("agy acp read failed: {err}"))?;
        if count == 0 {
            return Err("agy acp exited before replying".into());
        }

        let Ok(msg) = ultron_json::parse(line.trim()) else {
            continue;
        };
        if msg.get("id").and_then(JsonValue::as_u64) == Some(expected_id)
            && msg.get("method").is_none()
        {
            if let Some(err) = msg.get("error") {
                return Err(format!("agy acp error: {err}"));
            }
            return Ok(msg);
        }

        let method = msg.get("method").and_then(JsonValue::as_str);
        if method == Some("session/request_permission")
            && let Some(req_id) = msg.get("id")
        {
            let params = msg.get("params").unwrap_or(&JsonValue::Null);
            let reply = permission_reply(req_id, params);
            send_json_line(stdin, &reply)?;
            continue;
        }

        if method == Some("session/update")
            && let Some(out) = text_out.as_deref_mut()
            && let Some(update) = msg.get("params").and_then(|val| val.get("update"))
            && update.get("sessionUpdate").and_then(JsonValue::as_str)
                == Some("agent_message_chunk")
            && let Some(chunk) = update
                .get("content")
                .and_then(|val| val.get("text"))
                .and_then(JsonValue::as_str)
        {
            out.push_str(chunk);
        }
    }
}

fn pick_search_permission_option(params: &JsonValue) -> String {
    let tool = params.get("toolCall").unwrap_or(&JsonValue::Null);
    let name = tool
        .get("name")
        .and_then(JsonValue::as_str)
        .or_else(|| tool.get("title").and_then(JsonValue::as_str))
        .unwrap_or("")
        .to_ascii_lowercase();
    let allow =
        name.contains("search_web") || name.contains("web_search") || name.contains("search");
    let target_kind = if allow { "allow_once" } else { "reject_once" };

    params
        .get("options")
        .and_then(JsonValue::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|opt| opt.get("kind").and_then(JsonValue::as_str) == Some(target_kind))
                .or_else(|| items.first())
                .and_then(|opt| opt.get("optionId").and_then(JsonValue::as_str))
        })
        .unwrap_or(if allow { "allow-once" } else { "reject-once" })
        .to_string()
}

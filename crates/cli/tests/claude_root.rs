//! `ultron claude|mcp|hook|watch|guide` (crates/claude-root) replayed against the TypeScript recording
//! crates/claude-root/fixtures/claude.json (generate.mjs): the same commands, environment, files and stdin in a
//! private temp root with a FAKE `claude` first on PATH; stdout, stderr, exit codes, what the fake claude was
//! started with, the JSON-RPC frames of `ultron mcp` sessions, control-socket answers, hook output and
//! `ultron watch --list` must be equal after the generator's normalization.

use crate::json_ext::JsonExt;
use crate::executable_support;
use crate::recorded_version;

use ultron_regex::Regex;
use ultron_json::JsonValue as Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_ultron");

fn repo() -> PathBuf {
    std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture() -> Value {
    let path = repo().join("crates/claude-root/fixtures/claude.json");
    ultron_json::from_json_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn python() -> String {
    kernel::env::python(|name| std::env::var(name).ok())
}

/// A private temp root laid out like the generator's.
struct Root {
    dir: crate::test_temp::TempDir,
}

impl Root {
    fn new() -> Root {
        let dir = crate::test_temp::Builder::new()
            .prefix("ucg-")
            .rand_bytes(6)
            .tempdir_in("/tmp")
            .unwrap();
        for sub in ["h", "a", "s", "r", "w", "bin", "tmp"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        let fake = std::fs::read_to_string(repo().join("crates/claude-root/fixtures/fake_claude.py")).unwrap();
        let claude = dir.path().join("bin/claude");
        executable_support::install(&claude, &format!("#!{} -I\n{fake}", python()));
        Root { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn sub(&self, text: &str) -> String {
        text.replace("<T>", &self.path().display().to_string())
    }

    fn place(&self, files: Option<&Value>) {
        for (path, content) in files.and_then(Value::as_object).into_iter().flatten() {
            let target = self.path().join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, content.as_str().unwrap()).unwrap();
        }
    }

    fn env(&self, extra: Option<&Value>) -> Vec<(String, String)> {
        let p = |s: &str| self.path().join(s).display().to_string();
        let mut env: Vec<(String, String)> = vec![
            ("PATH".into(), format!("{}:/usr/bin:/bin", p("bin"))),
            ("HOME".into(), p("h")),
            (config::paths::ENV_AGENT_DIR.into(), p("a")),
            (config::paths::ENV_SERVER_DIR.into(), p("s")),
            ("XDG_RUNTIME_DIR".into(), p("r")),
            ("ULTRON_TMPDIR".into(), p("tmp")),
            (
                claude_root::worker_root::SELF_COMMAND_ENV.into(),
                r#"["/opt/ultron/bin/ultron"]"#.into(),
            ),
            (session_core::compose::LOKI_ENV.into(), "off".into()),
            (kernel::env::PYTHON_ENV.into(), python()),
            ("FAKE_CLAUDE_OUT".into(), p("launch.json")),
            ("LANG".into(), "C.UTF-8".into()),
        ];
        for (key, value) in extra.and_then(Value::as_object).into_iter().flatten() {
            let value = self.sub(value.as_str().unwrap());
            match env.iter_mut().find(|(k, _)| k == key) {
                Some(entry) => entry.1 = value,
                None => env.push((key.clone(), value)),
            }
        }
        env
    }

    fn command(&self, args: &[String], env: &[(String, String)]) -> Command {
        let mut command = Command::new(BIN);
        command
            .args(args)
            .current_dir(self.path().join("w"))
            .env_clear()
            .env("ULTRON_HINDSIGHT_URL", "off")
            .env("ULTRON_LSP", "off")
            .env("ULTRON_MEMORANTADO_URL", "off")
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        command
    }

    fn normalize(&self, text: &str) -> String {
        static LAUNCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"L-[0-9a-z]+-[0-9a-f]{8}").unwrap());
        static RND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"ultron-claude-[A-Za-z0-9]{6}").unwrap());
        static DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"- Date: \d{4}-\d{2}-\d{2}").unwrap());
        // Rust-only: the launcher tells its server the root's model when it is not the default (`--root-model`,
        // claude_root_launcher_tells_the_server_the_roots_model_unless_it_is_the_default); TypeScript has no such flag.
        static ROOT_MODEL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#",\\*"--root-model\\*",\\*"[^"\\]*\\*""#).unwrap());
        let text = text
            .replace(&self.path().display().to_string(), "<T>")
            .replace(&repo().display().to_string(), "<REPO>");
        let text = ROOT_MODEL.replace_all(&text, "");
        let text = LAUNCH.replace_all(&text, "L-<ID>");
        let text = RND.replace_all(&text, "ultron-claude-<RND>");
        DATE.replace_all(&text, "- Date: <DATE>")
    }

    fn deep(&self, value: &Value) -> Value {
        match value {
            Value::String(s) => Value::String(self.normalize(s)),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.deep(v)).collect()),
            Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), self.deep(v))).collect()),
            other => other.clone(),
        }
    }
}

/// `stablePrintConfig` of generate.mjs: the `--print-config` prompt length taken again from the normalized prompt
/// (UTF-16 units), so the comparison does not depend on the checkout's or temp root's path length.
fn stable_print_config(stdout: String) -> String {
    let Ok(mut printed) = ultron_json::parse(&stdout) else {
        return stdout;
    };
    let prompt = printed.at("args").as_array().and_then(|args| {
        let index = args.iter().position(|a| a.as_str() == Some("--system-prompt"))?;
        args.get(index + 1)?.as_str().map(|p| p.encode_utf16().count())
    });
    match (prompt, printed.at("systemPrompt").at("chars").is_number()) {
        (Some(chars), true) => {
            printed.get_mut("systemPrompt").unwrap().set("chars", json!(chars));
            format!("{}\n", ultron_json::to_json_string_pretty(&printed))
        }
        _ => stdout,
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

/// Exact text (key order included) of a JSON value.
fn text(value: &Value) -> String {
    ultron_json::to_json_string(value)
}

fn run_process(case: &Value) -> Vec<String> {
    let root = Root::new();
    root.place(case.get("files"));
    let mut env = root.env(case.get("env"));
    // `ultron guide` prints TypeScript's guide under ULTRON_GUIDE=ts (the Rust guide words engineering mode's
    // bundled-skills note as `ultron claude` launches with it), and `ultron claude` launches as TypeScript did (no
    // wait-events hook; Rust's wake is checked in tests/herdr.rs).
    if case.at("name")
        .as_str()
        .is_some_and(|name| name.starts_with("guide-") || name.starts_with("claude-"))
    {
        env.push((session_core::compose::GUIDE_ENV.into(), "ts".into()));
    }
    let args: Vec<String> = strings(case.at("args").as_value()).iter().map(|a| root.sub(a)).collect();
    let mut child = root
        .command(&args, &env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = case.get("stdin").and_then(Value::as_str).unwrap_or("").to_string();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    let name = case.at("name").as_str().unwrap();
    let mut diffs = Vec::new();
    let mut check = |what: &str, got: String, want: &Value| {
        if want.as_str() != Some(got.as_str()) {
            diffs.push(format!(
                "{name} {what}:\n--- want\n{}\n--- got\n{got}",
                want.as_str().unwrap_or("?")
            ));
        }
    };
    // The recorded length is taken again too: a fixture whose prompt line was edited by hand keeps a true count.
    let want_stdout = case.at("stdout")
        .as_str()
        .map(|s| Value::String(stable_print_config(s.to_string())));
    check(
        "stdout",
        stable_print_config(root.normalize(&String::from_utf8_lossy(&output.stdout))),
        want_stdout.as_ref().unwrap_or(case.at("stdout").as_value()),
    );
    check(
        "stderr",
        root.normalize(&String::from_utf8_lossy(&output.stderr)),
        case.at("stderr").as_value(),
    );
    if output.status.code() != case.at("code").as_i64().map(|c| c as i32) {
        diffs.push(format!(
            "{name} code: want {} got {:?}",
            case.at("code"),
            output.status.code()
        ));
    }
    if let Some(want) = case.get("launch") {
        let got: Value =
            ultron_json::from_json_str(&std::fs::read_to_string(root.path().join("launch.json")).unwrap()).unwrap();
        let got = root.deep(&got);
        if text(&got) != text(want) {
            diffs.push(format!("{name} launch:\n--- want\n{want:#}\n--- got\n{got:#}"));
        }
        // The session's temp directory is gone once Claude Code exited; its cleanup may still be running, so wait
        // for the recorded state (hang guard 120 s).
        let deadline = Instant::now() + Duration::from_secs(120);
        let left = loop {
            let left: Vec<String> = std::fs::read_dir(root.path().join("tmp"))
                .unwrap()
                .map(|e| format!("{}\n", e.unwrap().file_name().to_string_lossy()))
                .collect();
            if Some(left.concat().as_str()) == case.at("tempDirLeft").as_str() || Instant::now() >= deadline {
                break left.concat();
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        if Some(left.as_str()) != case.at("tempDirLeft").as_str() {
            diffs.push(format!("{name} temp dir left: {left:?}"));
        }
    }
    diffs
}

fn replay_processes(filter: impl Fn(&str) -> bool) {
    let fixture = fixture();
    let cases: Vec<&Value> = fixture.at("processes")
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| filter(c.at("name").as_str().unwrap()))
        .collect();
    assert!(!cases.is_empty());
    let diffs: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = cases.iter().map(|case| scope.spawn(|| run_process(case))).collect();
        handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    assert!(diffs.is_empty(), "{} differences:\n{}", diffs.len(), diffs.join("\n\n"));
}

#[test]
fn claude_root_guide_matches_typescript() {
    replay_processes(|name| name.starts_with("guide-"));
}

#[test]
fn claude_root_hook_commands_match_typescript() {
    replay_processes(|name| name.starts_with("hook-"));
}

#[test]
fn claude_root_watch_arguments_and_list_match_typescript() {
    replay_processes(|name| name.starts_with("watch-"));
}

#[test]
fn claude_root_launcher_print_config_and_errors_match_typescript() {
    replay_processes(|name| name.starts_with("claude-") && !name.starts_with("claude-launch"));
}

#[test]
fn claude_root_launcher_starts_fake_claude_like_typescript() {
    replay_processes(|name| name.starts_with("claude-launch"));
}

#[test]
fn claude_root_mcp_argument_errors_match_typescript() {
    // `ultron mcp --bridge` (a `--claude` lane's tools served over MCP) is not ported: tool lanes run on the Claude
    // subscription, so the fixture's two bridge cases are skipped.
    replay_processes(|name| name.starts_with("mcp-") && !name.starts_with("mcp-bridge-"));
}

/// The `stable` of the generator: times and pids 0, the session id and turn prefix replaced.
fn stable(value: &Value) -> Value {
    static TURN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^cc-[0-9a-z]+-[0-9a-f]{8}-").unwrap());
    match value {
        Value::Array(items) => Value::Array(items.iter().map(stable).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let v = match (k.as_str(), v) {
                        ("startedAt" | "endedAt" | "pid", Value::Number(_)) => json!(0),
                        ("sessionId", Value::String(_)) => json!("<SID>"),
                        ("turn", Value::String(t)) => json!(TURN.replace(t, "cc-<ID>-")),
                        _ => stable(v),
                    };
                    (k.clone(), v)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn control_requests(socket: &Path, requests: &[Value]) -> Vec<Value> {
    let stream = UnixStream::connect(socket).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;
    requests
        .iter()
        .enumerate()
        .map(|(index, request)| {
            let mut request = request.as_object().unwrap().clone();
            request.insert("id".into(), json!(index + 1));
            writeln!(writer, "{}", Value::Object(request)).unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            ultron_json::from_json_str(&line).unwrap()
        })
        .collect()
}

fn run_mcp(case: &Value) -> Vec<String> {
    let name = case.at("name").as_str().unwrap();
    let root = Root::new();
    let mut diffs = Vec::new();
    let _parent = (case.get("parent") == Some(&Value::Bool(true))).then(|| {
        let listener = UnixListener::bind(root.path().join("r/parent.sock")).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut sink = Vec::new();
                    let _ = std::io::Read::read_to_end(&mut &stream, &mut sink);
                });
            }
        });
    });
    let mut env = root.env(case.get("env"));
    // The server's guide (instructions, prompt, resource) as TypeScript's `ultron mcp` words it: the Rust guide also
    // names the `mcp.json` servers and the Rust host's APIs the external root serves.
    env.push((session_core::compose::GUIDE_ENV.into(), "ts".into()));
    let mut args = vec!["mcp".to_string()];
    args.extend(strings(case.at("args").as_value()).iter().map(|a| root.sub(a)));
    let mut child = root
        .command(&args, &env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let responses: Arc<Mutex<HashMap<String, Value>>> = Arc::default();
    let (wake_tx, wake) = mpsc::channel::<()>();
    let stdout = child.stdout.take().unwrap();
    let seen = responses.clone();
    let reader = std::thread::spawn(move || {
        let mut nulls = 0;
        for line in BufReader::new(stdout).lines() {
            let line = line.unwrap();
            let message: Value = ultron_json::from_json_str(&line).unwrap_or_else(|_| panic!("not JSON: {line}"));
            let key = if message.at("id").is_null() {
                nulls += 1;
                format!("null#{}", nulls - 1)
            } else {
                message.at("id").to_string()
            };
            seen.lock().unwrap().insert(key, message);
            let _ = wake_tx.send(());
        }
    });
    let stderr = child.stderr.take().unwrap();
    let stderr_reader = std::thread::spawn(move || std::io::read_to_string(stderr).unwrap_or_default());
    let mut stdin = child.stdin.take().unwrap();
    let mut received = 0;
    for (index, step) in case.at("steps").as_array().unwrap().iter().enumerate() {
        for line in strings(step.at("send").as_value()) {
            writeln!(stdin, "{}", root.sub(&line)).unwrap();
        }
        stdin.flush().unwrap();
        let want: Vec<Value> = step.at("receive")
            .as_array()
            .unwrap()
            .iter()
            .map(|message| {
                let mut message = message.clone();
                recorded_version::current_at(&mut message, "/result/serverInfo/version");
                message
            })
            .collect();
        let keys: Vec<String> = want
            .iter()
            .map(|m| {
                if m.at("id").is_null() {
                    "null#0".to_string()
                } else {
                    m.at("id").to_string()
                }
            })
            .collect();
        let deadline = Instant::now() + Duration::from_secs(120);
        while !keys.iter().all(|k| responses.lock().unwrap().contains_key(k)) && Instant::now() < deadline {
            let _ = wake.recv_timeout(Duration::from_millis(200));
        }
        for (key, want) in keys.iter().zip(&want) {
            received += 1;
            let got = responses.lock().unwrap().get(key).map_or(Value::Null, |m| root.deep(m));
            if text(&got) != text(want) {
                diffs.push(format!(
                    "{name} step {index} id {key}:\n--- want\n{want}\n--- got\n{got}"
                ));
            }
        }
    }
    let socket = strings(case.at("args").as_value())
        .iter()
        .position(|a| a == "--socket")
        .map(|i| PathBuf::from(root.sub(&strings(case.at("args").as_value())[i + 1])));
    if let Some(want) = case.get("control") {
        let sent = case.at("controlRequests").as_array().unwrap().clone();
        let got = root.deep(&stable(&Value::Array(control_requests(
            socket.as_ref().unwrap(),
            &sent,
        ))));
        if text(&got) != text(want) {
            diffs.push(format!("{name} control:\n--- want\n{want:#}\n--- got\n{got:#}"));
        }
    }
    if let Some(want) = case.get("hooks") {
        for want in want.as_array().unwrap() {
            let args: Vec<String> = strings(want.at("args").as_value()).iter().map(|a| root.sub(a)).collect();
            let mut hook = root
                .command(&args, &env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            hook.stdin
                .take()
                .unwrap()
                .write_all(root.sub(want.at("stdin").as_str().unwrap()).as_bytes())
                .unwrap();
            let output = hook.wait_with_output().unwrap();
            let got = json!({
                "args": want.at("args"),
                "stdin": want.at("stdin"),
                "stdout": root.normalize(&String::from_utf8_lossy(&output.stdout)),
                "stderr": root.normalize(&String::from_utf8_lossy(&output.stderr)),
                "code": output.status.code(),
            });
            if text(&got) != text(want) {
                diffs.push(format!("{name} hook:\n--- want\n{want:#}\n--- got\n{got:#}"));
            }
        }
    }
    if let Some(want) = case.get("status") {
        let got = root.deep(&stable(&Value::Array(control_requests(
            socket.as_ref().unwrap(),
            &[json!({"op": "status"})],
        ))));
        if text(&got) != text(want) {
            diffs.push(format!("{name} status:\n--- want\n{want:#}\n--- got\n{got:#}"));
        }
    }
    if let Some(want) = case.get("watchList") {
        static PID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\tpid \d+\t").unwrap());
        static CHILD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"child-\d+-[0-9a-f]{6}").unwrap());
        let output = root.command(&["watch".into(), "--list".into()], &env).output().unwrap();
        let got = root.normalize(&String::from_utf8_lossy(&output.stdout));
        let got = PID.replace_all(&got, "\tpid <PID>\t");
        let got = CHILD.replace_all(&got, "child-<PID>-<RND>");
        if want.as_str() != Some(got.as_str()) {
            diffs.push(format!("{name} watch --list: want {want} got {got:?}"));
        }
    }
    drop(stdin);
    let status = child.wait().unwrap();
    reader.join().unwrap();
    let stderr = stderr_reader.join().unwrap();
    let extra = responses.lock().unwrap().len() as i64 - received;
    if Some(extra) != case.at("extra").as_i64() {
        diffs.push(format!("{name}: {extra} unexpected responses"));
    }
    if status.code() != case.at("code").as_i64().map(|c| c as i32) {
        diffs.push(format!("{name} exit: {status}"));
    }
    let left: String = std::fs::read_dir(root.path().join("r/ultron-claude")).map_or_default(|entries| {
        entries
            .map(|e| format!("{}\n", e.unwrap().file_name().to_string_lossy()))
            .collect()
    });
    if Some(left.as_str()) != case.at("registryLeft").as_str() {
        diffs.push(format!("{name} registry left: {left:?}"));
    }
    if Some(stderr.trim().is_empty()) != case.at("stderrEmpty").as_bool() {
        diffs.push(format!("{name} stderr: {stderr}"));
    }
    diffs
}

fn replay_mcp(names: &[&str]) {
    let fixture = fixture();
    let cases: Vec<&Value> = fixture.at("mcp")
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| names.contains(&c.at("name").as_str().unwrap()))
        .collect();
    assert_eq!(cases.len(), names.len());
    let diffs: Vec<String> = cases.iter().flat_map(|c| run_mcp(c)).collect();
    assert!(diffs.is_empty(), "{} differences:\n{}", diffs.len(), diffs.join("\n\n"));
}

#[test]
fn claude_root_mcp_protocol_frames_match_typescript() {
    replay_mcp(&["protocol"]);
}

#[test]
fn claude_root_mcp_cells_control_hooks_match_typescript() {
    replay_mcp(&["cells"]);
}

#[test]
fn claude_root_mcp_loki_session_context_matches_typescript() {
    replay_mcp(&["loki"]);
}

#[test]
fn claude_root_mcp_child_server_matches_typescript() {
    replay_mcp(&["child", "child-unlimited"]);
}

#[test]
fn claude_root_skip_permissions_setting_leaves_the_flag_out() {
    // Rust-only setting (DECISIONS): `claudeCode.skipPermissions: false` drops --dangerously-skip-permissions;
    // the default keeps TypeScript's behavior.
    let root = Root::new();
    let env = root.env(None);
    let run = |root: &Root| {
        let output = root
            .command(
                &["claude".into(), "--print-config".into(), "-nc".into(), "-ns".into()],
                &env,
            )
            .output()
            .unwrap();
        let printed: Value = ultron_json::parse(&String::from_utf8_lossy(&output.stdout)).unwrap();
        strings(printed.at("args").as_value())
            .iter()
            .any(|i| i == "--dangerously-skip-permissions")
    };
    assert!(run(&root));
    root.place(Some(
        &json!({"a/settings.json": "{\"claudeCode\": {\"skipPermissions\": false}}\n"}),
    ));
    assert!(!run(&root));
}

/// Engineering mode's bundled-skills note: `ultron guide --for claude` prints the proactive wording `ultron claude`
/// launches Claude Code with (the Rust guide); `ULTRON_GUIDE=ts` keeps TypeScript's. New in Rust (wave 41).
#[test]
fn claude_root_w18s_guide_for_claude_words_skills_as_the_launch_does() {
    const PROACTIVE: &str = "Use them on your own: when a task fits one, read it and follow it without being asked";
    const TS: &str = "Read one only when the user asks for it or the task plainly calls for that workflow";
    let fixture = fixture();
    let case = fixture.at("processes")
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c.at("name") == "guide-engineering")
        .unwrap();
    let run = |args: &[&str], extra: &[(&str, &str)]| {
        let root = Root::new();
        root.place(case.get("files"));
        let mut env = root.env(None);
        env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let args: Vec<String> = args.iter().map(|a| root.sub(a)).collect();
        let output = root.command(&args, &env).stdin(Stdio::null()).output().unwrap();
        let launched = std::fs::read_to_string(root.path().join("launch.json"))
            .ok()
            .map(|text| ultron_json::parse(&text).unwrap());
        (String::from_utf8_lossy(&output.stdout).into_owned(), launched)
    };
    let guide = ["guide", "--for", "claude", "--cwd", "<T>/w", "-nc"];
    let (rust, _) = run(&guide, &[]);
    assert!(rust.contains(PROACTIVE) && !rust.contains(TS), "{rust}");
    let (ts, _) = run(&guide, &[(session_core::compose::GUIDE_ENV, "ts")]);
    assert!(ts.contains(TS) && !ts.contains(PROACTIVE), "{ts}");
    // The launch's system prompt carries the same note, line for line.
    let (_, launched) = run(&["claude", "-p", "hi", "-nc"], &[]);
    let launched = launched.expect("the fake claude was launched");
    let prompt = launched.at("files").at("--system-prompt-file").at("content").as_str().unwrap();
    let note = |text: &str| {
        text.lines()
            .find(|line| line.starts_with("Bundled skills in "))
            .map(str::to_string)
    };
    assert!(note(prompt).is_some_and(|line| line.contains(PROACTIVE)), "{prompt}");
    assert_eq!(note(&rust), note(prompt));
}

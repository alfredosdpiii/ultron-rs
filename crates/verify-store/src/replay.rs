//! Record-and-replay regression runner stored in `<store>/replay/`.
//!
//! Replays recorded CLI/session/request transcripts (`<store>/replay/manifest.toml`) against the
//! current repository and blocks PRs when exit code or normalized stdout drifts from golden output.

use crate::repo_id::StorePaths;
use crate::toml_parse::from_toml_str;
use std::path::Path;
use proc_shim::command::{Command, Stdio};
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue, expect_object, optional_field,
    optional_field_or, require_field,
};

#[derive(Debug, Clone, Default)]
pub struct ReplayManifest {
    pub case: Vec<ReplayCase>,
}

impl JsonEncode for ReplayManifest {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(1);
        map.insert("case".to_string(), self.case.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for ReplayManifest {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let obj = expect_object(value)?;
        Ok(Self {
            case: optional_field_or(obj, "case", Vec::new())?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ReplayCase {
    pub name: String,
    pub command: String,
    pub stdin_file: Option<String>,
    pub expected_stdout_file: String,
    pub expected_exit: i32,
}

impl JsonEncode for ReplayCase {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(5);
        map.insert("name".to_string(), self.name.to_json());
        map.insert("command".to_string(), self.command.to_json());
        map.insert("stdin_file".to_string(), self.stdin_file.to_json());
        map.insert(
            "expected_stdout_file".to_string(),
            self.expected_stdout_file.to_json(),
        );
        map.insert("expected_exit".to_string(), self.expected_exit.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for ReplayCase {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let obj = expect_object(value)?;
        Ok(Self {
            name: require_field(obj, "name")?,
            command: require_field(obj, "command")?,
            stdin_file: optional_field(obj, "stdin_file")?,
            expected_stdout_file: require_field(obj, "expected_stdout_file")?,
            expected_exit: optional_field_or(obj, "expected_exit", 0)?,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReplayOutcome {
    pub blocking: Vec<String>,
    pub passed: Vec<String>,
}

/// Normalize line endings and trailing whitespace for deterministic replay comparison.
pub fn normalize_replay_output(text: &str) -> String {
    text.replace("\r\n", "\n").trim_end().to_string()
}

fn run_one_case(repo_root: &Path, replay_dir: &Path, case: &ReplayCase) -> Result<(), String> {
    let expected_path = replay_dir.join(&case.expected_stdout_file);
    let expected = std::fs::read_to_string(&expected_path)
        .map_err(|err| format!("read expected {}: {err}", expected_path.display()))?;

    let mut cmd = Command::new("sh");
    cmd.args(["-c", &case.command])
        .current_dir(repo_root)
        .env("ULTRON_REPLAY_DIR", replay_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let stdin_bytes = if let Some(stdin_rel) = &case.stdin_file {
        let stdin_path = replay_dir.join(stdin_rel);
        let bytes = std::fs::read(&stdin_path)
            .map_err(|err| format!("open stdin {}: {err}", stdin_path.display()))?;
        cmd.stdin(Stdio::piped());
        Some(bytes)
    } else {
        cmd.stdin(Stdio::null());
        None
    };

    let output = if let Some(bytes) = stdin_bytes {
        use std::io::Write;
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("spawn replay command: {err}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            std::thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            });
        }
        child
            .wait_with_output()
            .map_err(|err| format!("wait replay command: {err}"))?
    } else {
        cmd.output()
            .map_err(|err| format!("spawn replay command: {err}"))?
    };
    let got_exit = output.status.code().unwrap_or(1);
    if got_exit != case.expected_exit {
        return Err(format!(
            "exit code drifted: got {got_exit}, expected {}",
            case.expected_exit
        ));
    }
    let got_stdout = normalize_replay_output(&String::from_utf8_lossy(&output.stdout));
    let want_stdout = normalize_replay_output(&expected);
    if got_stdout != want_stdout {
        return Err("stdout drifted from recorded golden output".to_string());
    }
    Ok(())
}

/// Replay all cases declared in `<store>/replay/manifest.toml`.
pub fn run_replay_gate(repo_root: &Path, paths: &StorePaths) -> ReplayOutcome {
    let mut outcome = ReplayOutcome::default();
    let manifest_path = paths.replay.join("manifest.toml");
    if !manifest_path.is_file() {
        return outcome;
    }
    let Ok(text) = std::fs::read_to_string(&manifest_path) else {
        outcome
            .blocking
            .push("verify/replay: cannot read replay/manifest.toml".to_string());
        return outcome;
    };
    let manifest: ReplayManifest = match from_toml_str(&text) {
        Ok(parsed) => parsed,
        Err(err) => {
            outcome
                .blocking
                .push(format!("verify/replay: invalid manifest.toml: {err}"));
            return outcome;
        }
    };
    for case in &manifest.case {
        match run_one_case(repo_root, &paths.replay, case) {
            Ok(()) => outcome.passed.push(case.name.clone()),
            Err(err) => outcome
                .blocking
                .push(format!("verify/replay ({}): {err}", case.name)),
        }
    }
    outcome
}

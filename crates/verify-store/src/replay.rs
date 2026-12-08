//! Record-and-replay regression runner stored in `<store>/replay/`.
//!
//! Replays recorded CLI/session/request transcripts (`<store>/replay/manifest.toml`) against the
//! current repository and blocks PRs when exit code or normalized stdout drifts from golden output.

use crate::repo_id::StorePaths;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReplayManifest {
    #[serde(default)]
    pub case: Vec<ReplayCase>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReplayCase {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub stdin_file: Option<String>,
    pub expected_stdout_file: String,
    #[serde(default)]
    pub expected_exit: i32,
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

    if let Some(stdin_rel) = &case.stdin_file {
        let stdin_path = replay_dir.join(stdin_rel);
        let file =
            std::fs::File::open(&stdin_path).map_err(|err| format!("open stdin {}: {err}", stdin_path.display()))?;
        cmd.stdin(Stdio::from(file));
    } else {
        cmd.stdin(Stdio::null());
    }

    let output = cmd.output().map_err(|err| format!("spawn replay command: {err}"))?;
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
    let manifest: ReplayManifest = match toml::from_str(&text) {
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
            Err(err) => outcome.blocking.push(format!("verify/replay ({}): {err}", case.name)),
        }
    }
    outcome
}

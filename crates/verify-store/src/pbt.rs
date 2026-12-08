//! Persistent property-based and model-based (stateful) test runner
//! stored externally in `~/.ultron/verify/<repo-id>/generative/pbt/{py,ts,rs,go,ex}`.

use crate::repo_id::StorePaths;
use crate::tools::on_path;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Default)]
pub struct PbtOutcome {
    pub blocking: Vec<String>,
    pub passed: Vec<String>,
    pub not_checked: Vec<String>,
}

fn dir_has_files(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| entry.path().is_file())
}

fn run_python_pbt(repo_root: &Path, paths: &StorePaths, py_dir: &Path) -> Result<(), String> {
    let cache_dir = paths.cache.join("pytest");
    let hyp_dir = paths.cache.join("hypothesis");
    let _ = std::fs::create_dir_all(&cache_dir);
    let _ = std::fs::create_dir_all(&hyp_dir);

    let mut cmd = if let Some(uv) = on_path("uv") {
        let mut proc_cmd = Command::new(uv);
        proc_cmd.args(["run", "--project"]);
        proc_cmd.arg(repo_root);
        proc_cmd.args(["--with", "hypothesis", "--with", "pytest", "pytest"]);
        proc_cmd
    } else if let Some(pytest) = on_path("pytest") {
        Command::new(pytest)
    } else {
        return Err("neither uv nor pytest found on PATH".to_string());
    };

    let py_path = format!("{}:{}", repo_root.join("src").display(), repo_root.display());
    let out = cmd
        .arg(py_dir)
        .args(["-o", &format!("cache_dir={}", cache_dir.display())])
        .current_dir(repo_root)
        .env("PYTHONPATH", py_path)
        .env("HYPOTHESIS_STORAGE_DIRECTORY", &hyp_dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn python pbt: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("python pbt failed (exit {})", out.status.code().unwrap_or(1)))
    }
}

fn run_ts_pbt(repo_root: &Path, ts_dir: &Path) -> Result<(), String> {
    let Some(npx) = on_path("npx") else {
        return Err("npx not found on PATH".to_string());
    };
    let config = ts_dir.join("vitest.config.ts");
    let mut cmd = Command::new(npx);
    cmd.args(["--yes", "vitest", "run"]);
    if config.is_file() {
        cmd.arg("--config").arg(&config);
    }
    let out = cmd
        .current_dir(ts_dir)
        .env("TARGET_REPO_ROOT", repo_root)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn ts pbt: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("ts pbt failed (exit {})", out.status.code().unwrap_or(1)))
    }
}

fn run_rust_pbt(paths: &StorePaths, rs_dir: &Path) -> Result<(), String> {
    let manifest = rs_dir.join("Cargo.toml");
    if !manifest.is_file() {
        return Ok(());
    }
    let Some(cargo) = on_path("cargo") else {
        return Err("cargo not found on PATH".to_string());
    };
    let out = Command::new(cargo)
        .args(["test", "--manifest-path"])
        .arg(&manifest)
        .env("CARGO_TARGET_DIR", paths.cache.join("pbt-target"))
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn rust pbt: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("rust pbt failed (exit {})", out.status.code().unwrap_or(1)))
    }
}

fn run_go_pbt(go_dir: &Path) -> Result<(), String> {
    if !go_dir.join("go.mod").is_file() {
        return Ok(());
    }
    let Some(go_bin) = on_path("go") else {
        return Err("go not found on PATH".to_string());
    };
    let out = Command::new(go_bin)
        .args(["test", "./..."])
        .current_dir(go_dir)
        .env("GOWORK", "off")
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn go pbt: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("go pbt failed (exit {})", out.status.code().unwrap_or(1)))
    }
}

fn run_elixir_pbt(paths: &StorePaths, ex_dir: &Path) -> Result<(), String> {
    if !ex_dir.join("mix.exs").is_file() {
        return Ok(());
    }
    let Some(mix) = on_path("mix") else {
        return Err("mix not found on PATH".to_string());
    };
    let out = Command::new(mix)
        .arg("test")
        .current_dir(ex_dir)
        .env("MIX_BUILD_PATH", paths.cache.join("pbt-build"))
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn elixir pbt: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("elixir pbt failed (exit {})", out.status.code().unwrap_or(1)))
    }
}

fn record_result(label: &str, result: Result<(), String>, outcome: &mut PbtOutcome) {
    match result {
        Ok(()) => outcome.passed.push(label.to_string()),
        Err(msg) if msg.contains("not found") => {
            outcome.not_checked.push(format!("verify/pbt ({label}): {msg}"));
        }
        Err(msg) => outcome.blocking.push(format!("verify/pbt ({label}): {msg}")),
    }
}

/// Run any persistent property-based / model-based suites present under `<store>/generative/pbt/`.
pub fn run_pbt_gate(repo_root: &Path, paths: &StorePaths) -> PbtOutcome {
    let mut outcome = PbtOutcome::default();

    let py_dir = paths.pbt.join("py");
    if dir_has_files(&py_dir) {
        record_result("python", run_python_pbt(repo_root, paths, &py_dir), &mut outcome);
    }
    let ts_dir = paths.pbt.join("ts");
    if dir_has_files(&ts_dir) {
        record_result("ts", run_ts_pbt(repo_root, &ts_dir), &mut outcome);
    }
    let rs_dir = paths.pbt.join("rs");
    if rs_dir.join("Cargo.toml").is_file() {
        record_result("rust", run_rust_pbt(paths, &rs_dir), &mut outcome);
    }
    let go_dir = paths.pbt.join("go");
    if go_dir.join("go.mod").is_file() {
        record_result("go", run_go_pbt(&go_dir), &mut outcome);
    }
    let ex_dir = paths.pbt.join("ex");
    if ex_dir.join("mix.exs").is_file() {
        record_result("elixir", run_elixir_pbt(paths, &ex_dir), &mut outcome);
    }

    outcome
}

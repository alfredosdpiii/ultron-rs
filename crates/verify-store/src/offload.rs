//! Diff-scoped mutation testing with automatic Tailscale Mac Mini SSH offload
//! and local Tier-2 detached `git worktree` fallback.

use crate::detect::{Language, RepoProfile};
use crate::repo_id::StorePaths;
use crate::tools::{CARGO_MUTANTS, GREMLINS, MUTMUT, STRYKER, on_path, resolve_tool};
use std::path::Path;
use proc_shim::command::{Command, Stdio};
use ultron_json::JsonValue;

/// Comma-separated SSH hostnames/IPs for offloading high-CPU mutation testing.
pub const OFFLOAD_HOSTS_ENV: &str = "ULTRON_VERIFY_OFFLOAD_HOSTS";

/// Non-interactive macOS SSH shells omit Homebrew, Cargo, and mise shims from `PATH`.
pub const REMOTE_PATH_EXPORT: &str = concat!(
    "export PATH=\"$HOME/.local/share/mise/shims:/opt/homebrew/bin:",
    "/usr/local/bin:$HOME/.cargo/bin:$HOME/.local/bin:$PATH\""
);

#[derive(Debug, Clone, Default)]
pub struct MutationOutcome {
    pub blocking: Vec<String>,
    pub warnings: Vec<String>,
    pub not_checked: Vec<String>,
    pub executed_on: Option<String>,
}

fn extract_macos_peer(peer: &JsonValue) -> Option<String> {
    let online = peer.get("Online").and_then(JsonValue::as_bool).unwrap_or(false);
    let os = peer.get("OS").and_then(JsonValue::as_str).unwrap_or("");
    if !online || !os.eq_ignore_ascii_case("macos") {
        return None;
    }

    let dns = peer
        .get("DNSName")
        .and_then(JsonValue::as_str)
        .map(|name| name.trim_end_matches('.'))
        .filter(|name| !name.is_empty());

    let ip = peer
        .get("TailscaleIPs")
        .and_then(JsonValue::as_array)
        .and_then(|ips| ips.iter().filter_map(JsonValue::as_str).find(|addr| !addr.contains(':')));

    dns.or(ip).map(str::to_string)
}

/// Parse `tailscale status --json` and return sorted online macOS peer addresses.
pub fn parse_tailscale_macos_peers(json_text: &str) -> Vec<String> {
    let Ok(doc) = ultron_json::parse(json_text) else {
        return Vec::new();
    };
    let Some(peers) = doc.get("Peer").and_then(JsonValue::as_object) else {
        return Vec::new();
    };

    let mut hosts: Vec<String> = peers.values().filter_map(extract_macos_peer).collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

/// Read pinned SSH aliases from `<store_root>/offload.json` (`{"hosts": ["mac-mini", "mac-mini-2"]}`).
pub fn read_offload_config(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(doc) = ultron_json::parse(&text) else {
        return Vec::new();
    };
    doc.get("hosts")
        .and_then(JsonValue::as_array)
        .map_or_else(Vec::new, |items| {
            items
                .iter()
                .filter_map(JsonValue::as_str)
                .map(str::trim)
                .filter(|host| !host.is_empty())
                .map(str::to_string)
                .collect()
        })
}

/// Discover candidate Mac Mini offload hosts from explicit args, env, `<store_root>/offload.json`, or Tailscale.
pub fn discover_offload_hosts(explicit: &[String]) -> Vec<String> {
    if !explicit.is_empty() {
        return explicit.to_vec();
    }
    if let Ok(raw) = std::env::var(OFFLOAD_HOSTS_ENV) {
        let parsed: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(str::to_string)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    let configured = read_offload_config(&crate::repo_id::store_root().join("offload.json"));
    if !configured.is_empty() {
        return configured;
    }
    let Some(tailscale) = on_path("tailscale") else {
        return Vec::new();
    };
    let Ok(out) = Command::new(tailscale)
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_tailscale_macos_peers(&String::from_utf8_lossy(&out.stdout))
}

fn ssh_reachable(host: &str) -> bool {
    let Some(ssh) = on_path("ssh") else {
        return false;
    };
    Command::new(ssh)
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=3", host, "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Pick one reachable Mac Mini from `hosts`, rotating by `repo_id` hash so multiple minis share load.
pub fn select_reachable_host(hosts: &[String], repo_id: &str) -> Option<String> {
    if hosts.is_empty() {
        return None;
    }
    let hash_byte = ultron_hash::sha256_hex(repo_id.as_bytes())
        .as_bytes()
        .first()
        .copied()
        .unwrap_or(0) as usize;
    let start = hash_byte % hosts.len();
    for offset in 0..hosts.len() {
        let candidate = &hosts[(start + offset) % hosts.len()];
        if ssh_reachable(candidate) {
            return Some(candidate.clone());
        }
    }
    None
}

/// Build a shell snippet that runs `bin` from `PATH` or falls back to `mise exec <pkg> -- <bin>`.
pub fn remote_cmd_with_mise(bin: &str, mise_pkg: &str, args: &str) -> String {
    format!(
        "{REMOTE_PATH_EXPORT} && if command -v {bin} >/dev/null 2>&1; then {bin} {args}; \
         else mise exec {mise_pkg} -- {bin} {args}; fi"
    )
}

fn changed_elixir_files(changed_files: &[String]) -> Vec<&str> {
    changed_files
        .iter()
        .map(String::as_str)
        .filter(|path| path.ends_with(".ex") && !path.starts_with("test/") && !path.contains("/test/"))
        .collect()
}

pub fn remote_mutation_shell(
    lang: Language,
    base: &str,
    changed_files: &[String],
) -> Option<String> {
    match lang {
        Language::Rust => Some(remote_cmd_with_mise(
            "cargo-mutants",
            "cargo:cargo-mutants",
            "--in-diff ../pr.diff --baseline=run --timeout=60",
        )),
        Language::Go => Some(remote_cmd_with_mise(
            "gremlins",
            "go:github.com/go-gremlins/gremlins/cmd/gremlins",
            &format!("unleash --diff {base}"),
        )),
        Language::Python => {
            let py_files: Vec<&str> = changed_files
                .iter()
                .map(String::as_str)
                .filter(|path| path.ends_with(".py") && !path.contains("test"))
                .collect();
            if py_files.is_empty() {
                return None;
            }
            Some(format!(
                "{REMOTE_PATH_EXPORT} && uvx mutmut run {}",
                py_files.join(" ")
            ))
        }
        Language::TypeScript => {
            let ts_files: Vec<&str> = changed_files
                .iter()
                .map(String::as_str)
                .filter(|path| {
                    (path.ends_with(".ts") || path.ends_with(".tsx") || path.ends_with(".js"))
                        && !path.contains(".test.")
                        && !path.contains(".spec.")
                })
                .collect();
            if ts_files.is_empty() {
                return None;
            }
            Some(format!(
                "{REMOTE_PATH_EXPORT} && npx --yes @stryker-mutator/core run --incremental --mutate {}",
                ts_files.join(",")
            ))
        }
        Language::Elixir => {
            let ex_files = changed_elixir_files(changed_files);
            if ex_files.is_empty() {
                return None;
            }
            let only_flags: Vec<String> = ex_files
                .iter()
                .map(|path| format!("--only {path}"))
                .collect();
            Some(format!(
                "{REMOTE_PATH_EXPORT} && mix muzak {} --mutations 30",
                only_flags.join(" ")
            ))
        }
    }
}

fn run_remote_mutation(
    host: &str,
    repo_root: &Path,
    repo_id: &str,
    diff_text: &str,
    remote_cmd: &str,
) -> Result<(), String> {
    let Some(rsync) = on_path("rsync") else {
        return Err("rsync not installed for remote offload".to_string());
    };
    let Some(ssh) = on_path("ssh") else {
        return Err("ssh not installed for remote offload".to_string());
    };
    let remote_dir = format!("~/.ultron/verify-offload/{repo_id}/repo");
    let prep = Command::new(&ssh)
        .args(["-o", "BatchMode=yes", host, &format!("mkdir -p {remote_dir}")])
        .stdin(Stdio::null())
        .status()
        .map_err(|err| format!("ssh mkdir on {host}: {err}"))?;
    if !prep.success() {
        return Err(format!("ssh mkdir failed on {host}"));
    }

    let src = format!("{}/", repo_root.to_string_lossy());
    let dest = format!("{host}:{remote_dir}/");
    let sync = Command::new(rsync)
        .args([
            "-az",
            "--delete",
            "--exclude=target/",
            "--exclude=node_modules/",
            "--exclude=.venv/",
            &src,
            &dest,
        ])
        .stdin(Stdio::null())
        .status()
        .map_err(|err| format!("rsync to {host}: {err}"))?;
    if !sync.success() {
        return Err(format!("rsync to {host} failed"));
    }

    let diff_local = jsrt::fs::temp_dir().join(format!("ultron-diff-{repo_id}.patch"));
    std::fs::write(&diff_local, diff_text).map_err(|err| format!("write temp diff: {err}"))?;
    let diff_dest = format!("{host}:~/.ultron/verify-offload/{repo_id}/pr.diff");
    let _ = Command::new("scp")
        .args(["-q", "-o", "BatchMode=yes"])
        .arg(&diff_local)
        .arg(&diff_dest)
        .status();
    let _ = std::fs::remove_file(&diff_local);

    let output = Command::new(ssh)
        .args([
            "-o",
            "BatchMode=yes",
            host,
            &format!("cd {remote_dir} && {remote_cmd}"),
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("ssh mutation run on {host}: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        Err(format!(
            "mutation testing failed on {host} (exit {}): {}",
            output.status.code().unwrap_or(1),
            if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            }
        ))
    }
}

fn run_local_rust_mutants(
    repo_root: &Path,
    paths: &StorePaths,
    diff_text: &str,
) -> Result<(), String> {
    let Some(cmd_spec) = resolve_tool(&CARGO_MUTANTS) else {
        return Err("cargo-mutants not installed and mise unavailable".to_string());
    };

    let diff_file = paths.cache.join("pr.diff");
    std::fs::write(&diff_file, diff_text)
        .map_err(|err| format!("write {}: {err}", diff_file.display()))?;

    let args = vec![
        "--in-diff".to_string(),
        diff_file.to_string_lossy().to_string(),
        "--output".to_string(),
        paths.mutants.join("rs").to_string_lossy().to_string(),
        "--baseline=run".to_string(),
        "--timeout=60".to_string(),
    ];

    let output = cmd_spec
        .command(&args, repo_root)
        .output()
        .map_err(|err| format!("spawn cargo-mutants: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "cargo-mutants found surviving mutants (exit {})",
            output.status.code().unwrap_or(1)
        ))
    }
}

fn ensure_detached_worktree(repo_root: &Path, worktree: &Path) -> Result<(), String> {
    if worktree.join(".git").exists() {
        let _ = Command::new("git")
            .args(["-C", &worktree.to_string_lossy(), "checkout", "--detach", "HEAD"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        return Ok(());
    }
    let status = Command::new("git")
        .args([
            "-C",
            &repo_root.to_string_lossy(),
            "worktree",
            "add",
            "--detach",
            &worktree.to_string_lossy(),
            "HEAD",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|err| format!("git worktree add: {err}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("failed to create detached verification worktree".to_string())
    }
}

fn run_local_go_mutants(repo_root: &Path, paths: &StorePaths, base: &str) -> Result<(), String> {
    ensure_detached_worktree(repo_root, &paths.worktree)?;
    let Some(cmd_spec) = resolve_tool(&GREMLINS) else {
        return Err("gremlins not installed and mise unavailable".to_string());
    };

    let args = vec!["unleash".to_string(), "--diff".to_string(), base.to_string()];
    let out = cmd_spec
        .command(&args, &paths.worktree)
        .output()
        .map_err(|err| format!("spawn gremlins: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("gremlins exited {}", out.status.code().unwrap_or(1)))
    }
}

fn run_local_python_mutants(
    repo_root: &Path,
    paths: &StorePaths,
    changed_files: &[String],
) -> Result<(), String> {
    let py_files: Vec<String> = changed_files
        .iter()
        .filter(|path| path.ends_with(".py") && !path.contains("test"))
        .cloned()
        .collect();
    if py_files.is_empty() {
        return Ok(());
    }

    ensure_detached_worktree(repo_root, &paths.worktree)?;
    let Some(cmd_spec) = resolve_tool(&MUTMUT) else {
        return Err("mutmut not installed and uvx unavailable".to_string());
    };

    let mut args = vec!["run".to_string()];
    args.extend(py_files);
    let out = cmd_spec
        .command(&args, &paths.worktree)
        .output()
        .map_err(|err| format!("spawn mutmut: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("mutmut exited {}", out.status.code().unwrap_or(1)))
    }
}

fn run_local_ts_mutants(
    repo_root: &Path,
    paths: &StorePaths,
    changed_files: &[String],
) -> Result<(), String> {
    let ts_files: Vec<&str> = changed_files
        .iter()
        .map(String::as_str)
        .filter(|path| {
            (path.ends_with(".ts") || path.ends_with(".tsx") || path.ends_with(".js"))
                && !path.contains(".test.")
                && !path.contains(".spec.")
        })
        .collect();
    if ts_files.is_empty() {
        return Ok(());
    }

    ensure_detached_worktree(repo_root, &paths.worktree)?;
    let Some(cmd_spec) = resolve_tool(&STRYKER) else {
        return Err("stryker not installed and npx unavailable".to_string());
    };

    let inc = paths.mutants.join("ts-incremental.json");
    let args = vec![
        "run".to_string(),
        "--incremental".to_string(),
        "--incrementalFile".to_string(),
        inc.to_string_lossy().to_string(),
        "--mutate".to_string(),
        ts_files.join(","),
    ];

    let out = cmd_spec
        .command(&args, &paths.worktree)
        .output()
        .map_err(|err| format!("spawn stryker: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("stryker exited {}", out.status.code().unwrap_or(1)))
    }
}

fn run_local_elixir_mutants(
    repo_root: &Path,
    paths: &StorePaths,
    changed_files: &[String],
) -> Result<(), String> {
    let ex_files = changed_elixir_files(changed_files);
    if ex_files.is_empty() {
        return Ok(());
    }

    ensure_detached_worktree(repo_root, &paths.worktree)?;
    let Some(mix) = on_path("mix") else {
        return Err("mix not installed on PATH".to_string());
    };

    let mut args = vec!["muzak".to_string()];
    for file in ex_files {
        args.push("--only".to_string());
        args.push(file.to_string());
    }
    args.extend(["--mutations".to_string(), "30".to_string()]);

    let out = Command::new(mix)
        .args(&args)
        .current_dir(&paths.worktree)
        .env("MIX_BUILD_PATH", paths.cache.join("_build"))
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn mix muzak: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("mix muzak exited {}", out.status.code().unwrap_or(1)))
    }
}

fn run_local_mutation(
    lang: Language,
    repo_root: &Path,
    paths: &StorePaths,
    base: &str,
    diff_text: &str,
    changed_files: &[String],
) -> Result<(), String> {
    match lang {
        Language::Rust => run_local_rust_mutants(repo_root, paths, diff_text),
        Language::Go => run_local_go_mutants(repo_root, paths, base),
        Language::Python => run_local_python_mutants(repo_root, paths, changed_files),
        Language::TypeScript => run_local_ts_mutants(repo_root, paths, changed_files),
        Language::Elixir => run_local_elixir_mutants(repo_root, paths, changed_files),
    }
}

fn record_local_mutation_result(
    lang: Language,
    result: Result<(), String>,
    outcome: &mut MutationOutcome,
) {
    let Err(err) = result else {
        return;
    };
    let entry = format!("verify/mutate ({lang:?}): {err}");
    if err.contains("not installed") {
        outcome.not_checked.push(entry);
    } else {
        outcome.blocking.push(entry);
    }
}

/// Run diff-scoped mutation testing, offloading to a Tailscale Mac Mini when reachable.
pub fn run_mutation_gate(
    repo_root: &Path,
    paths: &StorePaths,
    profile: &RepoProfile,
    base: &str,
    diff_text: &str,
    changed_files: &[String],
    explicit_hosts: &[String],
) -> MutationOutcome {
    let mut outcome = MutationOutcome::default();
    if diff_text.trim().is_empty() || profile.languages.is_empty() {
        return outcome;
    }

    let candidates = discover_offload_hosts(explicit_hosts);
    let remote_host = select_reachable_host(&candidates, &profile.repo_id);
    outcome.executed_on = Some(match &remote_host {
        Some(host) => format!("tailscale:{host}"),
        None => "local".to_string(),
    });

    for &lang in &profile.languages {
        if let Some(host) = &remote_host
            && let Some(remote_cmd) = remote_mutation_shell(lang, base, changed_files)
        {
            if let Err(err) =
                run_remote_mutation(host, repo_root, &profile.repo_id, diff_text, &remote_cmd)
            {
                outcome.blocking.push(format!("verify/mutate ({lang:?}): {err}"));
            }
            continue;
        }
        let res = run_local_mutation(lang, repo_root, paths, base, diff_text, changed_files);
        record_local_mutation_result(lang, res, &mut outcome);
    }
    outcome
}

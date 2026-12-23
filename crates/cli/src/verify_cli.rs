//! `ultron verify`: inspect and run the external per-repo verification store (`~/.ultron/verify/<repo-id>/`).

use crate::Env;
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use verify_store::VerifyStore;
use verify_store::gate::{VerifyGateOptions, VerifyGateReport, run_verify_gate_with_store};
use verify_store::offload::discover_offload_hosts;

const USAGE: &str = "\
Usage: ultron verify <subcommand> [options]

Subcommands:
  init                           Initialize ~/.ultron/verify/<repo-id>/ and detect repo profile
  status [--json]                Show repo ID, store path, profile, and offload pool
  gate [--base <ref>] [--json]   Run all verification gates (codemods, deadcode, formal, pbt, ui-fuzz, mutate, rule-evals)
  codemods [--apply]             Run ast-grep codemods from <store>/codemods/sgconfig.yml
  deadcode                       Run full-repo dead-code & dead-export ratchet
  formal [--base <ref>]          Run impacted TLA+/TLA-ts/tla-py/Quint/Lynx/Z3/Alloy/Kani/Lean specs
  pbt [--replay <tpbt1_...> <target>]  Run persistent PBT/MBT suites (incl. Tear) or replay a Tear token
  ui-fuzz [--base <ref>] [--reproduce <target> | --shrink <target>] [--trace <file>] [--json]  Run Bombadil UI fuzzing or reproduce/shrink a trace
  contracts [--base <ref>]       Run OpenAPI breaking checks (oasdiff) & contract/golden tests
  replay                         Replay recorded golden transcripts from <store>/replay/
  hermetic-ci                    Run .github/workflows steps inside bwrap/clean-env sandbox
  mutate [--base <ref>]          Run diff-scoped mutation testing (offloaded to Mac Mini pool when reachable)
  rule-evals [--base <ref>]      Run change-gated rule/skill evals
  offload [--json]               Show configured Mac Mini / Tailscale offload hosts
";

fn io_err(err: std::io::Error) -> String {
    err.to_string()
}

fn repo_root_for(cwd: &Path) -> PathBuf {
    host::loki_guard::git_root(cwd).unwrap_or_else(|| cwd.to_path_buf())
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag {
            return iter.next().cloned();
        }
    }
    None
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|arg| arg == flag)
}

fn render_gate_report(
    report: &VerifyGateReport,
    as_json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, String> {
    if as_json {
        let text = serde_json::to_string_pretty(report).map_err(|e| e.to_string())?;
        writeln!(out, "{text}").map_err(io_err)?;
        return Ok(if report.passed() { 0 } else { 2 });
    }
    for item in &report.blocking {
        writeln!(err, "BLOCK: {item}").map_err(io_err)?;
    }
    for item in &report.warnings {
        writeln!(err, "WARN: {item}").map_err(io_err)?;
    }
    for item in &report.not_checked {
        writeln!(err, "NOT CHECKED: {item}").map_err(io_err)?;
    }
    if report.passed() {
        writeln!(
            out,
            "verify PASSED (repo={}, store={})",
            report.repo_id, report.store_root
        )
        .map_err(io_err)?;
        Ok(0)
    } else {
        writeln!(
            err,
            "verify FAILED ({} blocking, repo={})",
            report.blocking.len(),
            report.repo_id
        )
        .map_err(io_err)?;
        Ok(2)
    }
}

fn parse_pbt_replay(args: &[String]) -> Result<Option<(String, PathBuf)>, String> {
    let mut token: Option<String> = None;
    let mut target: Option<PathBuf> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--replay" {
            let Some(val) = iter.next() else {
                return Err("ultron verify pbt: --replay requires <tpbt1_...> <target>".to_string());
            };
            token = Some(val.clone());
        } else if !arg.starts_with('-') && target.is_none() {
            target = Some(PathBuf::from(arg));
        }
    }
    match (token, target) {
        (None, _) => Ok(None),
        (Some(tok), Some(path)) => Ok(Some((tok, path))),
        (Some(_), None) => Err("ultron verify pbt: --replay requires <target>".to_string()),
    }
}

fn resolve_replay_target(store: &VerifyStore, root: &Path, raw: PathBuf) -> PathBuf {
    if raw.is_absolute() || raw.exists() {
        return raw;
    }
    let in_root = root.join(&raw);
    if in_root.exists() {
        return in_root;
    }
    let in_tear = store.paths.pbt_tear.join(&raw);
    if in_tear.exists() {
        return in_tear;
    }
    in_root
}

fn run_pbt_replay_cli(
    store: &VerifyStore,
    root: &Path,
    args: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<Option<i32>, String> {
    let (token, raw_target) = match parse_pbt_replay(args) {
        Ok(Some(pair)) => pair,
        Ok(None) => return Ok(None),
        Err(msg) => {
            writeln!(err, "{msg}").map_err(io_err)?;
            return Ok(Some(2));
        }
    };
    let target = resolve_replay_target(store, root, raw_target);
    match verify_store::pbt::run_tear_replay(root, &target, &token) {
        Ok(text) => {
            if !text.is_empty() {
                writeln!(out, "{text}").map_err(io_err)?;
            }
            Ok(Some(0))
        }
        Err(msg) => {
            writeln!(err, "BLOCK: {msg}").map_err(io_err)?;
            Ok(Some(2))
        }
    }
}

fn resolve_ui_fuzz_trace(store: &VerifyStore, root: &Path, raw: PathBuf) -> PathBuf {
    if raw.is_absolute() || raw.exists() {
        return raw;
    }
    let in_root = root.join(&raw);
    if in_root.exists() {
        return in_root;
    }
    let in_traces = store.paths.ui_fuzz_traces.join(&raw);
    if in_traces.exists() {
        return in_traces;
    }
    in_root
}

fn emit_json_line(out: &mut dyn Write, doc: &serde_json::Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(doc).map_err(|e| e.to_string())?;
    writeln!(out, "{text}").map_err(io_err)
}

fn run_ui_fuzz_action_cli(
    store: &VerifyStore,
    root: &Path,
    args: &[String],
    as_json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<Option<i32>, String> {
    let (action, target) = match (flag_value(args, "--reproduce"), flag_value(args, "--shrink")) {
        (None, None) => return Ok(None),
        (Some(_), Some(_)) => {
            writeln!(err, "ultron verify ui-fuzz: pass only one of --reproduce or --shrink").map_err(io_err)?;
            return Ok(Some(2));
        }
        (Some(target), None) => ("reproduce", target),
        (None, Some(target)) => ("shrink", target),
    };
    let trace = flag_value(args, "--trace").map(|raw| resolve_ui_fuzz_trace(store, root, PathBuf::from(raw)));
    let res = if action == "reproduce" {
        verify_store::ui_fuzz::run_ui_fuzz_reproduce(root, &store.paths, &target, trace.as_deref())
    } else {
        verify_store::ui_fuzz::run_ui_fuzz_shrink(root, &store.paths, &target, trace.as_deref())
            .map(|p| format!("shrunk trace: {}", p.display()))
    };
    drop(trace);
    match res {
        Ok(text) => {
            if as_json {
                emit_json_line(
                    out,
                    &json!({ "action": action, "target": target, "ok": true, "output": text }),
                )?;
            } else if !text.is_empty() {
                writeln!(out, "{text}").map_err(io_err)?;
            }
            Ok(Some(0))
        }
        Err(msg) => {
            if as_json {
                emit_json_line(
                    out,
                    &json!({ "action": action, "target": target, "ok": false, "error": msg }),
                )?;
            } else {
                writeln!(err, "BLOCK: {msg}").map_err(io_err)?;
            }
            Ok(Some(2))
        }
    }
}

fn run_single_stage(
    store: &VerifyStore,
    root: &Path,
    stage: &str,
    args: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, String> {
    let base = flag_value(args, "--base").unwrap_or_else(|| "HEAD~1".to_string());
    let as_json = has_flag(args, "--json");
    if stage == "pbt"
        && let Some(code) = run_pbt_replay_cli(store, root, args, out, err)?
    {
        return Ok(code);
    }
    if stage == "ui-fuzz"
        && let Some(code) = run_ui_fuzz_action_cli(store, root, args, as_json, out, err)?
    {
        return Ok(code);
    }
    if stage == "codemods" && has_flag(args, "--apply") {
        let res = verify_store::codemods::run_codemod_gate(root, &store.paths, true);
        for item in &res.blocking {
            writeln!(err, "BLOCK: {item}").map_err(io_err)?;
        }
        return Ok(if res.blocking.is_empty() { 0 } else { 2 });
    }
    let opts = VerifyGateOptions {
        base,
        run_codemods: stage == "gate" || stage == "codemods",
        run_deadcode: stage == "gate" || stage == "deadcode",
        run_formal: stage == "gate" || stage == "formal",
        run_pbt: stage == "gate" || stage == "pbt",
        run_ui_fuzz: stage == "gate" || stage == "ui-fuzz",
        run_contracts: stage == "gate" || stage == "contracts",
        run_replay: stage == "gate" || stage == "replay",
        run_hermetic_ci: stage == "gate" || stage == "hermetic-ci",
        run_mutations: stage == "gate" || stage == "mutate",
        run_rule_evals: stage == "gate" || stage == "rule-evals",
        offload_hosts: Vec::new(),
    };
    let report = run_verify_gate_with_store(store, root, &opts);
    render_gate_report(&report, as_json, out, err)
}

pub fn run(args: &[String], env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        out.write_all(USAGE.as_bytes()).map_err(io_err)?;
        return Ok(0);
    };
    let rest = &args[1..];
    if matches!(sub, "-h" | "--help" | "help") || has_flag(rest, "-h") || has_flag(rest, "--help") {
        out.write_all(USAGE.as_bytes()).map_err(io_err)?;
        return Ok(0);
    }

    let root = repo_root_for(&env.cwd);
    let store = VerifyStore::open(&root)?;
    let as_json = has_flag(rest, "--json");

    match sub {
        "init" | "status" => {
            let hosts = discover_offload_hosts(&[]);
            if as_json {
                let doc = json!({
                    "repo_id": store.repo_id,
                    "store_root": store.paths.root,
                    "formal_tla_ts": store.paths.formal_tla_ts,
                    "formal_tla_py": store.paths.formal_tla_py,
                    "formal_quint": store.paths.formal_quint,
                    "formal_lynx": store.paths.formal_lynx,
                    "pbt_tear": store.paths.pbt_tear,
                    "ui_fuzz": store.paths.ui_fuzz,
                    "profile": store.profile,
                    "offload_hosts": hosts,
                });
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?
                )
                .map_err(io_err)?;
            } else {
                writeln!(out, "repo_id: {}", store.repo_id).map_err(io_err)?;
                writeln!(out, "store:   {}", store.paths.root.display()).map_err(io_err)?;
                writeln!(out, "langs:   {:?}", store.profile.languages).map_err(io_err)?;
                writeln!(out, "kinds:   {:?}", store.profile.archetypes).map_err(io_err)?;
                writeln!(out, "offload: {:?}", hosts).map_err(io_err)?;
            }
            Ok(0)
        }
        "offload" => {
            let hosts = discover_offload_hosts(&[]);
            if as_json {
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&hosts).map_err(|e| e.to_string())?
                )
                .map_err(io_err)?;
            } else if hosts.is_empty() {
                writeln!(out, "No offload hosts configured (falling back to local worktree).").map_err(io_err)?;
            } else {
                for host in hosts {
                    writeln!(out, "{host}").map_err(io_err)?;
                }
            }
            Ok(0)
        }
        "gate" | "codemods" | "deadcode" | "formal" | "pbt" | "ui-fuzz" | "contracts" | "replay" | "hermetic-ci"
        | "mutate" | "rule-evals" => run_single_stage(&store, &root, sub, rest, out, err),
        other => {
            writeln!(err, "ultron verify: unknown subcommand: {other}").map_err(io_err)?;
            err.write_all(USAGE.as_bytes()).map_err(io_err)?;
            Ok(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_help_exits_zero_without_opening_verify_store() {
        let dir = tempfile::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let env = session_core::RunEnv {
            cwd: dir.path().to_path_buf(),
            home: dir.path().to_path_buf(),
            var: std::sync::Arc::new(|_| None),
            package: dir.path().to_path_buf(),
        };
        for argv in [&["pbt", "--help"][..], &["ui-fuzz", "--help"][..], &["gate", "-h"][..]] {
            let args: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = run(&args, &env, &mut out, &mut err).expect("help should not fail");
            assert_eq!(code, 0, "expected exit 0 for {argv:?}");
            assert!(
                String::from_utf8_lossy(&out).contains("Usage: ultron verify"),
                "expected verify usage for {argv:?}"
            );
            assert!(err.is_empty(), "expected empty stderr for {argv:?}");
            assert!(
                !dir.path().join(".ultron").exists(),
                "help must not initialize ~/.ultron/verify for {argv:?}"
            );
        }
    }

    #[test]
    fn ui_fuzz_rejects_conflicting_reproduce_and_shrink_flags() {
        let dir = tempfile::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let store = VerifyStore::open_in(dir.path(), dir.path()).unwrap();
        let args: Vec<String> = ["--reproduce", "web", "--shrink", "web"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_single_stage(&store, dir.path(), "ui-fuzz", &args, &mut out, &mut err)
            .expect("conflicting flags should return exit code 2");
        assert_eq!(code, 2);
        assert!(
            String::from_utf8_lossy(&err).contains("only one of --reproduce or --shrink"),
            "unexpected stderr: {}",
            String::from_utf8_lossy(&err)
        );
    }

    #[test]
    fn ui_fuzz_empty_store_passes_with_json_output() {
        let dir = tempfile::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let store = VerifyStore::open_in(dir.path(), dir.path()).unwrap();
        let args = vec!["--json".to_string()];
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_single_stage(&store, dir.path(), "ui-fuzz", &args, &mut out, &mut err)
            .expect("empty ui-fuzz stage should succeed");
        assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
        let parsed: serde_json::Value = serde_json::from_slice(&out).expect("valid json report");
        assert_eq!(parsed["blocking"].as_array().map(Vec::len), Some(0));
    }
}

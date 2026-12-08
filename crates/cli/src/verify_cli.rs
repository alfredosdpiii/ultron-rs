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
  gate [--base <ref>] [--json]   Run all verification gates (codemods, deadcode, formal, pbt, mutate, rule-evals)
  codemods [--apply]             Run ast-grep codemods from <store>/codemods/sgconfig.yml
  deadcode                       Run full-repo dead-code & dead-export ratchet
  formal [--base <ref>]          Run impacted TLA+/Z3/Alloy/Kani/Lean specs
  pbt                            Run persistent property-based / model-based suites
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
    if matches!(sub, "-h" | "--help" | "help") {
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
        "gate" | "codemods" | "deadcode" | "formal" | "pbt" | "contracts" | "replay" | "hermetic-ci" | "mutate"
        | "rule-evals" => run_single_stage(&store, &root, sub, rest, out, err),
        other => {
            writeln!(err, "ultron verify: unknown subcommand: {other}").map_err(io_err)?;
            err.write_all(USAGE.as_bytes()).map_err(io_err)?;
            Ok(2)
        }
    }
}

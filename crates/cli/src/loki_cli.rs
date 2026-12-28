//! `ultron loki`: in-process access to Loki pre-PR gates, attestations, repo conventions, event logs, and file leases.

use crate::Env;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const USAGE: &str = "\
Usage: ultron loki <subcommand> [options]

Subcommands:
  pre-pr [--base <ref>] [--warn-loc N] [--max-loc N] [--max-files N] [--run-ci] [--stress-tests] [--json]
      Run Loki pre-PR checks and write pre-pr-attestation.json on pass.
  attest [--verify <path>] [--out <path>] [--key <secret>] [--base <ref>] [--json]
      Build or verify a Loki DSSE Proof-of-Guardrail attestation envelope.
  conventions [--json] [FILE ...]
      Mine and report repository co-change and error conventions.
  explain [--limit N]
      Show recent Loki guardrail events.
  leases [list [--json] | claim [--session <id>] [--ttl N] <paths...> | release [--session <id>] [paths...]]
      Inspect, claim, or release advisory multi-agent file leases.
";

struct Runner<'a> {
    env: &'a Env,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
}

struct PrePrArgs {
    base: Option<String>,
    warn_loc: usize,
    block_loc: usize,
    block_files: usize,
    run_ci: bool,
    stress_tests: bool,
    as_json: bool,
}

impl Default for PrePrArgs {
    fn default() -> Self {
        Self {
            base: None,
            warn_loc: loki::pre_pr::DEFAULT_WARN_LOC,
            block_loc: loki::pre_pr::DEFAULT_BLOCK_LOC,
            block_files: loki::pre_pr::DEFAULT_BLOCK_FILES,
            run_ci: false,
            stress_tests: false,
            as_json: false,
        }
    }
}

#[derive(Default)]
struct AttestArgs {
    verify_path: Option<String>,
    out_path: Option<String>,
    key: Option<String>,
    base: Option<String>,
    as_json: bool,
}

struct LeaseArgs {
    session_id: String,
    ttl: u64,
    paths: Vec<String>,
}

fn io_err(error: std::io::Error) -> String {
    error.to_string()
}

fn git_value(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}

fn default_base(root: &Path) -> String {
    git_value(root, &["merge-base", "HEAD", "origin/HEAD"]).unwrap_or_else(|| "HEAD".into())
}

fn changed_files(root: &Path, base: &str) -> Vec<String> {
    let Some(raw) = git_value(root, &["diff", "--name-only", base]) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn resolve_path(cwd: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn split_flag<'a>(args: &'a [String], index: &mut usize) -> (&'a str, Option<&'a str>) {
    let arg = args[*index].as_str();
    match arg.split_once('=') {
        Some((flag, val)) => (flag, Some(val)),
        None => (arg, None),
    }
}

fn take_value<'a>(
    args: &'a [String],
    index: &mut usize,
    flag: &str,
    inline: Option<&'a str>,
) -> Result<&'a str, String> {
    if let Some(val) = inline {
        return Ok(val);
    }
    let Some(next) = args.get(*index + 1) else {
        return Err(format!("missing value for `{flag}`"));
    };
    *index += 1;
    Ok(next.as_str())
}

fn parse_usize(raw: &str, flag: &str) -> Result<usize, String> {
    raw.parse::<usize>()
        .map_err(|_| format!("invalid integer for `{flag}`: {raw}"))
}

fn parse_pre_pr_args(args: &[String]) -> Result<PrePrArgs, String> {
    let mut parsed = PrePrArgs::default();
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(args, &mut i);
        match flag {
            "--base" => parsed.base = Some(take_value(args, &mut i, flag, inline)?.to_string()),
            "--warn-loc" => parsed.warn_loc = parse_usize(take_value(args, &mut i, flag, inline)?, flag)?,
            "--max-loc" => parsed.block_loc = parse_usize(take_value(args, &mut i, flag, inline)?, flag)?,
            "--max-files" => parsed.block_files = parse_usize(take_value(args, &mut i, flag, inline)?, flag)?,
            "--run-ci" => parsed.run_ci = true,
            "--stress-tests" => parsed.stress_tests = true,
            "--json" => parsed.as_json = true,
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    Ok(parsed)
}

fn parse_attest_args(args: &[String]) -> Result<AttestArgs, String> {
    let mut parsed = AttestArgs::default();
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(args, &mut i);
        match flag {
            "--verify" => parsed.verify_path = Some(take_value(args, &mut i, flag, inline)?.to_string()),
            "--out" | "--output" => parsed.out_path = Some(take_value(args, &mut i, flag, inline)?.to_string()),
            "--key" => parsed.key = Some(take_value(args, &mut i, flag, inline)?.to_string()),
            "--base" => parsed.base = Some(take_value(args, &mut i, flag, inline)?.to_string()),
            "--json" => parsed.as_json = true,
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    Ok(parsed)
}

fn parse_lease_args(args: &[String], allow_ttl: bool) -> Result<LeaseArgs, String> {
    let mut parsed = LeaseArgs {
        session_id: "default".into(),
        ttl: loki::leases::DEFAULT_LEASE_TTL_SECS,
        paths: Vec::new(),
    };
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(args, &mut i);
        match flag {
            "--session" => parsed.session_id = take_value(args, &mut i, flag, inline)?.to_string(),
            "--ttl" if allow_ttl => {
                let raw = take_value(args, &mut i, flag, inline)?;
                parsed.ttl = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid integer for `--ttl`: {raw}"))?;
            }
            other if other.starts_with('-') => return Err(format!("unknown argument: {other}")),
            path => parsed.paths.push(path.to_string()),
        }
        i += 1;
    }
    Ok(parsed)
}

fn write_pre_pr_attestation(root: &Path, targets: &[String], warning_count: usize) -> Result<(), String> {
    let Some(git_dir) = host::loki_guard::git_dir_for(root) else {
        return Ok(());
    };
    let (git_head, subject_sha256) = loki::attest::git_subject_digest(root);
    let policy_bundle_sha256 = loki::attest::policy_bundle_sha256(root);
    let input = loki::attest::AttestInput {
        subject_name: "ultron-pre-pr".into(),
        subject_sha256,
        git_head,
        policy_bundle_sha256,
        blocking_count: 0,
        warning_count,
        targets: targets.to_vec(),
        passed: true,
    };
    let envelope = loki::attest::build_envelope(&input, None);
    let dest = git_dir.join("ultron-review/pre-pr-attestation.json");
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(io_err)?;
    }
    let text = serde_json::to_string_pretty(&envelope).map_err(|e| e.to_string())?;
    std::fs::write(dest, format!("{text}\n")).map_err(io_err)
}

pub fn run(args: &[String], env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32, String> {
    let mut runner = Runner { env, out, err };
    runner.dispatch(args)
}

impl Runner<'_> {
    fn root(&self) -> PathBuf {
        host::loki_guard::git_root(&self.env.cwd).unwrap_or_else(|| self.env.cwd.clone())
    }

    fn write_json(&mut self, value: &Value) -> Result<(), String> {
        let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
        writeln!(self.out, "{text}").map_err(io_err)
    }

    fn dispatch(&mut self, args: &[String]) -> Result<i32, String> {
        let Some(sub) = args.first().map(String::as_str) else {
            self.out.write_all(USAGE.as_bytes()).map_err(io_err)?;
            return Ok(1);
        };
        let rest = &args[1..];
        match sub {
            "-h" | "--help" | "help" => {
                self.out.write_all(USAGE.as_bytes()).map_err(io_err)?;
                Ok(0)
            }
            "pre-pr" => self.pre_pr(rest),
            "attest" => self.attest(rest),
            "conventions" => self.conventions(rest),
            "explain" => self.explain(rest),
            "leases" => self.leases(rest),
            other => {
                writeln!(self.err, "ultron loki: unknown subcommand: {other}").map_err(io_err)?;
                self.err.write_all(USAGE.as_bytes()).map_err(io_err)?;
                Ok(2)
            }
        }
    }

    fn pre_pr(&mut self, args: &[String]) -> Result<i32, String> {
        if args.iter().any(|a| a == "-h" || a == "--help") {
            writeln!(
                self.out,
                "Usage: ultron loki pre-pr [--base <ref>] [--warn-loc N] [--max-loc N] [--max-files N] [--run-ci] [--stress-tests] [--json]"
            )
            .map_err(io_err)?;
            return Ok(0);
        }
        let parsed = match parse_pre_pr_args(args) {
            Ok(parsed) => parsed,
            Err(msg) => {
                writeln!(self.err, "ultron loki pre-pr: {msg}").map_err(io_err)?;
                return Ok(2);
            }
        };
        let root = self.root();
        let base = parsed.base.unwrap_or_else(|| default_base(&root));
        let opts = loki::pre_pr::PrePrOptions {
            base: base.clone(),
            warn_loc: parsed.warn_loc,
            block_loc: parsed.block_loc,
            block_files: parsed.block_files,
            run_ci: parsed.run_ci,
            stress_tests: parsed.stress_tests,
        };
        let report = verify_store::hermetic::run_loki_pre_pr(&root, &opts);
        if report.passed() {
            let targets = changed_files(&root, &base);
            write_pre_pr_attestation(&root, &targets, report.warnings.len())?;
        }
        self.render_pre_pr(&report, parsed.as_json)?;
        Ok(if report.passed() { 0 } else { 2 })
    }

    fn render_pre_pr(&mut self, report: &loki::pre_pr::PrePrReport, as_json: bool) -> Result<(), String> {
        if as_json {
            let doc = json!({
                "passed": report.passed(),
                "changed_files": report.changed_files,
                "total_loc": report.total_loc,
                "tree_sha256": report.tree_sha256,
                "blocking": report.blocking,
                "warnings": report.warnings,
                "not_checked": report.not_checked,
            });
            return self.write_json(&doc);
        }
        for item in &report.blocking {
            writeln!(self.err, "BLOCK: {item}").map_err(io_err)?;
        }
        for item in &report.warnings {
            writeln!(self.err, "WARN: {item}").map_err(io_err)?;
        }
        for item in &report.not_checked {
            let prefix = if item.starts_with("NOT CHECKED") {
                ""
            } else {
                "NOT CHECKED: "
            };
            writeln!(self.err, "{prefix}{item}").map_err(io_err)?;
        }
        let short_tree = &report.tree_sha256[..report.tree_sha256.len().min(12)];
        if report.passed() {
            writeln!(
                self.out,
                "loki pre-pr PASSED ({} files, {} LOC, tree={short_tree})",
                report.changed_files, report.total_loc
            )
            .map_err(io_err)
        } else {
            writeln!(
                self.err,
                "loki pre-pr FAILED ({} blocking, {} files, {} LOC, tree={short_tree})",
                report.blocking.len(),
                report.changed_files,
                report.total_loc
            )
            .map_err(io_err)
        }
    }

    fn attest(&mut self, args: &[String]) -> Result<i32, String> {
        if args.iter().any(|a| a == "-h" || a == "--help") {
            writeln!(
                self.out,
                "Usage: ultron loki attest [--verify <path>] [--out <path>] [--key <secret>] [--base <ref>] [--json]"
            )
            .map_err(io_err)?;
            return Ok(0);
        }
        let parsed = match parse_attest_args(args) {
            Ok(parsed) => parsed,
            Err(msg) => {
                writeln!(self.err, "ultron loki attest: {msg}").map_err(io_err)?;
                return Ok(2);
            }
        };
        let key_owned = parsed.key.clone().or_else(|| (self.env.var)("LOKI_ATTEST_KEY"));
        let key_bytes = key_owned.as_deref().map(str::as_bytes);
        let root = self.root();

        if let Some(raw_path) = parsed.verify_path {
            let target = resolve_path(&self.env.cwd, &raw_path);
            return self.verify_attestation(&root, &target, key_bytes, parsed.as_json);
        }
        self.build_attestation(&root, &parsed, key_bytes)
    }

    fn build_attestation(&mut self, root: &Path, parsed: &AttestArgs, key_bytes: Option<&[u8]>) -> Result<i32, String> {
        let base = parsed.base.clone().unwrap_or_else(|| default_base(root));
        let report = verify_store::hermetic::run_loki_pre_pr(
            root,
            &loki::pre_pr::PrePrOptions {
                base: base.clone(),
                warn_loc: loki::pre_pr::DEFAULT_WARN_LOC,
                block_loc: loki::pre_pr::DEFAULT_BLOCK_LOC,
                block_files: loki::pre_pr::DEFAULT_BLOCK_FILES,
                run_ci: false,
                stress_tests: false,
            },
        );
        let envelope = build_pre_pr_envelope(root, &base, &report, key_bytes);
        let rendered = serde_json::to_string_pretty(&envelope).map_err(|e| e.to_string())?;
        if let Some(raw_out) = parsed.out_path.as_deref() {
            let dest = resolve_path(&self.env.cwd, raw_out);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(io_err)?;
            }
            std::fs::write(&dest, format!("{rendered}\n")).map_err(io_err)?;
            if parsed.as_json {
                writeln!(self.out, "{rendered}").map_err(io_err)?;
            } else {
                writeln!(self.out, "Wrote attestation to {}", dest.display()).map_err(io_err)?;
            }
        } else {
            writeln!(self.out, "{rendered}").map_err(io_err)?;
        }
        Ok(if report.passed() { 0 } else { 2 })
    }

    fn verify_attestation(
        &mut self,
        root: &Path,
        path: &Path,
        key_bytes: Option<&[u8]>,
        as_json: bool,
    ) -> Result<i32, String> {
        let envelope = match load_envelope(path) {
            Ok(env) => env,
            Err(msg) => {
                writeln!(self.err, "ultron loki attest: {msg}").map_err(io_err)?;
                return Ok(2);
            }
        };
        let expected_policy = loki::attest::policy_bundle_sha256(root);
        match loki::attest::verify_envelope(&envelope, key_bytes, Some(&expected_policy)) {
            Ok(verified) => {
                if as_json {
                    self.write_json(&json!({
                        "verified": true,
                        "subject_name": verified.subject_name,
                        "subject_sha256": verified.subject_sha256,
                        "policy_bundle_sha256": verified.policy_bundle_sha256,
                        "engine_sha256": verified.engine_sha256,
                        "passed": verified.passed,
                        "blocking_count": verified.blocking_count,
                        "warning_count": verified.warning_count,
                    }))?;
                } else {
                    writeln!(
                        self.out,
                        "VERIFIED Proof-of-Guardrail: subject={} policy={} warnings={}",
                        verified.subject_sha256, verified.policy_bundle_sha256, verified.warning_count
                    )
                    .map_err(io_err)?;
                }
                Ok(0)
            }
            Err(reason) => {
                if as_json {
                    self.write_json(&json!({ "verified": false, "error": reason }))?;
                } else {
                    writeln!(self.err, "ultron loki attest: FAILED: {reason}").map_err(io_err)?;
                }
                Ok(2)
            }
        }
    }

    fn conventions(&mut self, args: &[String]) -> Result<i32, String> {
        if args.iter().any(|a| a == "-h" || a == "--help") {
            writeln!(self.out, "Usage: ultron loki conventions [--json] [FILE ...]").map_err(io_err)?;
            return Ok(0);
        }
        let mut as_json = false;
        let mut query_files = Vec::new();
        for arg in args {
            if arg == "--json" {
                as_json = true;
            } else if arg.starts_with('-') {
                writeln!(self.err, "ultron loki conventions: unknown argument: {arg}").map_err(io_err)?;
                return Ok(2);
            } else {
                query_files.push(arg.clone());
            }
        }
        let root = self.root();
        let commits = loki::conventions::load_repo_commits(&root, 400);
        let rules = loki::conventions::tarmaq_query(&commits, &query_files, 8);
        let sources = loki::conventions::load_tracked_sources(&root);
        let conventions = loki::conventions::mine_error_conventions(&sources);
        writeln!(
            self.out,
            "{}",
            loki::conventions::format_report(&rules, &conventions, as_json)
        )
        .map_err(io_err)?;
        Ok(0)
    }

    fn explain(&mut self, args: &[String]) -> Result<i32, String> {
        if args.iter().any(|a| a == "-h" || a == "--help") {
            writeln!(self.out, "Usage: ultron loki explain [--limit N]").map_err(io_err)?;
            return Ok(0);
        }
        let limit = match parse_explain_limit(args) {
            Ok(limit) => limit,
            Err(msg) => {
                writeln!(self.err, "ultron loki explain: {msg}").map_err(io_err)?;
                return Ok(2);
            }
        };
        match loki::shell::explain(&self.root(), limit) {
            Ok(lines) => {
                for line in lines {
                    writeln!(self.out, "{line}").map_err(io_err)?;
                }
                Ok(0)
            }
            Err(reason) => {
                writeln!(self.err, "ultron loki explain: {reason}").map_err(io_err)?;
                Ok(2)
            }
        }
    }

    fn leases(&mut self, args: &[String]) -> Result<i32, String> {
        let root = self.root();
        match args.first().map(String::as_str) {
            Some("-h" | "--help") => {
                writeln!(
                    self.out,
                    "Usage: ultron loki leases [list [--json] | claim [--session <id>] [--ttl N] <paths...> | release [--session <id>] [paths...]]"
                )
                .map_err(io_err)?;
                Ok(0)
            }
            None => self.leases_list(&root, &[]),
            Some("list") => self.leases_list(&root, &args[1..]),
            Some("claim") => self.leases_claim(&root, &args[1..]),
            Some("release") => self.leases_release(&root, &args[1..]),
            Some(other) => {
                writeln!(self.err, "ultron loki leases: unknown action: {other}").map_err(io_err)?;
                Ok(2)
            }
        }
    }

    fn leases_list(&mut self, root: &Path, args: &[String]) -> Result<i32, String> {
        let as_json = args.iter().any(|a| a == "--json");
        let leases = loki::leases::list_active_leases(root);
        if as_json {
            let items: Vec<Value> = leases
                .iter()
                .map(|l| json!({ "path": l.path, "session_id": l.session_id, "expires_at": l.expires_at }))
                .collect();
            self.write_json(&Value::Array(items))?;
            return Ok(0);
        }
        if leases.is_empty() {
            writeln!(self.out, "No active leases.").map_err(io_err)?;
            return Ok(0);
        }
        for lease in leases {
            writeln!(
                self.out,
                "{} (session={}, expires={})",
                lease.path, lease.session_id, lease.expires_at
            )
            .map_err(io_err)?;
        }
        Ok(0)
    }

    fn leases_claim(&mut self, root: &Path, args: &[String]) -> Result<i32, String> {
        let parsed = match parse_lease_args(args, true) {
            Ok(parsed) => parsed,
            Err(msg) => {
                writeln!(self.err, "ultron loki leases claim: {msg}").map_err(io_err)?;
                return Ok(2);
            }
        };
        if parsed.paths.is_empty() {
            writeln!(self.err, "ultron loki leases claim: at least one path is required").map_err(io_err)?;
            return Ok(2);
        }
        match loki::leases::claim_paths(root, &parsed.session_id, &parsed.paths, parsed.ttl) {
            Ok(claimed) => {
                writeln!(
                    self.out,
                    "Claimed {} lease(s) for session `{}`.",
                    claimed.len(),
                    parsed.session_id
                )
                .map_err(io_err)?;
                Ok(0)
            }
            Err(reason) => {
                writeln!(self.err, "{reason}").map_err(io_err)?;
                Ok(2)
            }
        }
    }

    fn leases_release(&mut self, root: &Path, args: &[String]) -> Result<i32, String> {
        let parsed = match parse_lease_args(args, false) {
            Ok(parsed) => parsed,
            Err(msg) => {
                writeln!(self.err, "ultron loki leases release: {msg}").map_err(io_err)?;
                return Ok(2);
            }
        };
        match loki::leases::release_paths(root, &parsed.session_id, &parsed.paths) {
            Ok(removed) => {
                writeln!(
                    self.out,
                    "Released {removed} lease(s) for session `{}`.",
                    parsed.session_id
                )
                .map_err(io_err)?;
                Ok(0)
            }
            Err(reason) => {
                writeln!(self.err, "{reason}").map_err(io_err)?;
                Ok(2)
            }
        }
    }
}

fn load_envelope(path: &Path) -> Result<Value, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("could not read `{}`: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("invalid JSON in `{}`: {e}", path.display()))
}

fn parse_explain_limit(args: &[String]) -> Result<i64, String> {
    let mut limit = 20_i64;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(args, &mut i);
        if flag != "--limit" {
            return Err(format!("unknown argument: {flag}"));
        }
        let raw = take_value(args, &mut i, flag, inline)?;
        limit = raw
            .parse::<i64>()
            .map_err(|_| format!("invalid integer for `--limit`: {raw}"))?;
        i += 1;
    }
    Ok(limit)
}

fn build_pre_pr_envelope(
    root: &Path,
    base: &str,
    report: &loki::pre_pr::PrePrReport,
    key_bytes: Option<&[u8]>,
) -> Value {
    let (git_head, subject_sha256) = loki::attest::git_subject_digest(root);
    let input = loki::attest::AttestInput {
        subject_name: "ultron-pre-pr".into(),
        subject_sha256,
        git_head,
        policy_bundle_sha256: loki::attest::policy_bundle_sha256(root),
        blocking_count: report.blocking.len(),
        warning_count: report.warnings.len(),
        targets: changed_files(root, base),
        passed: report.passed(),
    };
    loki::attest::build_envelope(&input, key_bytes)
}

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Env;

pub fn run(args: &[String], env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Option<Result<i32, String>> {
    Some(run_inner(args, env, out, err))
}

fn run_inner(args: &[String], env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32, String> {
    let repo_root = parse_flag_value(args, "--repo").map_or_else(|| env.cwd.clone(), PathBuf::from);
    let agent_dir = env.agent_dir();
    let ctx = CliCtx {
        repo_root: &repo_root,
        agent_dir: &agent_dir,
        as_json: args.iter().any(|arg| arg == "--json"),
    };

    match args.first().map_or("open", String::as_str) {
        "scan" => run_scan(ctx.repo_root, ctx.agent_dir, ctx.as_json, out),
        "diff" => {
            let range = args.get(1).map_or("HEAD~1..HEAD", String::as_str);
            let (base, head) = range.split_once("..").unwrap_or(("HEAD~1", range));
            run_diff(ctx.repo_root, ctx.agent_dir, base, head, ctx.as_json, out)
        }
        "capture" => run_capture(ctx.repo_root, ctx.agent_dir, ctx.as_json, out),
        "ael" => run_ael(&args[1..], &ctx, out, err),
        "projections" => run_projections(&args[1..], &ctx, out, err),
        "serve" => run_serve(&args[1..], &ctx, &env.cwd, out),
        "open" | "--repo" => launch_desktop(ctx.repo_root, out, err),
        "--help" | "-h" | "help" => {
            let _ = writeln!(
                out,
                "Usage: ultron workbench [open|serve [--bind <addr:port>] [--host <ip>] [--port <n>] [--tailnet] [--dist <dir>]|scan|diff <base..head>|capture|ael [check|init]|projections [show|compare|diff [<base..head>] [--base <rev>] [--head <rev>]] [--kind <kind>]] [--repo <path>] [--json]"
            );
            Ok(0)
        }
        other => {
            let _ = writeln!(
                err,
                "Unknown workbench subcommand `{other}`. Try `ultron workbench --help`."
            );
            Ok(2)
        }
    }
}

fn run_scan(repo_root: &Path, agent_dir: &Path, as_json: bool, out: &mut dyn Write) -> Result<i32, String> {
    let snapshot = workbench::scan_repo(repo_root, agent_dir, true).map_err(|e| e.to_string())?;
    if as_json {
        let text = serde_json::to_string_pretty(&snapshot).map_err(|e| e.to_string())?;
        let _ = writeln!(out, "{text}");
        return Ok(0);
    }
    let _ = writeln!(
        out,
        "Ultron Workbench: {} ({} {})",
        snapshot.repo_name,
        snapshot.branch,
        if snapshot.is_dirty { "dirty" } else { "clean" }
    );
    let _ = writeln!(
        out,
        "  Components: {} | Edges: {} | Violations: {} | Cycles: {} | FSMs: {} | Invariants: {} | Overlays: {}",
        snapshot.health.component_count,
        snapshot.health.edge_count,
        snapshot.health.violation_count,
        snapshot.health.cycle_count,
        snapshot.health.state_machine_count,
        snapshot.health.invariant_count,
        snapshot.health.overlay_count
    );
    Ok(i32::from(!snapshot.health.all_checks_pass))
}

fn run_diff(
    repo_root: &Path,
    agent_dir: &Path,
    base: &str,
    head: &str,
    as_json: bool,
    out: &mut dyn Write,
) -> Result<i32, String> {
    let delta = workbench::diff_revisions(repo_root, agent_dir, base, head).map_err(|e| e.to_string())?;
    if as_json {
        let text = serde_json::to_string_pretty(&delta).map_err(|e| e.to_string())?;
        let _ = writeln!(out, "{text}");
        return Ok(0);
    }
    let _ = writeln!(out, "Revision diff {base}..{head}:");
    let _ = writeln!(
        out,
        "  Changed files: {} | Touched components: {} | +Edges: {} | -Edges: {} | New violations: {} | Impacted invariants: {}",
        delta.changed_files.len(),
        delta.touched_components.len(),
        delta.added_edges.len(),
        delta.removed_edges.len(),
        delta.new_violations.len(),
        delta.impacted_invariants.len()
    );
    Ok(i32::from(!delta.new_violations.is_empty()))
}

fn run_capture(repo_root: &Path, agent_dir: &Path, as_json: bool, out: &mut dyn Write) -> Result<i32, String> {
    let script = repo_root.join("apps/workbench/capture/flashwright-capture.mjs");
    let script_opt = script.exists().then_some(script.as_path());
    let entries = workbench::capture_overlays(repo_root, agent_dir, script_opt).map_err(|e| e.to_string())?;
    if as_json {
        let text = serde_json::to_string_pretty(&entries).map_err(|e| e.to_string())?;
        let _ = writeln!(out, "{text}");
    } else {
        let _ = writeln!(out, "Captured {} overlay(s).", entries.len());
    }
    Ok(0)
}

fn launch_desktop(repo_root: &Path, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32, String> {
    let candidate = repo_root.join("apps/workbench/src-tauri/target/release/ultron-workbench-app");
    let binary = if candidate.exists() {
        candidate
    } else {
        PathBuf::from("ultron-workbench-app")
    };
    match Command::new(&binary).arg("--repo").arg(repo_root).spawn() {
        Ok(_) => {
            let _ = writeln!(out, "Launched Ultron Workbench for {}", repo_root.display());
            Ok(0)
        }
        Err(_) => {
            let _ = writeln!(
                err,
                "Desktop binary not built yet. Run `pnpm --dir apps/workbench tauri dev` or `ultron workbench scan`."
            );
            Ok(1)
        }
    }
}

struct CliCtx<'a> {
    repo_root: &'a Path,
    agent_dir: &'a Path,
    as_json: bool,
}

fn is_help_request(args: &[String]) -> bool {
    args.iter().any(|arg| matches!(arg.as_str(), "-h" | "--help")) || args.first().is_some_and(|arg| arg == "help")
}

fn run_ael(sub_args: &[String], ctx: &CliCtx<'_>, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32, String> {
    if is_help_request(sub_args) {
        let _ = writeln!(out, "Usage: ultron workbench ael [check|init] [--repo <path>] [--json]");
        return Ok(0);
    }

    let action = sub_args
        .first()
        .map(String::as_str)
        .filter(|s| !s.starts_with('-'))
        .unwrap_or("check");

    let snapshot = match action {
        "init" => workbench::draft_and_save_ael(ctx.repo_root, ctx.agent_dir).map_err(|e| e.to_string())?,
        "check" => workbench::scan_repo(ctx.repo_root, ctx.agent_dir, false).map_err(|e| e.to_string())?,
        other => {
            let _ = writeln!(
                err,
                "Unknown `workbench ael` subcommand `{other}`. Expected `check` or `init`."
            );
            return Ok(2);
        }
    };

    let Some(ael) = snapshot.ael else {
        let _ = writeln!(err, "No AEL audit summary produced.");
        return Ok(1);
    };

    if ctx.as_json {
        let text = serde_json::to_string_pretty(&ael).map_err(|e| e.to_string())?;
        let _ = writeln!(out, "{text}");
    } else {
        let mode_label = if ael.spec_present { "committed" } else { "synthesized" };
        let _ = writeln!(out, "AEL Spec ({mode_label}): {}", ael.spec_path);
        let _ = writeln!(
            out,
            "  Entities: {} | Owned files: {}/{} | Owned public symbols: {}/{} | Diagnostics: {}",
            ael.entities.len(),
            ael.owned_files,
            ael.total_files,
            ael.owned_public_symbols,
            ael.total_public_symbols,
            ael.diagnostics.len()
        );
        for diag in &ael.diagnostics {
            let _ = writeln!(out, "  [{}] {:?}: {}", diag.severity, diag.kind, diag.message);
        }
    }

    Ok(i32::from(ael.diagnostics.iter().any(|d| d.severity == "error")))
}

fn run_projections(
    sub_args: &[String],
    ctx: &CliCtx<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, String> {
    if is_help_request(sub_args) {
        let _ = writeln!(
            out,
            "Usage: ultron workbench projections [show|compare|diff [<base..head>] [--base <rev>] [--head <rev>]] [--kind <kind>] [--repo <path>] [--json]"
        );
        return Ok(0);
    }

    let kind_filter = match parse_projection_kind_flag(sub_args) {
        Ok(k) => k,
        Err(msg) => {
            let _ = writeln!(err, "{msg}");
            return Ok(2);
        }
    };
    let action = sub_args
        .first()
        .map(String::as_str)
        .filter(|s| !s.starts_with('-'))
        .unwrap_or("show");

    match action {
        "show" => run_projections_show(ctx, kind_filter, out),
        "compare" | "diff" => {
            let range = resolve_projection_range(&sub_args[1..]);
            run_projections_compare(ctx, &range, kind_filter, out)
        }
        other => {
            let _ = writeln!(
                err,
                "Unknown `workbench projections` subcommand `{other}`. Expected `show`, `compare`, or `diff`."
            );
            Ok(2)
        }
    }
}

fn resolve_projection_range(args: &[String]) -> String {
    let base_flag = parse_flag_value(args, "--base");
    let head_flag = parse_flag_value(args, "--head");
    if base_flag.is_some() || head_flag.is_some() {
        let base = base_flag.unwrap_or_else(|| "HEAD~1".to_string());
        let head = head_flag.unwrap_or_else(|| "HEAD".to_string());
        return format!("{base}..{head}");
    }

    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if matches!(arg, "--repo" | "--kind" | "--base" | "--head") {
            idx += 2;
            continue;
        }
        if !arg.starts_with('-') {
            return arg.to_string();
        }
        idx += 1;
    }
    "HEAD~1..HEAD".to_string()
}

fn parse_projection_kind_flag(sub_args: &[String]) -> Result<Option<workbench::projections::ProjectionKind>, String> {
    let Some(raw) = parse_flag_value(sub_args, "--kind") else {
        return Ok(None);
    };
    workbench::projections::ProjectionKind::from_str_opt(&raw).map(Some).ok_or_else(|| {
        format!(
            "Unknown projection kind `{raw}`. Expected one of: architecture, public_api, ael_spec, state_and_flows, ci_and_verify."
        )
    })
}

fn run_projections_show(
    ctx: &CliCtx<'_>,
    kind_filter: Option<workbench::projections::ProjectionKind>,
    out: &mut dyn Write,
) -> Result<i32, String> {
    let snapshot = workbench::scan_repo(ctx.repo_root, ctx.agent_dir, false).map_err(|e| e.to_string())?;
    let items: Vec<_> = snapshot
        .projections
        .into_iter()
        .filter(|p| kind_filter.is_none_or(|k| p.kind == k))
        .collect();
    if ctx.as_json {
        let text = serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?;
        let _ = writeln!(out, "{text}");
    } else {
        for proj in &items {
            let _ = writeln!(
                out,
                "[{}] {} ({}) — {} entities, {} relations",
                proj.kind.as_str(),
                proj.title,
                proj.revision,
                proj.entities.len(),
                proj.relations.len()
            );
        }
    }
    Ok(0)
}

fn run_projections_compare(
    ctx: &CliCtx<'_>,
    range: &str,
    kind_filter: Option<workbench::projections::ProjectionKind>,
    out: &mut dyn Write,
) -> Result<i32, String> {
    let (base, head) = range.split_once("..").unwrap_or(("HEAD~1", range));
    let comparisons = match kind_filter {
        Some(kind) => vec![
            workbench::compare_projection(ctx.repo_root, ctx.agent_dir, base, head, kind).map_err(|e| e.to_string())?,
        ],
        None => {
            workbench::diff_revisions(ctx.repo_root, ctx.agent_dir, base, head)
                .map_err(|e| e.to_string())?
                .projections
        }
    };
    if ctx.as_json {
        let text = serde_json::to_string_pretty(&comparisons).map_err(|e| e.to_string())?;
        let _ = writeln!(out, "{text}");
    } else {
        for cmp in &comparisons {
            print_projection_comparison(cmp, out);
        }
    }
    let any_failed = comparisons.iter().any(|c| c.rules.iter().any(|r| !r.passed));
    Ok(i32::from(any_failed))
}

fn print_projection_comparison(cmp: &workbench::projections::ProjectionComparison, out: &mut dyn Write) {
    let s = &cmp.summary;
    let _ = writeln!(
        out,
        "[{}] {} ({}..{}): +{} -{} ~{} renamed:{} unchanged:{} | edges +{} -{}",
        cmp.kind.as_str(),
        cmp.title,
        cmp.base_rev,
        cmp.head_rev,
        s.added,
        s.removed,
        s.modified,
        s.renamed,
        s.unchanged,
        s.added_relations,
        s.removed_relations
    );
    for rule in &cmp.rules {
        let mark = if rule.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(out, "  [{mark}] {}: {}", rule.rule_id, rule.message);
    }
}

const DEFAULT_SERVE_HOST: &str = "127.0.0.1";
const DEFAULT_SERVE_PORT: u16 = 4173;

#[derive(Debug, PartialEq, Eq)]
struct ServeOptions {
    bind_addr: String,
    dist_override: Option<PathBuf>,
}

fn run_serve(args: &[String], ctx: &CliCtx<'_>, cwd: &Path, out: &mut dyn Write) -> Result<i32, String> {
    if args.iter().any(|arg| matches!(arg.as_str(), "--help" | "-h" | "help")) {
        writeln!(
            out,
            "Usage: ultron workbench serve [--repo <path>] [--bind <addr:port>] [--host <ip>] [--port <n>] [--tailnet] [--dist <dir>]"
        )
        .map_err(|e| e.to_string())?;
        return Ok(0);
    }

    let opts = parse_serve_options(args, resolve_tailscale_ipv4)?;
    let dist_dir = resolve_dist_dir(opts.dist_override.as_deref(), cwd, ctx.repo_root)?;

    writeln!(
        out,
        "Ultron Workbench serving {} at http://{}",
        ctx.repo_root.display(),
        opts.bind_addr
    )
    .map_err(|e| e.to_string())?;
    out.flush().map_err(|e| e.to_string())?;

    workbench::serve::serve(workbench::serve::ServeConfig {
        bind_addr: opts.bind_addr,
        default_repo: ctx.repo_root.to_path_buf(),
        agent_dir: ctx.agent_dir.to_path_buf(),
        dist_dir,
    })
    .map_err(|e| e.to_string())?;
    Ok(0)
}

fn parse_serve_options(args: &[String], tailnet_ip: fn() -> Result<String, String>) -> Result<ServeOptions, String> {
    let port = match parse_flag_value(args, "--port") {
        Some(raw) => raw
            .parse::<u16>()
            .map_err(|_| format!("invalid --port value `{raw}` (expected 0..=65535)"))?,
        None => DEFAULT_SERVE_PORT,
    };

    let bind_addr = if let Some(bind) = parse_flag_value(args, "--bind") {
        bind
    } else {
        let host = if let Some(host) = parse_flag_value(args, "--host") {
            host
        } else if args.iter().any(|arg| arg == "--tailnet") {
            tailnet_ip()?
        } else {
            DEFAULT_SERVE_HOST.to_string()
        };
        format_host_port(&host, port)
    };

    Ok(ServeOptions {
        bind_addr,
        dist_override: parse_flag_value(args, "--dist").map(PathBuf::from),
    })
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn resolve_tailscale_ipv4() -> Result<String, String> {
    let output = Command::new("tailscale")
        .args(["ip", "-4"])
        .output()
        .map_err(|err| format!("failed to run `tailscale ip -4`: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("`tailscale ip -4` failed: {}", stderr.trim()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "`tailscale ip -4` returned no IPv4 address".to_string())
}

fn resolve_dist_dir(explicit: Option<&Path>, cwd: &Path, repo_root: &Path) -> Result<PathBuf, String> {
    if let Some(dir) = explicit {
        if dir.join("index.html").is_file() {
            return Ok(dir.to_path_buf());
        }
        return Err(format!(
            "Workbench dist directory `{}` is missing `index.html`. Build it with `cd apps/workbench && pnpm build`.",
            dir.display()
        ));
    }

    let mut candidates = vec![cwd.join("apps/workbench/dist"), repo_root.join("apps/workbench/dist")];
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(5) {
            candidates.push(ancestor.join("apps/workbench/dist"));
        }
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/workbench/dist"));

    for candidate in candidates {
        if candidate.join("index.html").is_file() {
            return Ok(candidate);
        }
    }

    Err(
        "Could not locate `apps/workbench/dist/index.html`. Build the frontend with `cd apps/workbench && pnpm build` or pass `--dist <dir>`."
            .to_string(),
    )
}

fn parse_flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find_map(|pair| if pair[0] == flag { Some(pair[1].clone()) } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_env(cwd: PathBuf) -> Env {
        session_core::RunEnv {
            cwd: cwd.clone(),
            home: cwd.clone(),
            var: std::sync::Arc::new(|_| None),
            package: cwd,
        }
    }

    #[test]
    fn help_subcommands_return_zero_without_scanning_cwd() {
        let env = test_env(PathBuf::from("/nonexistent-workbench-cli-test-path"));
        for argv in [
            &["ael", "--help"][..],
            &["ael", "-h"][..],
            &["ael", "help"][..],
            &["projections", "--help"][..],
            &["projections", "-h"][..],
            &["projections", "help"][..],
            &["projections", "diff", "--help"][..],
        ] {
            let args: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = run(&args, &env, &mut out, &mut err)
                .expect("dispatch")
                .expect("help should not fail");
            assert_eq!(code, 0, "expected exit 0 for {argv:?}");
            assert!(
                String::from_utf8_lossy(&out).contains("Usage:"),
                "expected usage output for {argv:?}"
            );
            assert!(err.is_empty(), "expected empty stderr for {argv:?}");
        }
    }

    #[test]
    fn resolve_projection_range_supports_flags_and_positional() {
        let mk = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        assert_eq!(resolve_projection_range(&mk(&[])), "HEAD~1..HEAD");
        assert_eq!(resolve_projection_range(&mk(&["v1..v2"])), "v1..v2");
        assert_eq!(
            resolve_projection_range(&mk(&["--kind", "public_api", "v1..v2"])),
            "v1..v2"
        );
        assert_eq!(
            resolve_projection_range(&mk(&["--base", "main", "--head", "feature"])),
            "main..feature"
        );
        assert_eq!(resolve_projection_range(&mk(&["--base", "main"])), "main..HEAD");
        assert_eq!(resolve_projection_range(&mk(&["--head", "feature"])), "HEAD~1..feature");
    }

    #[test]
    fn serve_help_returns_zero_without_binding() {
        let env = test_env(PathBuf::from("/nonexistent-workbench-cli-test-path"));
        for argv in [&["serve", "--help"][..], &["serve", "-h"][..], &["serve", "help"][..]] {
            let args: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = run(&args, &env, &mut out, &mut err)
                .expect("dispatch")
                .expect("serve help should not fail");
            assert_eq!(code, 0, "expected exit 0 for {argv:?}");
            assert!(
                String::from_utf8_lossy(&out).contains("ultron workbench serve"),
                "expected serve usage output for {argv:?}"
            );
            assert!(err.is_empty(), "expected empty stderr for {argv:?}");
        }
    }

    #[test]
    fn parse_serve_options_resolves_defaults_flags_and_tailnet() {
        let mk = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let fake_ts = || Ok("100.64.1.2".to_string());

        let default = parse_serve_options(&mk(&[]), fake_ts).expect("default options");
        assert_eq!(default.bind_addr, "127.0.0.1:4173");
        assert_eq!(default.dist_override, None);

        let custom_bind =
            parse_serve_options(&mk(&["--bind", "0.0.0.0:8080", "--tailnet"]), fake_ts).expect("bind wins");
        assert_eq!(custom_bind.bind_addr, "0.0.0.0:8080");

        let host_port = parse_serve_options(
            &mk(&["--host", "10.0.0.5", "--port", "5173", "--dist", "/tmp/d"]),
            fake_ts,
        )
        .expect("host + port");
        assert_eq!(host_port.bind_addr, "10.0.0.5:5173");
        assert_eq!(host_port.dist_override, Some(PathBuf::from("/tmp/d")));

        let tailnet = parse_serve_options(&mk(&["--tailnet", "--port", "4200"]), fake_ts).expect("tailnet");
        assert_eq!(tailnet.bind_addr, "100.64.1.2:4200");

        let bad_port = parse_serve_options(&mk(&["--port", "notaport"]), fake_ts);
        assert!(bad_port.is_err(), "non-numeric port should error");
    }
}

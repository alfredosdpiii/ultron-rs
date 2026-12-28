//! Full-repo dead-code & dead-export sweeps with symbol-keyed ratchet baselines.
//!
//! Findings are keyed on paths relative to the repository root, so one baseline serves every worktree and clone. A
//! sweep whose tool fails or prints unparseable output is `not_checked` and never touches a baseline.

mod parse;

use crate::detect::{Language, RepoProfile};
use crate::repo_id::{StorePaths, ensure_detached_worktree_at, resolve_merge_base};
use crate::tools::{CARGO_MACHETE, GO_DEADCODE, KNIP, RUFF, ResolvedCommand, SKYLOS, ToolSpec, on_path, resolve_tool};
pub use parse::relativize_path;
use parse::{
    Symbols, parse_go_deadcode, parse_knip_symbols, parse_machete_symbols, parse_ruff_unused, parse_skylos_symbols,
    relativize_entry, relativize_xref_line,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const BASELINE_VERSION: u32 = 2;

#[derive(Debug, Clone, Default)]
pub struct DeadcodeOutcome {
    pub blocking: Vec<String>,
    pub warnings: Vec<String>,
    pub not_checked: Vec<String>,
    pub ratcheted: usize,
}

#[derive(Serialize, Deserialize)]
struct BaselineFile {
    version: u32,
    symbols: Vec<String>,
}

enum LoadedBaseline {
    Missing,
    Current(Symbols),
    /// A pre-v2 baseline whose paths all map under this root: relativized, to be saved as v2.
    Migrated(Symbols),
    /// A pre-v2 baseline written under another root, or emptied by a failed run: only a checkout of the base can
    /// say what was already there.
    LegacyNeedsRebuild,
    Unreadable(String),
}

/// Diff `current` symbol fingerprints against `baseline`, returning `(net_new, updated_baseline, resolved_count)`.
pub fn ratchet_symbols(baseline: &Symbols, current: &Symbols) -> (Vec<String>, Symbols, usize) {
    let net_new: Vec<String> = current.difference(baseline).cloned().collect();
    let updated: Symbols = baseline.intersection(current).cloned().collect();
    let resolved = baseline.len().saturating_sub(updated.len());
    (net_new, updated, resolved)
}

fn load_baseline(path: &Path, repo_root: &Path, current_is_empty: bool) -> LoadedBaseline {
    let Ok(text) = std::fs::read_to_string(path) else {
        return if path.exists() {
            LoadedBaseline::Unreadable(format!("cannot read {}", path.display()))
        } else {
            LoadedBaseline::Missing
        };
    };
    let unreadable = || LoadedBaseline::Unreadable(format!("{} is not a dead-code baseline", path.display()));
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Array(_)) => {
            let Ok(entries) = serde_json::from_str::<Vec<String>>(&text) else {
                return unreadable();
            };
            if entries.is_empty() && !current_is_empty {
                return LoadedBaseline::LegacyNeedsRebuild;
            }
            let mapped: Option<Symbols> = entries.iter().map(|e| relativize_entry(e, repo_root)).collect();
            mapped.map_or(LoadedBaseline::LegacyNeedsRebuild, LoadedBaseline::Migrated)
        }
        Ok(Value::Object(_)) => match serde_json::from_str::<BaselineFile>(&text) {
            Ok(file) if file.version == BASELINE_VERSION => LoadedBaseline::Current(file.symbols.into_iter().collect()),
            _ => unreadable(),
        },
        _ => unreadable(),
    }
}

fn write_baseline(path: &Path, symbols: &Symbols) -> Result<(), String> {
    let file = BaselineFile {
        version: BASELINE_VERSION,
        symbols: symbols.iter().cloned().collect(),
    };
    let body = serde_json::to_string_pretty(&file).map_err(|err| format!("serialize baseline: {err}"))?;
    std::fs::write(path, format!("{body}\n")).map_err(|err| format!("write baseline {}: {err}", path.display()))
}

type RunTool<'a> = Box<dyn Fn(&Path) -> Result<Symbols, String> + 'a>;

struct Sweep<'a> {
    name: &'static str,
    run: RunTool<'a>,
}

struct Gate<'a> {
    repo_root: &'a Path,
    paths: &'a StorePaths,
    base: Option<&'a str>,
}

impl Gate<'_> {
    fn sweep(&self, sweep: &Sweep<'_>, outcome: &mut DeadcodeOutcome) {
        let name = sweep.name;
        let Some(current) = (sweep.run)(self.repo_root)
            .map_err(|err| outcome.not_checked.push(format!("verify/deadcode ({name}): {err}")))
            .ok()
        else {
            return;
        };
        let path = self.paths.baselines.join(format!("deadcode.{name}.json"));
        let Some(baseline) = self.baseline(sweep, &path, &current, outcome) else {
            return;
        };
        let (net_new, updated, resolved) = ratchet_symbols(&baseline, &current);
        if resolved > 0 && net_new.is_empty() && write_baseline(&path, &updated).is_ok() {
            outcome.ratcheted += resolved;
        }
        outcome.blocking.extend(
            net_new
                .into_iter()
                .map(|sym| format!("verify/deadcode ({name}): net-new unused symbol `{sym}`")),
        );
    }

    fn baseline(
        &self,
        sweep: &Sweep<'_>,
        path: &Path,
        current: &Symbols,
        outcome: &mut DeadcodeOutcome,
    ) -> Option<Symbols> {
        let name = sweep.name;
        let saved = |symbols: Symbols, outcome: &mut DeadcodeOutcome| {
            if let Err(err) = write_baseline(path, &symbols) {
                outcome.warnings.push(err);
            }
            symbols
        };
        match load_baseline(path, self.repo_root, current.is_empty()) {
            LoadedBaseline::Current(baseline) => Some(baseline),
            LoadedBaseline::Migrated(baseline) => Some(saved(baseline, outcome)),
            LoadedBaseline::Missing => {
                saved(current.clone(), outcome);
                if !current.is_empty() {
                    outcome.warnings.push(format!(
                        "verify/deadcode ({name}): initialized baseline with {} existing items",
                        current.len()
                    ));
                }
                None
            }
            LoadedBaseline::LegacyNeedsRebuild => match self.rebuild(sweep, path, outcome) {
                Ok(baseline) => Some(baseline),
                Err(err) => {
                    outcome.not_checked.push(format!(
                        "verify/deadcode ({name}): legacy baseline could not be mapped to this root and rebuild from base failed: {err}"
                    ));
                    None
                }
            },
            LoadedBaseline::Unreadable(err) => {
                outcome.not_checked.push(format!("verify/deadcode ({name}): {err}"));
                None
            }
        }
    }

    fn rebuild(&self, sweep: &Sweep<'_>, path: &Path, outcome: &mut DeadcodeOutcome) -> Result<Symbols, String> {
        let base = self.base.ok_or("no base to rebuild from")?;
        let sha = resolve_merge_base(self.repo_root, base)?;
        ensure_detached_worktree_at(self.repo_root, &self.paths.worktree, &sha)?;
        let at_base = (sweep.run)(&self.paths.worktree)?;
        write_baseline(path, &at_base)?;
        outcome.warnings.push(format!(
            "verify/deadcode ({}): rebuilt legacy baseline from {base} ({} items)",
            sweep.name,
            at_base.len()
        ));
        Ok(at_base)
    }
}

type Parser = fn(&str, &Path) -> Result<Symbols, String>;

struct JsonTool {
    name: &'static str,
    spec: &'static ToolSpec,
    args: &'static [&'static str],
    parse: Parser,
    /// The tool exits 1 when it reports findings.
    finding_exit: bool,
}

const fn finding_tool(
    name: &'static str,
    spec: &'static ToolSpec,
    args: &'static [&'static str],
    parse: Parser,
) -> JsonTool {
    JsonTool {
        name,
        spec,
        args,
        parse,
        finding_exit: true,
    }
}

const PYTHON_TOOLS: &[JsonTool] = &[
    finding_tool(
        "ruff",
        &RUFF,
        &["check", "--select", "F401,F841,ARG", "--output-format", "json", "."],
        parse_ruff_unused,
    ),
    finding_tool(
        "skylos",
        &SKYLOS,
        &[".", "--json", "--confidence", "80"],
        parse_skylos_symbols,
    ),
];
const TYPESCRIPT_TOOLS: &[JsonTool] = &[finding_tool("knip", &KNIP, &["--reporter", "json"], parse_knip_symbols)];
const RUST_TOOLS: &[JsonTool] = &[finding_tool(
    "cargo-machete",
    &CARGO_MACHETE,
    &["--with-metadata", "."],
    parse_machete_symbols,
)];
const GO_TOOLS: &[JsonTool] = &[JsonTool {
    name: "go-deadcode",
    spec: &GO_DEADCODE,
    args: &["-test", "-json", "./..."],
    parse: parse_go_deadcode,
    finding_exit: false,
}];

fn first_line(output: &Output) -> String {
    [&output.stderr, &output.stdout]
        .iter()
        .filter_map(|bytes| {
            String::from_utf8_lossy(bytes)
                .lines()
                .find(|l| !l.trim().is_empty())
                .map(str::to_string)
        })
        .next()
        .unwrap_or_default()
}

/// Findings of one tool run in `cwd`. Exit 0 with parseable output is a result, even an empty one. A finding-exit
/// tool's exit 1 counts only with findings: a crash exits 1 too, with nothing to show for it.
fn run_checked(cmd: &ResolvedCommand, tool: &JsonTool, args: &[String], cwd: &Path) -> Result<Symbols, String> {
    let output = cmd
        .command(args, cwd)
        .output()
        .map_err(|err| format!("spawn {}: {err}", tool.spec.binary))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let failed = |detail: String| format!("{} {detail}: {}", tool.spec.binary, first_line(&output));
    match output.status.code() {
        Some(0) => (tool.parse)(&stdout, cwd).map_err(|err| format!("{}: {err}", tool.spec.binary)),
        Some(1) if tool.finding_exit => match (tool.parse)(&stdout, cwd) {
            Ok(syms) if !syms.is_empty() => Ok(syms),
            _ => Err(failed("exited 1 without parseable findings".to_string())),
        },
        Some(code) => Err(failed(format!("exited {code}"))),
        None => Err(failed("was terminated by a signal".to_string())),
    }
}

fn run_mix(mix: &str, args: &[&str], cwd: &Path) -> Result<(String, String), String> {
    let output = Command::new(mix)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn mix: {err}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    match output.status.code() {
        Some(0) => Ok((stdout, stderr)),
        Some(1) if !stdout.trim().is_empty() || !stderr.trim().is_empty() => Ok((stdout, stderr)),
        _ => Err(format!("mix {} failed: {}", args.join(" "), first_line(&output))),
    }
}

pub fn parse_elixir_unused(deps_out: &str, xref_out: &str) -> Symbols {
    let mut syms = Symbols::new();
    for line in deps_out.lines() {
        let trimmed = line.trim();
        if let Some(dep) = trimmed.strip_prefix("* ") {
            let name = dep.split_whitespace().next().unwrap_or(dep);
            syms.insert(format!("mix:unused-dep:{name}"));
        }
    }
    for line in xref_out.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && trimmed.contains(':') {
            syms.insert(format!("mix:xref:{trimmed}"));
        }
    }
    syms
}

fn elixir_sweep(mix: String) -> Sweep<'static> {
    Sweep {
        name: "elixir-mix",
        run: Box::new(move |cwd| {
            let (deps_stdout, deps_stderr) = run_mix(&mix, &["deps.unlock", "--check-unused"], cwd)?;
            let (xref, _) = run_mix(&mix, &["xref", "unreachable"], cwd)?;
            let xref: Vec<String> = xref.lines().map(|line| relativize_xref_line(line, cwd)).collect();
            Ok(parse_elixir_unused(
                &format!("{deps_stdout}\n{deps_stderr}"),
                &xref.join("\n"),
            ))
        }),
    }
}

fn json_sweep<'a>(tool: &'a JsonTool, cmd: ResolvedCommand) -> Sweep<'a> {
    let args: Vec<String> = tool.args.iter().map(|arg| (*arg).to_string()).collect();
    Sweep {
        name: tool.name,
        run: Box::new(move |cwd| run_checked(&cmd, tool, &args, cwd)),
    }
}

/// Run full-repo dead-code & dead-export sweeps for every detected language in `profile`.
pub fn run_deadcode_gate(
    repo_root: &Path,
    paths: &StorePaths,
    profile: &RepoProfile,
    base: Option<&str>,
) -> DeadcodeOutcome {
    run_deadcode_gate_with_resolver(repo_root, paths, profile, base, &resolve_tool)
}

fn elixir_sweeps(outcome: &mut DeadcodeOutcome) -> Vec<Sweep<'static>> {
    let Some(mix) = on_path("mix") else {
        outcome
            .not_checked
            .push("verify/deadcode (elixir): mix not installed on PATH".to_string());
        return Vec::new();
    };
    vec![elixir_sweep(mix)]
}

pub fn run_deadcode_gate_with_resolver(
    repo_root: &Path,
    paths: &StorePaths,
    profile: &RepoProfile,
    base: Option<&str>,
    resolve: &dyn Fn(&ToolSpec) -> Option<ResolvedCommand>,
) -> DeadcodeOutcome {
    let mut outcome = DeadcodeOutcome::default();
    let mut sweeps: Vec<Sweep<'_>> = Vec::new();
    for lang in &profile.languages {
        let tools = match lang {
            Language::Python => PYTHON_TOOLS,
            Language::TypeScript => TYPESCRIPT_TOOLS,
            Language::Rust => RUST_TOOLS,
            Language::Go => GO_TOOLS,
            Language::Elixir => {
                sweeps.extend(elixir_sweeps(&mut outcome));
                continue;
            }
        };
        sweeps.extend(tools.iter().filter_map(|tool| match resolve(tool.spec) {
            Some(cmd) => Some(json_sweep(tool, cmd)),
            None => {
                outcome.not_checked.push(format!(
                    "verify/deadcode ({}): {} not installed and auto-install unavailable",
                    tool.name, tool.spec.binary
                ));
                None
            }
        }));
    }
    let gate = Gate { repo_root, paths, base };
    for sweep in &sweeps {
        gate.sweep(sweep, &mut outcome);
    }
    outcome
}

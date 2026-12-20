//! `ultron autoreview eval`: the reviewer measured on a repository's own mistakes (Rust-only). The cases come from
//! its history, with no model call:
//!
//! - **Reverted**: a commit a later `This reverts commit <sha>` undid. The whole change was wrong (or unwanted), so
//!   a review that requests changes on it caught it.
//! - **Fix-inducing**: a commit a later fix repaired, found as SZZ finds it (Śliwerski, Zimmermann and Zeller, "When
//!   do changes induce fixes?", MSR 2005): the lines a fix commit (its subject says fix, bug, regression or hotfix)
//!   removed or changed are blamed at the fix's parent, and the commits that wrote them are the cases, with those
//!   lines as where the bug was. Only the newest [`MAX_FIXES`] fixes are blamed, and only lines that can hold a bug
//!   (not documentation, lock files or images). A review caught it when it requests changes, and located it when a confirmed
//!   finding sits within [`LOCATE_WINDOW`] lines of one.
//! - **Control**: other commits of the same history, sampled evenly, for how often the reviewer blocks a change no
//!   one undid or fixed: never a fix or a revert, and never older than the oldest blamed fix (an older commit may
//!   have been fixed by a fix that was not blamed). Not every block of a control is a false alarm (the history may not show the fix), so the
//!   number is an upper bound on them.
//!
//! Each case is reviewed as `review --repo-dir --base <sha>^ --head <sha>` would review it.
//!
//! The check library is measured here too, with no review at all: each check of [`crate::checks::LIBRARY`] gets an
//! engine result with a planted bug ([`planted`]), and counts only once it catches it and stays quiet without it
//! ([`prove`]).

use std::collections::{BTreeMap, HashSet};

use ultron_json::{JsonEncode, JsonMap, JsonNumber, JsonValue as Value, impl_json_string_enum, impl_json_struct};
use ultron_regex::Regex;

use crate::plan::{EngineResult, Verdict, decide_verdict};
use crate::runner::{Env, RunOptions, Runner, argv};

/// Commits of history read for cases.
pub const DEFAULT_SCAN: usize = 2000;
/// Cases reviewed (reverted and fix-inducing, newest first).
pub const DEFAULT_LIMIT: usize = 20;
/// A commit changing more lines than this (added plus removed) is no case: a review of it says little. Nor is one
/// that adds no line: the reviewer reads added lines, and a deletion alone is "no reviewable changes".
pub const MAX_CASE_LINES: u64 = 1500;
/// Fix commits blamed at most (the newest).
pub const MAX_FIXES: usize = 200;
/// A confirmed finding this close to a blamed line located the bug.
pub const LOCATE_WINDOW: i64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseKind {
    Reverted,
    FixInducing,
    Control,
}

impl_json_string_enum!(CaseKind {
    Reverted => "reverted",
    FixInducing => "fixInducing",
    Control => "control",
});

/// A line a later fix changed, in the case commit's own version of the file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct BugLine {
    pub path: String,
    pub line: i64,
}

impl_json_struct!(BugLine {
    required path: "path",
    required line: "line",
});

#[derive(Debug, Clone, PartialEq)]
pub struct Case {
    pub kind: CaseKind,
    pub sha: String,
    pub parent: String,
    pub subject: String,
    /// The commits that reverted or fixed it.
    pub by: Vec<String>,
    /// Fix-inducing: the lines the fixes changed (at most 50).
    pub lines: Vec<BugLine>,
}

impl_json_struct!(Case {
    required kind: "kind",
    required sha: "sha",
    required parent: "parent",
    required subject: "subject",
    required by: "by",
    required lines: "lines",
});

#[derive(Debug, Clone)]
pub struct EvalOptions {
    pub scan: usize,
    pub limit: usize,
    pub controls: usize,
    pub max_lines: u64,
    pub max_fixes: usize,
}

impl Default for EvalOptions {
    fn default() -> Self {
        EvalOptions {
            scan: DEFAULT_SCAN,
            limit: DEFAULT_LIMIT,
            controls: DEFAULT_LIMIT,
            max_lines: MAX_CASE_LINES,
            max_fixes: MAX_FIXES,
        }
    }
}

struct Commit {
    sha: String,
    parents: Vec<String>,
    subject: String,
    body: String,
}

fn git(runner: &dyn Runner, repo: &str, args: &[&str]) -> Result<String, String> {
    let mut parts = vec!["git", "-C", repo];
    parts.extend_from_slice(args);
    let mut env = Env::new();
    env.insert("GIT_OPTIONAL_LOCKS".into(), "0".into());
    env.insert("GIT_NO_LAZY_FETCH".into(), "1".into());
    let result = runner.run(
        &argv(&parts),
        &RunOptions {
            env,
            timeout_ms: Some(120_000),
            ..RunOptions::default()
        },
    );
    if result.code == 0 {
        Ok(result.stdout)
    } else {
        Err(format!("git {}: {}", args.join(" "), result.stderr.trim()))
    }
}

fn history(runner: &dyn Runner, repo: &str, scan: usize) -> Result<Vec<Commit>, String> {
    let count = format!("-n{scan}");
    let out = git(
        runner,
        repo,
        &["log", &count, "--format=%H%x00%P%x00%s%x00%b%x1e", "HEAD"],
    )?;
    Ok(out
        .split('\u{1e}')
        .filter_map(|record| {
            let mut parts = record.trim_start_matches('\n').splitn(4, '\0');
            let sha = parts.next()?.trim().to_string();
            let parents = parts.next()?.split_whitespace().map(str::to_string).collect();
            let subject = parts.next()?.to_string();
            let body = parts.next().unwrap_or_default().to_string();
            (!sha.is_empty()).then_some(Commit {
                sha,
                parents,
                subject,
                body,
            })
        })
        .collect())
}

/// `sha` adds a line, and changes at most `max_lines` (added plus removed; binary files count nothing).
fn reviewable(runner: &dyn Runner, repo: &str, sha: &str, max_lines: u64) -> bool {
    let Ok(out) = git(runner, repo, &["show", "--numstat", "--format=", "--no-renames", sha]) else {
        return false;
    };
    let (added, removed) = out
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let added = fields.next()?.parse::<u64>().ok()?;
            let removed = fields.next()?.parse::<u64>().ok()?;
            Some((added, removed))
        })
        .fold((0, 0), |(a, r), (added, removed)| (a + added, r + removed));
    added > 0 && added + removed <= max_lines
}

/// The old-side line ranges (path, start, end) a commit removes or changes, from `git diff -U0`.
fn removed_ranges(diff: &str) -> Vec<(String, i64, i64)> {
    let hunk = Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+").expect("static pattern");
    let mut out = Vec::new();
    let mut path: Option<String> = None;
    for line in diff.lines() {
        if let Some(old) = line.strip_prefix("--- ") {
            path = old
                .strip_prefix("a/")
                .filter(|p| !p.starts_with('"'))
                .map(str::to_string);
        } else if let (Some(found), Some(path)) = (hunk.captures(line), &path) {
            let start: i64 = found.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
            let count: i64 = found.get(2).map_or(1, |n| n.as_str().parse().unwrap_or(0));
            if count > 0 {
                out.push((path.clone(), start, start + count - 1));
            }
        }
    }
    out
}

fn record_blame_meta(line: &str, sha: &str, names: &mut BTreeMap<String, String>, boundary: &mut HashSet<String>) {
    if let Some(name) = line.strip_prefix("filename ") {
        names.insert(sha.to_string(), name.to_string());
    } else if line == "boundary" {
        boundary.insert(sha.to_string());
    }
}

/// `git blame --porcelain` of lines `start..=end` of `path` at `rev`: (commit, path in it, its line) of each line
/// worth blaming (not blank or nearly so); never a boundary commit.
fn blame(runner: &dyn Runner, repo: &str, rev: &str, path: &str, start: i64, end: i64) -> Vec<(String, BugLine)> {
    let range = format!("{start},{end}");
    let Ok(out) = git(
        runner,
        repo,
        &["blame", "--porcelain", "-w", "-L", &range, rev, "--", path],
    ) else {
        return Vec::new();
    };
    let header = Regex::new(r"^([0-9a-f]{40}) (\d+) \d+").expect("static pattern");
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut boundary: HashSet<String> = HashSet::new();
    let mut current: Option<(String, i64)> = None;
    let mut found = Vec::new();
    for line in out.lines() {
        if let Some(content) = line.strip_prefix('\t') {
            if let Some((sha, line_no)) = current.take()
                && !boundary.contains(&sha)
                && content.trim().chars().count() >= 3
            {
                let file_path = names.get(&sha).cloned().unwrap_or_else(|| path.to_string());
                found.push((
                    sha,
                    BugLine {
                        path: file_path,
                        line: line_no,
                    },
                ));
            }
        } else if let Some(head) = header.captures(line)
            && let (Some(sha), Some(line_no)) = (head.get(1), head.get(2))
        {
            current = Some((sha.as_str().to_string(), line_no.as_str().parse().unwrap_or(0)));
        } else if let Some((sha, _)) = &current {
            record_blame_meta(line, sha, &mut names, &mut boundary);
        }
    }
    found
}

/// Whether a changed line of `path` can hold a bug a review should catch: not documentation, a lock file or an
/// image (SZZ blames source lines only; a fix that corrects a README says nothing about the code it describes).
fn blamable(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    let locks = [
        "package-lock.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "cargo.lock",
        "go.sum",
        "poetry.lock",
        "uv.lock",
    ];
    !matches!(
        ext,
        "md" | "mdx" | "markdown" | "rst" | "txt" | "adoc" | "lock" | "svg" | "png" | "jpg" | "jpeg" | "gif" | "ico"
    ) && !locks.contains(&name.as_str())
        && !name.starts_with("changelog")
        && !name.starts_with("license")
}

fn fix_subject(subject: &str) -> bool {
    Regex::new(r"(?i)\b(fix(es|ed)?|bug|bugfix|regression|hotfix)\b")
        .expect("static pattern")
        .is_match(subject)
}

type FoundCases = BTreeMap<String, (CaseKind, Vec<String>, Vec<BugLine>)>;

fn collect_reverts(commits: &[Commit]) -> (FoundCases, HashSet<String>) {
    let reverts = Regex::new(r"This reverts commit ([0-9a-f]{40})").expect("static pattern");
    let mut found: FoundCases = BTreeMap::new();
    let mut excluded: HashSet<String> = HashSet::new();
    for commit in commits {
        let message = format!("{}\n{}", commit.subject, commit.body);
        if let Some(reverted) = reverts.captures(&message)
            && let Some(target_sha) = reverted.get(1)
        {
            excluded.insert(commit.sha.clone());
            let entry = found
                .entry(target_sha.as_str().to_string())
                .or_insert_with(|| (CaseKind::Reverted, Vec::new(), Vec::new()));
            entry.0 = CaseKind::Reverted;
            entry.1.push(commit.sha.clone());
        }
    }
    (found, excluded)
}

fn blame_fix_commit(runner: &dyn Runner, repo: &str, fix: &Commit, found: &mut FoundCases) {
    let parent = &fix.parents[0];
    let Ok(diff) = git(
        runner,
        repo,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-renames",
            "--no-ext-diff",
            parent,
            &fix.sha,
        ],
    ) else {
        return;
    };
    for (path, start, end) in removed_ranges(&diff).into_iter().filter(|(path, _, _)| blamable(path)) {
        for (sha, line) in blame(runner, repo, parent, &path, start, end) {
            let entry = found
                .entry(sha)
                .or_insert_with(|| (CaseKind::FixInducing, Vec::new(), Vec::new()));
            if !entry.1.contains(&fix.sha) {
                entry.1.push(fix.sha.clone());
            }
            if !entry.2.contains(&line) {
                entry.2.push(line);
            }
        }
    }
}

fn select_bug_cases(
    runner: &dyn Runner,
    repo: &str,
    commits: &[Commit],
    found: &FoundCases,
    excluded: &HashSet<String>,
    options: &EvalOptions,
) -> Vec<Case> {
    let mut cases = Vec::new();
    for commit in commits {
        if cases.len() == options.limit {
            break;
        }
        let Some((kind, by, lines)) = found.get(&commit.sha) else {
            continue;
        };
        if commit.parents.len() != 1
            || excluded.contains(&commit.sha)
            || !reviewable(runner, repo, &commit.sha, options.max_lines)
        {
            continue;
        }
        let mut lines = lines.clone();
        lines.sort();
        lines.truncate(50);
        cases.push(Case {
            kind: *kind,
            sha: commit.sha.clone(),
            parent: commit.parents[0].clone(),
            subject: commit.subject.clone(),
            by: by.clone(),
            lines,
        });
    }
    cases
}

fn select_control_cases(runner: &dyn Runner, repo: &str, candidates: &[&Commit], options: &EvalOptions) -> Vec<Case> {
    if options.controls == 0 || candidates.is_empty() {
        return Vec::new();
    }
    let step = (candidates.len() / options.controls).max(1);
    let mut out = Vec::new();
    for commit in candidates.iter().step_by(step) {
        if out.len() == options.controls {
            break;
        }
        if !reviewable(runner, repo, &commit.sha, options.max_lines) {
            continue;
        }
        out.push(Case {
            kind: CaseKind::Control,
            sha: commit.sha.clone(),
            parent: commit.parents[0].clone(),
            subject: commit.subject.clone(),
            by: Vec::new(),
            lines: Vec::new(),
        });
    }
    out
}

fn covered_commit_count(commits: &[Commit], fixes: &[&Commit], max_fixes: usize) -> usize {
    if fixes.len() <= max_fixes {
        return commits.len();
    }
    match max_fixes.checked_sub(1).map(|last| &fixes[last]) {
        Some(last) => commits
            .iter()
            .position(|commit| commit.sha == last.sha)
            .map_or(commits.len(), |at| at + 1),
        None => 0,
    }
}

/// The cases of the repository at `repo` (newest first: reverted and fix-inducing up to `limit`, then up to
/// `controls` controls).
pub fn build_cases(runner: &dyn Runner, repo: &str, options: &EvalOptions) -> Result<Vec<Case>, String> {
    let commits = history(runner, repo, options.scan)?;
    let by_sha: BTreeMap<&str, &Commit> = commits.iter().map(|commit| (commit.sha.as_str(), commit)).collect();
    let (mut found, excluded) = collect_reverts(&commits);
    let fixes: Vec<&Commit> = commits
        .iter()
        .filter(|commit| commit.parents.len() == 1 && !excluded.contains(&commit.sha) && fix_subject(&commit.subject))
        .collect();
    let fixing: HashSet<&str> = fixes.iter().map(|fix| fix.sha.as_str()).collect();
    let covered = covered_commit_count(&commits, &fixes, options.max_fixes);
    for fix in fixes.iter().take(options.max_fixes) {
        blame_fix_commit(runner, repo, fix, &mut found);
    }
    let mut cases = select_bug_cases(runner, repo, &commits, &found, &excluded, options);
    let rest: Vec<&Commit> = commits[..covered]
        .iter()
        .filter(|commit| {
            commit.parents.len() == 1
                && !excluded.contains(&commit.sha)
                && !fixing.contains(commit.sha.as_str())
                && !found.contains_key(&commit.sha)
                && by_sha.contains_key(commit.parents[0].as_str())
        })
        .collect();
    cases.extend(select_control_cases(runner, repo, &rest, options));
    Ok(cases)
}

/// How one review of a case went.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseScore {
    /// The review requests changes.
    pub blocked: bool,
    /// Fix-inducing: a confirmed finding within [`LOCATE_WINDOW`] lines of a line the fix changed.
    pub located: Option<bool>,
    pub confirmed: usize,
    /// Every model frame ran (an incomplete review is scored, but named).
    pub complete: bool,
    pub cost_usd: f64,
    /// The confirmed findings, so a block (a control's above all) can be read, not only counted.
    pub findings: Vec<CaseFinding>,
    /// Why coverage was incomplete.
    pub incomplete: Vec<String>,
}

impl JsonEncode for CaseScore {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::new();
        map.insert("blocked".into(), self.blocked.to_json());
        map.insert("located".into(), self.located.to_json());
        map.insert("confirmed".into(), self.confirmed.to_json());
        map.insert("complete".into(), self.complete.to_json());
        map.insert("costUsd".into(), self.cost_usd.to_json());
        map.insert("findings".into(), self.findings.to_json());
        if !self.incomplete.is_empty() {
            map.insert("incomplete".into(), self.incomplete.to_json());
        }
        Value::Object(map)
    }
}

/// A confirmed finding of a case's review.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseFinding {
    pub file: String,
    pub line: i64,
    pub end_line: Option<i64>,
    pub level: &'static str,
    pub claim: String,
}

impl JsonEncode for CaseFinding {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::new();
        map.insert("file".into(), self.file.to_json());
        map.insert("line".into(), self.line.to_json());
        if let Some(end_line) = self.end_line {
            map.insert("endLine".into(), end_line.to_json());
        }
        map.insert("level".into(), Value::String(self.level.to_string()));
        map.insert("claim".into(), self.claim.to_json());
        Value::Object(map)
    }
}

pub fn score(case: &Case, result: &EngineResult, block_at: &str) -> CaseScore {
    let blocked = decide_verdict(result, Some(block_at)).verdict == Verdict::RequestChanges;
    let confirmed: Vec<_> = result
        .findings
        .iter()
        .filter(|finding| finding.verification == "confirmed")
        .collect();
    let located = (case.kind == CaseKind::FixInducing).then(|| {
        confirmed.iter().any(|finding| {
            case.lines.iter().any(|bug| {
                bug.path == finding.file && {
                    let end = finding.end_line.unwrap_or(finding.line).max(finding.line);
                    bug.line >= finding.line - LOCATE_WINDOW && bug.line <= end + LOCATE_WINDOW
                }
            })
        })
    });
    CaseScore {
        blocked,
        located,
        confirmed: confirmed.len(),
        complete: result.complete,
        cost_usd: result.usage.cost_usd,
        findings: confirmed
            .iter()
            .map(|finding| CaseFinding {
                file: finding.file.clone(),
                line: finding.line,
                end_line: finding.end_line,
                level: finding.level(),
                claim: finding.claim.clone(),
            })
            .collect(),
        incomplete: result.incomplete.clone(),
    }
}

fn share(part: usize, whole: usize) -> Value {
    if whole == 0 {
        Value::Null
    } else {
        let rounded = ((part as f64 / whole as f64) * 1000.0).round() / 1000.0;
        JsonNumber::from_f64(rounded).map_or(Value::Null, Value::Number)
    }
}

/// The totals over scored cases: per kind, how many were blocked (and, fix-inducing, located).
pub fn summary(scored: &[(Case, CaseScore)]) -> Value {
    let of = |kind: CaseKind| -> Vec<&CaseScore> {
        scored
            .iter()
            .filter(|(case, _)| case.kind == kind)
            .map(|(_, score)| score)
            .collect()
    };
    let (reverted, fixes, controls) = (of(CaseKind::Reverted), of(CaseKind::FixInducing), of(CaseKind::Control));
    let blocked = |items: &[&CaseScore]| items.iter().filter(|score| score.blocked).count();
    let located = fixes.iter().filter(|score| score.located == Some(true)).count();

    let mut reverted_map = JsonMap::new();
    reverted_map.insert("cases".into(), reverted.len().to_json());
    reverted_map.insert("blocked".into(), blocked(&reverted).to_json());
    reverted_map.insert("blockedShare".into(), share(blocked(&reverted), reverted.len()));

    let mut fixes_map = JsonMap::new();
    fixes_map.insert("cases".into(), fixes.len().to_json());
    fixes_map.insert("blocked".into(), blocked(&fixes).to_json());
    fixes_map.insert("blockedShare".into(), share(blocked(&fixes), fixes.len()));
    fixes_map.insert("located".into(), located.to_json());
    fixes_map.insert("locatedShare".into(), share(located, fixes.len()));

    let mut controls_map = JsonMap::new();
    controls_map.insert("cases".into(), controls.len().to_json());
    controls_map.insert("blocked".into(), blocked(&controls).to_json());
    controls_map.insert("blockedShare".into(), share(blocked(&controls), controls.len()));

    let cost_usd = (scored.iter().map(|(_, score)| score.cost_usd).sum::<f64>() * 1e6).round() / 1e6;

    let mut out = JsonMap::new();
    out.insert("reverted".into(), Value::Object(reverted_map));
    out.insert("fixInducing".into(), Value::Object(fixes_map));
    out.insert("controls".into(), Value::Object(controls_map));
    out.insert(
        "incomplete".into(),
        scored.iter().filter(|(_, score)| !score.complete).count().to_json(),
    );
    out.insert("costUsd".into(), cost_usd.to_json());
    Value::Object(out)
}

pub fn summary_lines(summary: &Value, block_at: &str) -> Vec<String> {
    let count = |path: &str, key: &str| {
        summary
            .get(path)
            .and_then(|group| group.get(key))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let mut lines = vec![format!(
        "{} reverted, {} fix-inducing and {} control commits, reviewed with blockAt {block_at}.",
        count("reverted", "cases"),
        count("fixInducing", "cases"),
        count("controls", "cases")
    )];
    if count("reverted", "cases") > 0 {
        lines.push(format!(
            "Reverted: {} of {} blocked.",
            count("reverted", "blocked"),
            count("reverted", "cases")
        ));
    }
    if count("fixInducing", "cases") > 0 {
        lines.push(format!(
            "Fix-inducing: {} of {} blocked; a confirmed finding within {LOCATE_WINDOW} lines of the fixed lines in {}.",
            count("fixInducing", "blocked"),
            count("fixInducing", "cases"),
            count("fixInducing", "located")
        ));
    }
    if count("controls", "cases") > 0 {
        lines.push(format!(
            "Controls: {} of {} blocked (an upper bound on false alarms).",
            count("controls", "blocked"),
            count("controls", "cases")
        ));
    }
    let incomplete = summary.get("incomplete").and_then(Value::as_u64).unwrap_or(0);
    if incomplete > 0 {
        lines.push(format!("{incomplete} review(s) were incomplete."));
    }
    lines.push(format!(
        "Cost: ${:.4}.",
        summary.get("costUsd").and_then(Value::as_f64).unwrap_or(0.0)
    ));
    lines
}

/// A planted bug for one check of the library ([`crate::checks::LIBRARY`]): a clean engine result, and the same
/// result with the bug the check names.
pub struct Planted {
    pub check: &'static str,
    pub clean: Value,
    pub bugged: Value,
}

/// An engine result none of the library's checks flags.
pub fn clean_result() -> Value {
    ultron_json::parse(
        r#"{
        "complete": true, "files": 1, "added": 3, "removed": 1,
        "findings": [{"file": "calc.py", "line": 4, "level": "high", "severity": "major", "category": "correctness",
            "claim": "total() skips the last row.", "verification": "confirmed",
            "evidence": "`for row in rows[:-1]:`", "replacement": "    for row in rows:"}],
        "dropped": {"rejected": 1, "duplicates": 1, "generic": 0, "refutedByTest": 0,
            "duplicateOf": [{"dropped": {"file": "calc.py", "line": 5}, "into": {"file": "calc.py", "line": 4}}]},
        "usage": {"frames": 3, "tokens": 900, "costUsd": 0.01,
            "byPhase": {"find": {"frames": 2, "tokens": 600}, "verify": {"frames": 1, "tokens": 300}}},
        "tests": {"runs": [{"kind": "run", "rev": "head", "paths": ["test_calc.py"], "status": "failed"},
            {"kind": "run", "rev": "head", "paths": ["test_calc.py"], "status": "failed"}]},
        "static": {"stages": [{"name": "compile", "status": "clean", "files": ["calc.py"]}]},
        "notChecked": [], "incomplete": [],
        "diffLines": {"calc.py": [[2, 6]]}
    }"#,
    )
    .expect("valid clean result fixture")
}

fn set_obj(value: &mut Value, key: &str, new_val: Value) {
    if let Value::Object(map) = value {
        map.insert(key.into(), new_val);
    }
}

fn obj_mut<'a>(value: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    value.as_object_mut().and_then(|map| map.get_mut(key))
}

fn idx_mut(value: &mut Value, index: usize) -> Option<&mut Value> {
    value.as_array_mut().and_then(|arr| arr.get_mut(index))
}

/// One planted bug per check of the library.
pub fn planted() -> Vec<Planted> {
    let clean = clean_result();
    let with = |check: &'static str, change: &dyn Fn(&mut Value)| {
        let mut bugged = clean.clone();
        change(&mut bugged);
        Planted {
            check,
            clean: clean.clone(),
            bugged,
        }
    };
    vec![
        with("look-first", &|result| {
            if let Some(finding) = obj_mut(result, "findings").and_then(|f| idx_mut(f, 0)) {
                set_obj(finding, "evidence", Value::String(String::new()));
            }
        }),
        with("before-after", &|result| set_obj(result, "added", 40i64.to_json())),
        with("recompute", &|result| {
            if let Some(usage) = obj_mut(result, "usage") {
                set_obj(usage, "tokens", 1500i64.to_json());
            }
        }),
        with("undoable", &|result| {
            if let Some(dropped) = obj_mut(result, "dropped") {
                set_obj(dropped, "duplicates", 3i64.to_json());
            }
        }),
        with("green-not-done", &|result| {
            if let Some(finding) = obj_mut(result, "findings").and_then(|f| idx_mut(f, 0)) {
                set_obj(finding, "verification", Value::String("uncertain".into()));
            }
            set_obj(
                result,
                "notChecked",
                Value::Array(vec![Value::String(
                    "Not traced by the deep pass: rows (correctness).".into(),
                )]),
            );
        }),
        with("budget-end", &|result| {
            if let Some(finding) = obj_mut(result, "findings").and_then(|f| idx_mut(f, 0)) {
                set_obj(finding, "verification", Value::String("uncertain".into()));
                set_obj(finding, "note", Value::String("not verified (budget)".into()));
            }
        }),
        with("remove-path", &|result| {
            if let Some(finding) = obj_mut(result, "findings").and_then(|f| idx_mut(f, 0)) {
                set_obj(
                    finding,
                    "replacement",
                    Value::String("@pytest.mark.skip(reason='flaky')".into()),
                );
            }
        }),
        with("fail-once", &|result| {
            if let Some(stage) = obj_mut(result, "static")
                .and_then(|s| obj_mut(s, "stages"))
                .and_then(|s| idx_mut(s, 0))
            {
                set_obj(stage, "files", Value::Array(Vec::new()));
            }
        }),
        with("conventions", &|result| {
            if let Some(finding) = obj_mut(result, "findings").and_then(|f| idx_mut(f, 0)) {
                set_obj(finding, "severity", Value::String("minor".into()));
            }
        }),
        with("run-twice", &|result| {
            if let Some(run) = obj_mut(result, "tests")
                .and_then(|t| obj_mut(t, "runs"))
                .and_then(|r| idx_mut(r, 1))
            {
                set_obj(run, "status", Value::String("passed".into()));
            }
        }),
    ]
}

/// Whether a check caught its planted bug and stayed quiet on the clean result.
#[derive(Debug, Clone, PartialEq)]
pub struct Proof {
    pub id: &'static str,
    pub caught: bool,
    pub quiet: bool,
}

impl JsonEncode for Proof {
    fn to_json(&self) -> Value {
        let mut map = JsonMap::new();
        map.insert("id".into(), Value::String(self.id.to_string()));
        map.insert("caught".into(), self.caught.to_json());
        map.insert("quiet".into(), self.quiet.to_json());
        Value::Object(map)
    }
}

impl Proof {
    /// The check counts.
    pub fn proven(&self) -> bool {
        self.caught && self.quiet
    }
}

/// Every check of `library` against its planted bug; a check with none planted is not proven.
pub fn prove(library: &[crate::checks::Check], planted: &[Planted]) -> Vec<Proof> {
    library
        .iter()
        .map(|check| match planted.iter().find(|case| case.check == check.id) {
            Some(case) => Proof {
                id: check.id,
                caught: !(check.detect)(&case.bugged).is_empty(),
                quiet: (check.detect)(&case.clean).is_empty(),
            },
            None => Proof {
                id: check.id,
                caught: false,
                quiet: true,
            },
        })
        .collect()
}

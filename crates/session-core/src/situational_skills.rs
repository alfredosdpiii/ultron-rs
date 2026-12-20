//! Situational skills (Rust-only, engineering mode): the skill that fits what a cell just did is put in front of the
//! model, instead of trusting the model to read it.
//!
//! Problem: the prompt says when to read each situational principle (the `situational-principles` always-on skill,
//! the bundled-skills note), and how often a model does depends on the model. Over two weeks of sessions, one model
//! read a fitting skill in 6 of 8 long sessions and another in none of 3, and the "any change beyond a quick edit"
//! playbook was read once.
//!
//! Fix: a cell observer (host::file_hooks::CellObserver, beside kernel_apis::memory_pointers). When a cell on a lane
//! writes a file matching a rule's paths with `edit()` or `write()`, that lane's cell result ends with the rule's
//! skill, its text whole:
//!
//! ```text
//! [skill] You changed a test file (tests/test_totals.py): principle-test-behavior-not-implementation applies from
//! here on.
//! <the skill's text>
//! ```
//!
//! Only those writes count. The after-cell comparison covers the whole session directory, where other sessions,
//! builds, checkouts and unpacked archives write too, and the host cannot tell whose a change is that it did not
//! make: in 18 sessions, 60 of 76 reminders named a file no recent cell had touched, and each used up its skill's
//! one delivery. A file a cell changes by other means (a script, `Path.write_text`) brings no skill.
//!
//! Each skill reaches each lane once per session, at most [`PER_CELL`] per cell (another matching rule waits for its
//! next matching change), and a skill longer than [`MAX_TEXT_CHARS`] is excerpted with its remaining headings and
//! file path (the after-cell findings of a cell are cut at 10,000 characters). Rules are the
//! `situationalSkills` setting, a list of `{"skill", "paths", "situation"}` ([`DEFAULT_RULES`] when it is absent,
//! none when it is `false` or empty). A rule whose skill is always on (`alwaysSkills`) is skipped: its text is in the
//! prompt already. The observer works only while engineering mode is on, read from the settings at each cell, so
//! `/engineering off` stops it at once.
//!
//! Two skills follow the shape of the work, not a path: [`MANY_FILES_SKILL`] once a lane has changed [`MANY_FILES`]
//! files, and [`SHIP_SKILL`] as the refusal of a lane's first command that commits, pushes or opens a pull request.
//!
//! That refusal is a reminder: the same command goes through the second time, reviewed or not. So opening a pull
//! request also needs a receipt ([`SelfReview::Require`], the default of the `selfReview` setting): `/review` writes
//! `<git dir>/ultron-review/receipt.json` naming the tree it reviewed, and `gh pr create` is refused until that
//! tree is the one committed, with no confirmed finding left unwaived. A new commit is a new tree, so it needs a
//! new review. Its body must then be the description `spec_api.description` wrote for that tree
//! ([`description_refusal`]); what makes a description writable is decided in spec_api.py.

use crate::json_ext::JsonExt;
use host::file_hooks::{CellChanges, CellObserver, inside};
use kernel_apis::memory_records::Glob;
use ultron_json::JsonValue as Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};

/// Skills added to one cell's result at most.
pub const PER_CELL: usize = 1;
/// A skill longer than this is excerpted with its file, not added whole (the after-cell findings of a cell are cut at
/// 10,000 characters).
pub const MAX_TEXT_CHARS: usize = 8000;

/// The rules when the settings name none: (skill, situation, paths).
const DEFAULT_RULES: &[(&str, &str, &[&str])] = &[
    (
        "principle-test-behavior-not-implementation",
        "You changed a test file",
        &[
            "**/tests/**",
            "**/test/**",
            "**/__tests__/**",
            "**/test_*.py",
            "**/*_test.*",
            "**/*.test.*",
            "**/*.spec.*",
        ],
    ),
    (
        "principle-minimize-reader-load",
        "You changed documentation",
        &["**/*.md", "**/docs/**"],
    ),
    (
        "typescript-best-practices",
        "You changed TypeScript",
        &["**/*.ts", "**/*.tsx"],
    ),
    (
        "principle-make-operations-idempotent",
        "You changed a migration or a deploy step",
        &[
            "**/migrations/**",
            "**/migration/**",
            "**/alembic/**",
            "**/*.sql",
            "**/*.service",
            "**/Dockerfile",
            "**/.github/workflows/**",
        ],
    ),
    (
        "principle-explain-the-number",
        "You changed a benchmark",
        &["**/benches/**", "**/bench/**", "**/benchmarks/**", "**/*bench*.*"],
    ),
    (
        "principle-boundary-discipline",
        "You changed an API or CLI boundary",
        &["**/api/**", "**/routes/**", "**/handlers/**", "**/cli/src/**"],
    ),
    (
        "principle-type-system-discipline",
        "You changed typed code",
        &[
            "**/*.rs",
            "**/*.go",
            "**/*.java",
            "**/*.kt",
            "**/*.swift",
            "**/*.cs",
            "**/*.scala",
        ],
    ),
    (
        "maintain-formal-verification-skill",
        "You changed a formal spec or verification skill",
        &[
            "**/specs/**",
            "**/*.tla",
            "**/*.qnt",
            "**/stitch/**",
            "**/.pi/skills/verify-*/**",
            "**/.agents/skills/verify-*/**",
            "**/.claude/skills/verify-*/**",
        ],
    ),
    (
        "create-formal-verification-skill",
        "You changed a state machine, retry/lock path, auth/policy boundary, parser, or durable transition",
        &[
            "**/*retry*",
            "**/*lock*",
            "**/*auth*",
            "**/*policy*",
            "**/*queue*",
            "**/*schedule*",
            "**/*state*machine*",
            "**/*fsm*",
            "**/*parser*",
            "**/durable/**",
            "**/workflows/**",
        ],
    ),
    (
        "verify-store",
        "Keep formal specs, PBT/model-based tests, codemods, replay fixtures, and rule evals outside the repo in ~/.ultron/verify/<repo-id>/ (never commit them in PRs)",
        &[
            "**/*retry*",
            "**/*lock*",
            "**/*auth*",
            "**/*policy*",
            "**/*pricing*",
            "**/*billing*",
            "**/*queue*",
            "**/*state*machine*",
            "**/*fsm*",
            "**/*parser*",
            "**/*codec*",
            "**/*openapi*",
            "**/*swagger*",
            "**/AGENTS.md",
            "**/SKILL.md",
            "**/.cursorrules",
        ],
    ),
];

/// Edited files on one lane from which [`MANY_FILES_SKILL`] applies.
pub const MANY_FILES: usize = 2;
/// The playbook for a change across several files.
pub const MANY_FILES_SKILL: &str = "rigor";
/// The part of [`MANY_FILES_SKILL`] it brings: the routes, not its opening (an opening and a pointer were not followed).
pub const MANY_FILES_PART: &str = "Playbooks";
/// The check before a commit, push or pull request.
pub const SHIP_SKILL: &str = "blast-radius";

/// What shipping asks of a lane (the `selfReview` setting).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelfReview {
    /// Nothing is refused.
    Off,
    /// The first commit, push or pull request of a lane is refused once, with [`SHIP_SKILL`].
    Advise,
    /// As `Advise`, and a pull request needs a review receipt for the committed tree.
    Require,
}

/// The `selfReview` setting: always `Require` so `gh pr create` is always gated on Loki pre-PR,
/// self-review receipt, and matching PR description.
pub fn self_review(_settings: &Value) -> SelfReview {
    SelfReview::Require
}

/// `command` without its quoted text (so `rg "gh pr create"` ships nothing), except quoted payloads passed to
/// `sh`/`bash`/`zsh -c "..."` which are unwrapped so subshells cannot bypass ship guards.
fn unquoted(command: &str) -> String {
    static SHELL_C: LazyLock<ultron_regex::Regex> = LazyLock::new(|| {
        ultron_regex::Regex::new(r#"\b(?:ba|z|da)?sh\s+(?:-[a-zA-Z]*c[a-zA-Z]*)\s+(?:'([^']*)'|"([^"]*)")"#).expect("valid")
    });
    static QUOTED: LazyLock<ultron_regex::Regex> = LazyLock::new(|| ultron_regex::Regex::new(r#"'[^']*'|"[^"]*""#).expect("valid"));
    let mut expanded = String::with_capacity(command.len());
    let mut last = 0;
    for caps in SHELL_C.captures_iter(command) {
        if let Some(whole) = caps.get(0) {
            expanded.push_str(&command[last..whole.start()]);
            let inner = caps.get(1).or_else(|| caps.get(2)).map_or("", |m| m.as_str());
            expanded.push_str(" ; ");
            expanded.push_str(inner);
            expanded.push_str(" ; ");
            last = whole.end();
        }
    }
    expanded.push_str(&command[last..]);
    QUOTED.replace_all(&expanded, "''")
}

/// Whether `command` (unquoted) commits, pushes or opens a pull request.
fn ships(command: &str) -> bool {
    static SHIP: LazyLock<ultron_regex::Regex> = LazyLock::new(|| {
        ultron_regex::Regex::new(r"\bgit\s+(-C\s+\S+\s+)?(commit|push)\b|\bgh\s+pr\s+create\b").expect("valid")
    });
    SHIP.is_match(command)
}

/// Where `command` (unquoted) opens its pull request: the last `cd <dir>` before `gh pr create`, else `cwd`. `None`
/// when it opens none.
fn pr_directory(typed: &str, command: &str, cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
    static CREATE: LazyLock<ultron_regex::Regex> =
        LazyLock::new(|| ultron_regex::Regex::new(r"\bgh\s+pr\s+create\b").expect("valid"));
    if !CREATE.is_match(command) {
        return None;
    }
    directory_of(typed, cwd, home, &CREATE)
}

/// Where `command` (unquoted) merges a pull request: the last `cd <dir>` before `gh pr merge`, else `cwd`. `None`
/// when it merges none.
fn merge_directory(typed: &str, command: &str, cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
    static MERGE: LazyLock<ultron_regex::Regex> = LazyLock::new(|| ultron_regex::Regex::new(r"\bgh\s+pr\s+merge\b").expect("valid"));
    if !MERGE.is_match(command) {
        return None;
    }
    directory_of(typed, cwd, home, &MERGE)
}

/// Where `command` (unquoted) pushes from, by the same rule. `None` when it pushes nothing.
fn push_directory(typed: &str, command: &str, cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
    static PUSH: LazyLock<ultron_regex::Regex> =
        LazyLock::new(|| ultron_regex::Regex::new(r"\bgit\s+(?:-C\s+\S+\s+)?push\b").expect("valid"));
    if !PUSH.is_match(command) {
        return None;
    }
    Some(git_target_dir(typed, command, cwd, home, &PUSH))
}

/// Directory targeted by a shipping command (`git -C <dir> ...`, else last `cd <dir>` before it, else `cwd`).
fn ship_directory(typed: &str, command: &str, cwd: &Path, home: Option<&Path>) -> PathBuf {
    static SHIP: LazyLock<ultron_regex::Regex> = LazyLock::new(|| {
        ultron_regex::Regex::new(r"\bgit\s+(?:-C\s+\S+\s+)?(commit|push)\b|\bgh\s+pr\s+create\b").expect("valid")
    });
    git_target_dir(typed, command, cwd, home, &SHIP)
}

fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    if raw == "~"
        && let Some(home) = home
    {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = home
    {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

fn git_target_dir(typed: &str, _command: &str, cwd: &Path, home: Option<&Path>, what: &ultron_regex::Regex) -> PathBuf {
    static GIT_C: LazyLock<ultron_regex::Regex> = LazyLock::new(|| {
        ultron_regex::Regex::new(r#"\bgit\s+-C\s+(?:"([^"]+)"|'([^']+)'|([^\s;&|)]+))\s+(?:commit|push)\b"#).expect("valid")
    });
    let base = directory_of(typed, cwd, home, what).unwrap_or_else(|| cwd.to_path_buf());
    if let Some(found) = GIT_C.captures(typed)
        && let Some(dir) = found.get(1).or_else(|| found.get(2)).or_else(|| found.get(3))
    {
        let expanded = expand_tilde(dir.as_str(), home);
        return if expanded.is_absolute() {
            expanded
        } else {
            base.join(expanded)
        };
    }
    base
}

fn directory_of(command: &str, cwd: &Path, home: Option<&Path>, what: &ultron_regex::Regex) -> Option<PathBuf> {
    static CD: LazyLock<ultron_regex::Regex> = LazyLock::new(|| {
        ultron_regex::Regex::new(r#"(?:^|[;&|(\n])\s*cd\s+(?:"([^"]+)"|'([^']+)'|([^\s;&|)'"]+))"#).expect("valid")
    });
    let before = &command[..what.find(command)?.start()];
    Some(match CD.captures_iter(before).last() {
        Some(found) => {
            let dir = found
                .get(1)
                .or_else(|| found.get(2))
                .or_else(|| found.get(3))
                .map_or("", |m| m.as_str());
            let expanded = expand_tilde(dir, home);
            if expanded.is_absolute() {
                expanded
            } else {
                cwd.join(expanded)
            }
        }
        None => cwd.to_path_buf(),
    })
}

/// A git query's output in `dir`, `None` when it fails or prints nothing.
fn git_value(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// Why `command` (as typed, quotes kept) may not open its pull request from `dir` yet: `None` when its body is a
/// file `spec_api.description` wrote for the tree committed there (the file's first line names that tree, so a
/// commit after it makes it stale). The description is where the spec's acceptance items, the recorded checks and
/// the change's purposes are held against the diff (spec_api.py); this only checks that it was done for this tree.
fn description_refusal(command: &str, dir: &Path) -> Option<String> {
    static BODY: LazyLock<ultron_regex::Regex> = LazyLock::new(|| {
        ultron_regex::Regex::new(r#"(?:--body-file|\s-F)(?:\s+|=)(?:"([^"]*)"|'([^']*)'|([^\s;&|)]+))"#).expect("valid")
    });
    let tree = git_value(dir, &["rev-parse", "HEAD^{tree}"])?;
    let path = BODY
        .captures(command)
        .and_then(|found| found.get(1).or_else(|| found.get(2)).or_else(|| found.get(3)))
        .map(|path| dir.join(path.as_str()));
    let described = path
        .and_then(|path| std::fs::read_to_string(path).ok())
        .is_some_and(|text| text.lines().next() == Some(format!("<!-- ultron-description tree={tree} -->").as_str()));
    (!described).then(|| {
        format!(
            "the description comes from the diff: run `import spec_api; path = spec_api.description(cwd={:?})`              (it names what is still open, if anything), then open the pull request with `--body-file <path>` in              place of --fill or --body. A commit after it needs a new one.",
            dir.display().to_string()
        )
    })
}

/// The tree the description kept in `dir`'s repository was written for, when it is not the one committed there now:
/// (described, committed). A push of the second makes a pull request's body describe a change it no longer carries.
fn stale_description(dir: &Path) -> Option<(String, String)> {
    let tree = git_value(dir, &["rev-parse", "HEAD^{tree}"])?;
    let git_dir = git_value(dir, &["rev-parse", "--absolute-git-dir"])?;
    let text = std::fs::read_to_string(Path::new(&git_dir).join("ultron-review/description.md")).ok()?;
    let described = text
        .lines()
        .next()?
        .strip_prefix("<!-- ultron-description tree=")?
        .strip_suffix(" -->")?;
    (described != tree).then(|| (described.to_string(), tree))
}

/// Why a pull request may not be opened from `dir` yet: `None` when `/review` wrote a receipt for the tree committed
/// there and no confirmed finding is left unwaived. Unreadable state refuses. From the branch's second review round
/// (the receipt's `round`, 1 when absent) confirmed findings are waived and listed, not fixed and reviewed again:
/// each fix commit is a new tree, so asking for another review would never end.
const GATE_LOOSENING_MARKERS: &[&str] = &[
    "#[allow(",
    "#[ignore]",
    "eslint-disable",
    "# noqa",
    "type: ignore",
    "@ts-ignore",
    "@ts-expect-error",
];

fn gate_loosening_notes(root: &Path, base: &str) -> String {
    let Ok(output) = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["diff", "-U0", base])
        .output()
    else {
        return String::new();
    };
    if !output.status.success() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut current_file = String::new();
    let mut hits = Vec::new();
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("+++ b/") {
            current_file = path.to_string();
            continue;
        }
        let Some(added) = line.strip_prefix('+') else {
            continue;
        };
        if added.starts_with("++") {
            continue;
        }
        if let Some(marker) = GATE_LOOSENING_MARKERS.iter().find(|marker| added.contains(**marker)) {
            hits.push(format!("  - {current_file}: `{marker}` in `{}`", added.trim()));
            if hits.len() >= 10 {
                break;
            }
        }
    }
    if hits.is_empty() {
        return String::new();
    }
    format!(
        "\n[countersign] Added gate-loosening suppressions detected (pstack autopilot-full step 6 requires \
         verifier proof + explicit root countersign before shipping):\n{}",
        hits.join("\n")
    )
}

fn git_patch_id(dir: &Path, rev: &str) -> Option<String> {
    let show = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["show", "--format=", "--patch", rev])
        .output()
        .ok()?;
    if !show.status.success() || show.stdout.is_empty() {
        return None;
    }
    let mut patch_cmd = Command::new("git")
        .args(["patch-id", "--stable"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    if let Some(mut stdin) = patch_cmd.stdin.take() {
        use std::io::Write;
        stdin.write_all(&show.stdout).ok()?;
    }
    let output = patch_cmd.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()?
        .split_whitespace()
        .next()
        .map(str::to_string)
}

fn verifier_receipt_refusal(dir: &Path) -> Option<String> {
    let head = git_value(dir, &["rev-parse", "HEAD"])?;
    let tree = git_value(dir, &["rev-parse", "HEAD^{tree}"])?;
    let git_dir = git_value(dir, &["rev-parse", "--absolute-git-dir"])?;
    let receipt_path = Path::new(&git_dir).join("ultron-review/verifier-receipt.json");
    let receipt = std::fs::read_to_string(&receipt_path)
        .ok()
        .and_then(|text| ultron_json::from_json_str::<Value>(&text).ok());
    let valid = receipt.as_ref().is_some_and(|entry| {
        let patch_matches = entry.at("patchId")
            .as_str()
            .filter(|pid| !pid.is_empty())
            .is_some_and(|pid| git_patch_id(dir, "HEAD").as_deref() == Some(pid));

        let sha_matches = entry.at("head").as_str() == Some(head.as_str())
        || entry.at("tree").as_str() == Some(tree.as_str())
        || patch_matches;
        let verdict_ok = matches!(entry.at("verdict").as_str(), Some("PASS" | "PASS+NOTES"));
        let model_ok = entry.at("verifierModel")
            .as_str()
            .is_some_and(|model| !model.trim().is_empty());
        sha_matches && verdict_ok && model_ok
    });
    if valid {
        return attestation_refusal(dir, Path::new(&git_dir));
    }
    let short_head = &head[..head.len().min(8)];
    Some(format!(
        concat!(
            "independent verifier comes first: `gh pr merge` requires a verified PASS/PASS+NOTES ",
            "receipt at {} for HEAD {} (fields: head, tree, verdict, verifierModel, evidence). ",
            "Spawn an independent verifier on state[\"models\"][\"judgment\"] to prove behavior ",
            "on the real surface, write the receipt, then re-run `gh pr merge`."
        ),
        receipt_path.display(),
        short_head,
    ))
}

fn attestation_refusal(dir: &Path, git_dir: &Path) -> Option<String> {
    let path = git_dir.join("ultron-review/pre-pr-attestation.json");
    if !path.is_file() {
        return None;
    }
    let root = host::loki_guard::git_root(dir)?;
    let raw = std::fs::read_to_string(&path).ok()?;
    let envelope: Value = ultron_json::from_json_str(&raw).ok()?;
    let policy_sha = loki::attest::policy_bundle_sha256(&root);
    match loki::attest::verify_envelope(&envelope, None, Some(&policy_sha)) {
        Ok(verified) if verified.passed && verified.blocking_count == 0 => None,
        Ok(verified) => Some(format!(
            "loki attestation at {} did not pass (blocking={}): re-run pre-PR checks before merging.",
            path.display(),
            verified.blocking_count
        )),
        Err(reason) => Some(format!(
            "loki attestation at {} failed verification ({reason}): re-run pre-PR checks before merging.",
            path.display()
        )),
    }
}

fn git_diff_text(root: &Path, args: &[&str]) -> String {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map_or_else(String::new, |out| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn write_pre_pr_attestation(root: &Path, targets: &[String], warning_count: usize) {
    let Some(git_dir) = git_value(root, &["rev-parse", "--absolute-git-dir"]) else {
        return;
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
    let dest = Path::new(&git_dir).join("ultron-review/pre-pr-attestation.json");
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text = ultron_json::to_json_string_pretty(&envelope);
    let _ = std::fs::write(dest, format!("{text}\n"));
}

fn pre_pr_refusal(dir: &Path) -> Option<String> {
    let root = host::loki_guard::git_root(dir)?;
    let dirty = git_value(&root, &["status", "--porcelain", "--untracked-files=no"]).unwrap_or_default();
    if !dirty.is_empty() {
        return Some(format!(
            "self-review comes first: tracked uncommitted changes remain in {}. Commit or stash them \
             so the reviewed tree matches the PR head, then re-run `gh pr create`.",
            root.display()
        ));
    }

    let base = git_value(&root, &["merge-base", "HEAD", "origin/HEAD"]).unwrap_or_else(|| "HEAD~1".into());
    git_value(&root, &["rev-parse", "--verify", &base])?;

    let changed: Vec<String> = git_diff_text(&root, &["diff", "--name-only", &base])
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    let report = loki::pre_pr::run_pre_pr(
        &root,
        &loki::pre_pr::PrePrOptions {
            base: base.clone(),
            warn_loc: loki::pre_pr::DEFAULT_WARN_LOC,
            block_loc: loki::pre_pr::DEFAULT_BLOCK_LOC,
            block_files: loki::pre_pr::DEFAULT_BLOCK_FILES,
            run_ci: true,
            stress_tests: true,
        },
    );

    if !report.passed() {
        let count = report.blocking.len();
        let list = report.blocking.join("\n- ");
        return Some(format!(
            "loki pre-pr gate blocked `gh pr create` ({count} blocking finding(s)):\n- {list}\n\
             Fix these and re-run `gh pr create`."
        ));
    }

    let verify_report = verify_store::gate::run_verify_gate(&root, &verify_store::gate::VerifyGateOptions::full(base));
    if !verify_report.passed() {
        let count = verify_report.blocking.len();
        let list = verify_report.blocking.join("\n- ");
        return Some(format!(
            "verify-store pre-pr gate blocked `gh pr create` ({count} blocking finding(s)):\n- {list}\n\
             Fix these and re-run `gh pr create`."
        ));
    }

    write_pre_pr_attestation(&root, &changed, report.warnings.len() + verify_report.warnings.len());
    None
}

fn receipt_refusal(dir: &Path) -> Option<String> {
    let git = |args: &[&str]| git_value(dir, args);
    let how = format!(
        "commit the change, run `import review_api; review = await review_api.run(rlm, \"\", cwd={:?}); \
         print(review.report)`, then run the command again",
        dir.display().to_string()
    );
    let Some(tree) = git(&["rev-parse", "HEAD^{tree}"]) else {
        return Some(format!(
            "self-review comes first: no commit to review in {}; {how}.",
            dir.display()
        ));
    };
    let receipt = git(&["rev-parse", "--absolute-git-dir"])
        .and_then(|git_dir| std::fs::read_to_string(Path::new(&git_dir).join("ultron-review/receipt.json")).ok())
        .and_then(|text| ultron_json::from_json_str::<Value>(&text).ok())
        .filter(|receipt| receipt.at("tree").as_str() == Some(tree.as_str()));
    let Some(receipt) = receipt else {
        return Some(format!(
            "self-review comes first: the committed tree {} has not been reviewed (a commit after a review needs a \
             new one); {how}.",
            &tree[..tree.len().min(8)]
        ));
    };
    let confirmed = receipt.at("confirmed").as_u64().unwrap_or(u64::MAX);
    let incomplete = receipt.at("incomplete").as_bool() != Some(false);
    let waived = receipt.at("waived")
        .as_str()
        .is_some_and(|reason| reason.trim().chars().count() >= 12);
    ((confirmed > 0 || incomplete) && !waived).then(|| {
        let dir = dir.display().to_string();
        if !incomplete && receipt.at("round").as_u64().unwrap_or(1) >= 2 {
            return format!(
                "self-review comes first: the review of this tree confirmed {confirmed} finding(s), and the review \
                 rounds are used up (one review, one fix round). Stop fixing: record the remaining findings with \
                 `review_api.waive(\"<reason>\", cwd={dir:?})` and list them in the pull request's description."
            );
        }
        let unfinished = if incomplete {
            " and did not finish (see its report)"
        } else {
            ""
        };
        format!(
            "self-review comes first: the review of this tree confirmed {confirmed} finding(s){unfinished}. Fix \
             them, commit and review again (raise --budget for an unfinished one); or, for findings that are wrong \
             or belong in a follow-up, record why with \
             `review_api.waive(\"<reason>\", cwd={dir:?})` and say so in the pull request's description."
        )
    })
}

/// `text` whole when it fits [`MAX_TEXT_CHARS`]; otherwise its paragraphs up to the bound, the headings of the
/// sections left out, and where to read them (a pointer alone was not followed).
pub fn excerpt(text: &str, file: &str) -> String {
    if text.chars().count() <= MAX_TEXT_CHARS {
        return text.to_string();
    }
    let bound = text.char_indices().nth(MAX_TEXT_CHARS).map_or(text.len(), |(at, _)| at);
    let mut cut = text[..bound].rfind("\n\n").unwrap_or(bound);
    while let Some(at) = text[..cut].rfind("\n\n")
        && text[at + 2..cut].starts_with('#')
    {
        cut = at;
    }
    let rest: Vec<&str> = text[cut..]
        .lines()
        .filter(|line| line.starts_with("## "))
        .map(|line| line.trim_start_matches("## "))
        .collect();
    if rest.is_empty() {
        format!(
            "{}\n\n[The rest is in {file}: read it before you act on it.]",
            text[..cut].trim_end()
        )
    } else {
        format!(
            "{}\n\n[The rest, {}, is in {file}: read it before you act on it.]",
            text[..cut].trim_end(),
            rest.join(" · ")
        )
    }
}

/// The `## heading` section of `text`, heading included, up to the next `## ` heading.
pub fn section<'a>(text: &'a str, heading: &str) -> Option<&'a str> {
    let start = text.find(&format!("\n## {heading}\n"))? + 1;
    let end = text[start + 3..].find("\n## ").map_or(text.len(), |at| start + 3 + at);
    Some(text[start..end].trim_end())
}

/// One rule: a change to a file matching `paths` brings `skill`.
pub struct Rule {
    pub skill: String,
    pub situation: String,
    pub paths: Vec<Glob>,
}

/// The rules of `settings` (`situationalSkills`), without those whose skill is always on. A rule with no skill or
/// no valid path is left out.
pub fn rules(settings: &Value) -> Vec<Rule> {
    let always: HashSet<&str> = settings.at("alwaysSkills")
        .as_array()
        .map_or_else(Default::default, |names| names.iter().filter_map(Value::as_str).collect());
    let rule = |skill: &str, situation: &str, paths: &mut dyn Iterator<Item = &str>| {
        let paths: Vec<Glob> = paths.filter_map(|pattern| Glob::new(pattern).ok()).collect();
        (!skill.is_empty() && !paths.is_empty() && !always.contains(skill)).then(|| Rule {
            skill: skill.to_string(),
            situation: if situation.is_empty() {
                "You changed a matching file".to_string()
            } else {
                situation.to_string()
            },
            paths,
        })
    };
    match &settings.at("situationalSkills") {
        Value::Null => DEFAULT_RULES
            .iter()
            .filter_map(|(skill, situation, paths)| rule(skill, situation, &mut paths.iter().copied()))
            .collect(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                let paths = item.at("paths").as_array()?;
                rule(
                    item.at("skill").as_str()?,
                    item.at("situation").as_str().unwrap_or_default(),
                    &mut paths.iter().filter_map(Value::as_str),
                )
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// A skill's file and its text without the frontmatter, by name.
pub type Resolve = dyn Fn(&str) -> Option<(String, String)> + Send + Sync;
/// Whether engineering mode is on now.
pub type Engineering = dyn Fn() -> bool + Send + Sync;

pub struct SituationalSkills {
    rules: Vec<Rule>,
    resolve: Box<Resolve>,
    engineering: Box<Engineering>,
    /// (lane, skill) already given.
    given: Mutex<HashSet<(String, String)>>,
    /// (lane, file) changed so far, for [`MANY_FILES`].
    changed: Mutex<HashSet<(String, String)>>,
    self_review: SelfReview,
    /// Where the session's commands run, for the receipt of a pull request.
    cwd: PathBuf,
    /// Home directory for expanding `~` in `cd` / `git -C` targets.
    home: Option<PathBuf>,
    /// Which hygiene notes the first commit or push of a lane is shown for the whole change.
    hygiene: loki::hygiene::Level,
}

impl SituationalSkills {
    pub fn new(rules: Vec<Rule>, resolve: Box<Resolve>, engineering: Box<Engineering>) -> SituationalSkills {
        SituationalSkills {
            rules,
            resolve,
            engineering,
            given: Mutex::new(HashSet::new()),
            changed: Mutex::new(HashSet::new()),
            self_review: SelfReview::Require,
            cwd: PathBuf::new(),
            home: None,
            hygiene: loki::hygiene::Level::Off,
        }
    }

    pub fn with_hygiene(mut self, level: loki::hygiene::Level) -> SituationalSkills {
        self.hygiene = level;
        self
    }

    /// Hygiene notes for every line the change in `dir`'s repository adds against where it left the default
    /// branch (HEAD without one): the per-write notes are advisory, one cell late and blind to committed lines.
    fn hygiene_notes(&self, dir: &Path) -> String {
        let Some(root) = host::loki_guard::git_root(dir) else {
            return String::new();
        };
        let base = git_value(&root, &["merge-base", "HEAD", "origin/HEAD"]).unwrap_or_else(|| "HEAD".into());
        let notes = loki::hygiene::changed(&root, &base, self.hygiene);
        let mut out = String::new();
        if !notes.is_empty() {
            out.push_str(&format!(
                "\nHygiene and nits findings on the lines this change adds; fix each before shipping:\n{}",
                notes.join("\n")
            ));
        }
        out.push_str(&gate_loosening_notes(&root, &base));
        out
    }

    /// Clear delivered skills for `lane` (called after context compaction so situational principles apply again).
    pub fn rearm(&self, lane: &str) {
        jsrt::sync::lock(&self.given).retain(|(l, _)| l != lane);
    }

    /// What shipping asks, for commands that run in `cwd`.
    pub fn with_self_review(mut self, self_review: SelfReview, cwd: &Path) -> SituationalSkills {
        (self.self_review, self.cwd) = (self_review, cwd.to_path_buf());
        self
    }

    /// `skill` for `lane` once, introduced by `head`: its `## part` section when it has one (the part to act on,
    /// with where the rest lives), else the skill whole when short or excerpted when long.
    fn give_part(&self, lane: &str, skill: &str, head: String, part: &str) -> Option<String> {
        let mut given = jsrt::sync::lock(&self.given);
        if given.contains(&(lane.to_string(), skill.to_string())) {
            return None;
        }
        let (file, text) = (self.resolve)(skill)?;
        given.insert((lane.to_string(), skill.to_string()));
        let dir = Path::new(&file)
            .parent()
            .map_or_else(String::new, |dir| dir.display().to_string());
        Some(match section(text.trim(), part) {
            Some(body) => format!(
                "{head}\n{body}\n\n[Paths are relative to {dir}. Pick the playbook now and read it before the next edit; \
                 the whole skill is {file}.]"
            ),
            None => format!("{head}\n{}", excerpt(text.trim(), &file)),
        })
    }

    /// `skill` for `lane` once, introduced by `head`; whole when short, excerpted when long.
    fn give(&self, lane: &str, skill: &str, head: String) -> Option<String> {
        let mut given = jsrt::sync::lock(&self.given);
        if given.contains(&(lane.to_string(), skill.to_string())) {
            return None;
        }
        let (file, text) = (self.resolve)(skill)?;
        given.insert((lane.to_string(), skill.to_string()));
        Some(format!("{head}\n{}", excerpt(text.trim(), &file)))
    }

    /// [`MANY_FILES_SKILL`] once `lane` has written [`MANY_FILES`] files; it does not count toward [`PER_CELL`].
    pub fn many_files(&self, lane: &str, paths: &[String]) -> Option<String> {
        let count = {
            let mut changed = jsrt::sync::lock(&self.changed);
            changed.extend(paths.iter().map(|path| (lane.to_string(), path.clone())));
            changed.iter().filter(|(l, _)| l == lane).count()
        };
        (count >= MANY_FILES).then(|| {
            self.give_part(
                lane,
                MANY_FILES_SKILL,
                format!("[skill] You changed {count} files: {MANY_FILES_SKILL} applies from here on."),
                MANY_FILES_PART,
            )
        })?
    }

    /// The text for a cell on `lane` that changed `paths` (relative to the session directory, with `/`).
    pub fn text_for(&self, lane: &str, paths: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for rule in &self.rules {
            if out.len() == PER_CELL {
                break;
            }
            let Some(path) = paths
                .iter()
                .find(|path| rule.paths.iter().any(|glob| glob.matches(path)))
            else {
                continue;
            };
            let head = format!(
                "[skill] {} ({path}): {} applies from here on.",
                rule.situation, rule.skill
            );
            out.extend(self.give(lane, &rule.skill, head));
        }
        out.extend(self.many_files(lane, paths));
        out
    }
}

impl CellObserver for SituationalSkills {
    fn enabled(&self) -> bool {
        (!self.rules.is_empty() || self.self_review != SelfReview::Off) && (self.engineering)()
    }

    fn cell_changed(&self, changes: &CellChanges, cwd: &Path, lane: &str) -> Vec<String> {
        let paths: Vec<String> = changes
            .checked
            .iter()
            .filter_map(|path| {
                inside(cwd, path).or_else(|| {
                    let dir = path.ancestors().skip(1).find(|dir| dir.is_dir())?;
                    inside(&host::loki_guard::git_root(dir)?, path)
                })
            })
            .map(|relative| relative.replace('\\', "/"))
            .collect();
        self.text_for(lane, &paths)
    }

    /// The lane's first commit or push is refused once, with [`SHIP_SKILL`]: given after it ran, the check came
    /// too late to shape it. Running the same command again goes through, except a pull request without its
    /// receipt ([`SelfReview::Require`]).
    fn before_shell(&self, typed: &str, lane: &str) -> Option<String> {
        let command = unquoted(typed);
        if self.self_review == SelfReview::Off {
            return None;
        }
        let home = self.home.as_deref();
        if let Some(dir) = merge_directory(typed, &command, &self.cwd, home) {
            return verifier_receipt_refusal(&dir);
        }
        if !ships(&command) {
            return None;
        }
        let first = !jsrt::sync::lock(&self.given).contains(&(lane.to_string(), SHIP_SKILL.to_string()));
        let ship_dir = ship_directory(typed, &command, &self.cwd, home);
        let head = format!(
            "{SHIP_SKILL} comes first: check what this change could break outside its diff, strip dead code and \
             needless comments (pstack/no-comments/SKILL.md), then run the command again (it is refused once per \
             lane).{}",
            if first {
                self.hygiene_notes(&ship_dir)
            } else {
                String::new()
            }
        );
        self.give(lane, SHIP_SKILL, head)
            .or_else(|| self.required_review_refusal(typed, &command, lane, home))
    }
}

impl SituationalSkills {
    fn required_review_refusal(&self, typed: &str, command: &str, lane: &str, home: Option<&Path>) -> Option<String> {
        if self.self_review != SelfReview::Require {
            return None;
        }
        if let Some(dir) = pr_directory(typed, command, &self.cwd, home) {
            if let Some(root) = host::loki_guard::git_root(&dir)
                && let Some(push_block) = loki::pre_pr::check_push_gate(&root, command)
            {
                return Some(push_block);
            }
            return pre_pr_refusal(&dir)
                .or_else(|| receipt_refusal(&dir))
                .or_else(|| description_refusal(typed, &dir));
        }
        let dir = push_directory(typed, command, &self.cwd, home)?;
        if let Some(root) = host::loki_guard::git_root(&dir)
            && let Some(push_block) = loki::pre_pr::check_push_gate(&root, command)
        {
            return Some(push_block);
        }
        let (described, tree) = stale_description(&dir)?;
        let mut given = jsrt::sync::lock(&self.given);
        given
            .insert((lane.to_string(), format!("description {tree}")))
            .then(|| {
                format!(
                    "the description was written for tree {}, and this push carries {}: an open pull request would \
                     describe a change it no longer carries. Run the push again (it is refused once per tree); then \
                     review the new tree, run `spec_api.description(cwd={:?})` and update the pull request with \
                     `gh pr edit --body-file <path>`.",
                    &described[..described.len().min(8)],
                    &tree[..tree.len().min(8)],
                    dir.display().to_string()
                )
            })
    }
}

/// The session's concrete observer (kept on `Stack` so compaction can [`SituationalSkills::rearm`] it),
/// or `None` when no rule applies.
pub fn build_observer(
    settings: &Value,
    cwd: &Path,
    resolve: Box<Resolve>,
    engineering: Box<Engineering>,
    hygiene: loki::hygiene::Level,
) -> Option<Arc<SituationalSkills>> {
    let (rules, self_review) = (rules(settings), self_review(settings));
    (!rules.is_empty() || self_review != SelfReview::Off).then(|| {
        Arc::new(
            SituationalSkills::new(rules, resolve, engineering)
                .with_self_review(self_review, cwd)
                .with_hygiene(hygiene),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_shell_subcommands_still_trigger_ship_guard() {
        assert!(ships(&unquoted(r#"bash -c "git push origin main""#)));
        assert!(ships(&unquoted(r#"sh -ec 'git commit -m "msg"'"#)));
        assert!(!ships(&unquoted(r#"rg "git push" src/"#)));
    }

    #[test]
    fn directory_of_handles_quoted_and_tilde_paths() {
        let cwd = Path::new("/work");
        let home = Path::new("/home/tester");
        let quoted_cmd = r#"cd "my repo" && git push"#;
        assert_eq!(
            push_directory(quoted_cmd, &unquoted(quoted_cmd), cwd, Some(home)),
            Some(PathBuf::from("/work/my repo"))
        );
        let tilde_cmd = "cd ~/proj && git push";
        assert_eq!(
            push_directory(tilde_cmd, &unquoted(tilde_cmd), cwd, Some(home)),
            Some(PathBuf::from("/home/tester/proj"))
        );
    }

    #[test]
    fn verifier_receipt_gates_gh_pr_merge() {
        let dir = crate::test_tmp::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(repo)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "init"]);

        let head = git_value(repo, &["rev-parse", "HEAD"]).unwrap();
        let tree = git_value(repo, &["rev-parse", "HEAD^{tree}"]).unwrap();
        let git_dir = git_value(repo, &["rev-parse", "--absolute-git-dir"]).unwrap();
        let receipt_path = Path::new(&git_dir).join("ultron-review/verifier-receipt.json");

        assert!(verifier_receipt_refusal(repo).is_some());

        std::fs::create_dir_all(receipt_path.parent().unwrap()).unwrap();
        std::fs::write(
            &receipt_path,
            json!({
                "head": head,
                "tree": tree,
                "verdict": "FAIL",
                "verifierModel": "claude-code/sonnet"
            })
            .to_string(),
        )
        .unwrap();
        assert!(verifier_receipt_refusal(repo).is_some());

        std::fs::write(
            &receipt_path,
            json!({
                "head": "0000000000000000000000000000000000000000",
                "tree": "0000000000000000000000000000000000000000",
                "verdict": "PASS",
                "verifierModel": "claude-code/sonnet"
            })
            .to_string(),
        )
        .unwrap();
        assert!(verifier_receipt_refusal(repo).is_some());

        std::fs::write(
            &receipt_path,
            json!({
                "head": head,
                "tree": tree,
                "verdict": "PASS",
                "verifierModel": "claude-code/sonnet",
                "evidence": "ran verify-ultron"
            })
            .to_string(),
        )
        .unwrap();
        assert!(verifier_receipt_refusal(repo).is_none());

        let patch_id = git_patch_id(repo, "HEAD").expect("patch id for commit");
        std::fs::write(
            &receipt_path,
            json!({
                "head": "1111111111111111111111111111111111111111",
                "tree": "2222222222222222222222222222222222222222",
                "patchId": patch_id,
                "verdict": "PASS+NOTES",
                "verifierModel": "claude-code/sonnet",
                "evidence": "carried across clean rebase"
            })
            .to_string(),
        )
        .unwrap();
        assert!(verifier_receipt_refusal(repo).is_none());
    }

    fn run_test_git(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn pre_pr_refuses_dirty_tracked_tree_and_short_waiver() {
        let dir = crate::test_tmp::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let repo = dir.path();
        run_test_git(repo, &["init", "-q"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run_test_git(repo, &["add", "README.md"]);
        run_test_git(repo, &["commit", "-q", "-m", "init"]);

        assert!(pre_pr_refusal(repo).is_none());

        std::fs::write(repo.join("README.md"), "dirty\n").unwrap();
        let dirty_refusal = pre_pr_refusal(repo).expect("dirty tracked tree must refuse");
        assert!(dirty_refusal.contains("tracked uncommitted changes"));

        run_test_git(repo, &["checkout", "--", "README.md"]);
        let tree = git_value(repo, &["rev-parse", "HEAD^{tree}"]).unwrap();
        let git_dir = git_value(repo, &["rev-parse", "--absolute-git-dir"]).unwrap();
        let receipt_path = Path::new(&git_dir).join("ultron-review/receipt.json");
        std::fs::create_dir_all(receipt_path.parent().unwrap()).unwrap();

        let short_receipt = json!({ "tree": tree, "confirmed": 1, "incomplete": false, "waived": "ok" });
        std::fs::write(&receipt_path, short_receipt.to_string()).unwrap();
        assert!(receipt_refusal(repo).is_some(), "trivial waiver must be rejected");

        let valid_receipt = json!({
            "tree": tree,
            "confirmed": 1,
            "incomplete": false,
            "waived": "false positive in legacy fixture, tracked in #123"
        });
        std::fs::write(&receipt_path, valid_receipt.to_string()).unwrap();
        assert!(receipt_refusal(repo).is_none(), "substantive waiver must pass");
    }

    #[test]
    fn pre_pr_refusal_runs_full_loki_pre_pr_and_writes_attestation() {
        let dir = crate::test_tmp::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let repo = dir.path();
        run_test_git(repo, &["init", "-q"]);
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(repo.join(".github/workflows/check.yml"), "name: Branch Name Check\n").unwrap();
        run_test_git(repo, &["add", ".github/workflows/check.yml"]);
        run_test_git(repo, &["commit", "-q", "-m", "init"]);
        assert!(pre_pr_refusal(repo).is_none(), "1-commit repo must return None cleanly");

        run_test_git(repo, &["checkout", "-q", "-b", "feat/valid-branch"]);
        std::fs::write(repo.join("NOTES.md"), "doc update \u{202E} hidden\n").unwrap();
        run_test_git(repo, &["add", "NOTES.md"]);
        run_test_git(repo, &["commit", "-q", "-m", "docs with trojan unicode"]);

        let refusal = pre_pr_refusal(repo).expect("run_pre_pr must block trojan unicode");
        assert!(refusal.contains("loki pre-pr gate blocked"), "got: {refusal}");

        std::fs::write(repo.join("NOTES.md"), "clean doc update\n").unwrap();
        run_test_git(repo, &["add", "NOTES.md"]);
        run_test_git(repo, &["commit", "-q", "--amend", "-m", "clean docs"]);
        assert!(pre_pr_refusal(repo).is_none(), "clean diff must pass run_pre_pr");
        let git_dir = git_value(repo, &["rev-parse", "--absolute-git-dir"]).unwrap();
        assert!(
            Path::new(&git_dir)
                .join("ultron-review/pre-pr-attestation.json")
                .is_file()
        );
    }
}

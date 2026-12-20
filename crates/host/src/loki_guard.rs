//! Ultron's built-in Loki guardrails, running the Rust Loki engine in-process.

use crate::file_hooks::{AfterCellReport, AfterOutcome, CellChanges, FileWriteGuard, Verdict, inside};
use loki::CheckError;
use loki::run::Report;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use ultron_json::{JsonMap, JsonValue};

/// Files one after-cell check takes; the rest are named as not checked.
const MAX_HOOK_FILES: usize = 40;

fn count_noun(total: usize, noun: &str) -> String {
    format!("{total} {noun}{}", if total == 1 { "" } else { "s" })
}

/// A `.loki/` file whose content matches HEAD is not treated as a policy edit.
fn loki_file_as_committed(root: &Path, relative: &str) -> bool {
    if !relative.starts_with(".loki/") {
        return false;
    }
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    git(&["ls-files", "--error-unmatch", "--", relative])
        && git(&["diff", "--quiet", "HEAD", "--", relative])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LokiMode {
    On,
    Advise,
    Off,
}

/// `ULTRON_LOKI_TIMEOUT_MS`: positive safe integer ms limit, else `None` (no limit).
pub fn loki_timeout(value: Option<&str>) -> Option<std::time::Duration> {
    let millis: f64 = value?.trim().parse().ok()?;
    (jsrt::number::is_safe_integer(millis) && millis > 0.0)
        .then(|| std::time::Duration::from_millis(millis as u64))
}

/// `ULTRON_LOKI` (`off` | `advise` | `on`), else `loki.mode` setting, else `On`.
pub fn loki_mode(env: Option<&str>, settings: &JsonMap) -> LokiMode {
    let raw = env
        .map(|val| val.trim().to_ascii_lowercase())
        .filter(|val| !val.is_empty());
    match raw.as_deref() {
        Some(val) if jsrt::env::flag_off_or_none(Some(val)) => LokiMode::Off,
        Some("advise") => LokiMode::Advise,
        Some(_) => LokiMode::On,
        None => match settings.get("mode").and_then(JsonValue::as_str) {
            Some("off") => LokiMode::Off,
            Some("advise") => LokiMode::Advise,
            _ => LokiMode::On,
        },
    }
}

fn git_rev_parse(cwd: &Path, flag: &str) -> Option<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", flag])
        .current_dir(cwd)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !raw.is_empty()).then(|| PathBuf::from(raw))
}

/// The Git work tree containing `cwd`, or None outside one.
pub fn git_root(cwd: &Path) -> Option<PathBuf> {
    git_rev_parse(cwd, "--show-toplevel")
}

/// Absolute `.git` directory for `root`, or None outside a Git repository.
pub fn git_dir_for(root: &Path) -> Option<PathBuf> {
    git_rev_parse(root, "--absolute-git-dir")
}

fn git_common_dir(cwd: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--git-common-dir"])
        .current_dir(cwd)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() || raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    let resolved = if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    };
    Some(std::fs::canonicalize(&resolved).unwrap_or(resolved))
}

fn same_git_repo(left: &Path, right: &Path) -> bool {
    match (git_common_dir(left), git_common_dir(right)) {
        (Some(lhs), Some(rhs)) => lhs == rhs,
        _ => false,
    }
}

struct ImpactCache {
    graph: loki::graph_jepa::RepoGraph,
    cochange: loki::impact::CochangeIndex,
    all_files: Vec<String>,
}

pub struct LokiGuard {
    root: PathBuf,
    mode: LokiMode,
    session_id: String,
    shown_notices: Mutex<Vec<String>>,
    open: Mutex<HashMap<&'static str, HashMap<String, HashSet<String>>>>,
    paused_shown: AtomicBool,
    hook: HookRunner,
    custom_hook: bool,
    post_write: bool,
    timeout: Option<std::time::Duration>,
    hygiene: loki::hygiene::Level,
    impact_cache: Mutex<HashMap<PathBuf, ImpactCache>>,
}

/// Runs Loki's post-write `hook` on repository-relative files.
pub type HookRunner =
    std::sync::Arc<dyn Fn(&Path, &[String]) -> Result<Report, CheckError> + Send + Sync>;

struct Unseen {
    fresh: Vec<String>,
    earlier: usize,
    paths: Vec<String>,
}

impl LokiGuard {
    pub fn new(root: impl Into<PathBuf>, mode: LokiMode) -> Self {
        LokiGuard {
            root: root.into(),
            mode,
            session_id: "default".into(),
            shown_notices: Mutex::new(Vec::new()),
            open: Mutex::new(HashMap::new()),
            paused_shown: AtomicBool::new(false),
            hook: std::sync::Arc::new(|root: &Path, files: &[String]| {
                loki::run::hook(root, files, None)
            }),
            custom_hook: false,
            post_write: true,
            timeout: None,
            hygiene: loki::hygiene::Level::Off,
            impact_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = id.into();
        self
    }

    pub fn with_hygiene(mut self, level: loki::hygiene::Level) -> Self {
        self.hygiene = level;
        self
    }

    pub fn with_timeout(mut self, timeout: Option<std::time::Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_post_write(mut self, post_write: bool) -> Self {
        self.post_write = post_write;
        self
    }

    pub fn with_project_python(mut self, python: Option<String>) -> Self {
        self.hook = std::sync::Arc::new(move |root: &Path, files: &[String]| {
            loki::run::hook(root, files, python.as_deref())
        });
        self.custom_hook = false;
        self
    }

    pub fn with_hook(mut self, hook: HookRunner) -> Self {
        self.hook = hook;
        self.custom_hook = true;
        self
    }

    fn unseen(&self, root: &Path, tier: &'static str, lines: &[String], checked: &[String]) -> Unseen {
        let mut open = jsrt::sync::lock(&self.open);
        let memory = open.entry(tier).or_default();
        let mut now: HashMap<String, HashSet<String>> = HashMap::new();
        let mut fresh = Vec::new();
        let mut stale: Vec<String> = Vec::new();

        for line in lines {
            let (path, key) = loki::finding_key(root, line);
            let seen_before = !path.is_empty()
                && memory.get(&path).is_some_and(|keys| keys.contains(&key));
            if seen_before && !stale.contains(&path) {
                stale.push(path.clone());
            } else if !seen_before {
                fresh.push(line.clone());
            }
            if !path.is_empty() {
                now.entry(path).or_default().insert(key);
            }
        }

        for path in checked {
            memory.remove(path);
        }
        memory.extend(now);

        Unseen {
            earlier: lines.len() - fresh.len(),
            fresh,
            paths: stale,
        }
    }

    fn notice(&self, lines: &[String]) -> Option<String> {
        let mut shown = jsrt::sync::lock(&self.shown_notices);
        let mut fresh = Vec::new();
        for line in lines {
            if shown.contains(line) {
                continue;
            }
            shown.push(line.clone());
            let trimmed = line.strip_prefix("NOT CHECKED").unwrap_or(line).trim_start();
            fresh.push(trimmed.to_string());
        }
        (!fresh.is_empty())
            .then(|| format!("not checked in this session (said once): {}", fresh.join("; ")))
    }

    fn refused(&self, reason: String, advise: &str) -> Verdict {
        if self.mode == LokiMode::Advise {
            Verdict::Allow(Some(format!("{advise}:\n{reason}")))
        } else {
            Verdict::Block(reason)
        }
    }

    fn target_root_and_relative(&self, path: &Path) -> Option<(PathBuf, String)> {
        if let Some(relative) = inside(&self.root, path) {
            return Some((self.root.clone(), relative));
        }
        let root = path
            .ancestors()
            .skip(1)
            .find(|dir| dir.is_dir())
            .and_then(git_root)
            .filter(|root| root.join(".loki").is_dir() || same_git_repo(&self.root, root))?;
        let relative = inside(&root, path)?;
        Some((root, relative))
    }
}

impl FileWriteGuard for LokiGuard {
    fn name(&self) -> &str {
        "Loki"
    }

    fn timeout(&self) -> Option<std::time::Duration> {
        self.timeout
    }

    fn checks_command(&self, command: &str) -> bool {
        self.checks_shell()
            && (crate::file_hooks::may_write_files(command)
                || loki::pre_pr::command_invokes_push_or_pr(command)
                || loki::taint::is_outbound_shell_command(command))
    }

    fn before_write(&self, path: &Path, content: &str, _cwd: &Path, _lane: &str) -> Result<Verdict, String> {
        let Some((root, relative)) = self.target_root_and_relative(path) else {
            return Ok(Verdict::Allow(None));
        };
        if let Some(reason) = loki::leases::check_lease_conflict(&root, &relative, &self.session_id) {
            return Ok(self.refused(reason, "would block leased write (advise-only mode)"));
        }
        let mut report = match loki::run::protect_write(&root, &relative, content) {
            Ok(report) => report,
            Err(error) => {
                return Ok(self.refused(
                    format!("loki: {}", error.describe()),
                    "would block this write (advise-only mode)",
                ));
            }
        };
        // `protect_write` checks leases against `$LOKI_SESSION_ID`; drop self-owned conflicts.
        let own_lease = format!(
            "loki/lease-conflict: file is leased by active session `{}`",
            self.session_id
        );
        report.blocking.retain(|line| !line.contains(&own_lease));
        if report.blocked() {
            return Ok(self.refused(
                report.refusal_lines().join("\n"),
                "would block this write (advise-only mode)",
            ));
        }
        let not_checked: Vec<String> = report.not_checked().cloned().collect();
        let mut lines: Vec<String> = report.advisory().cloned().collect();
        lines.extend(self.notice(&not_checked));
        Ok(Verdict::Allow((!lines.is_empty()).then(|| lines.join("\n"))))
    }

    fn watches_cells(&self) -> bool {
        self.post_write && self.mode != LokiMode::Off
    }

    fn after_cell_changes(
        &self,
        changes: &CellChanges,
        _cwd: &Path,
        _lane: &str,
    ) -> Result<Option<AfterCellReport>, String> {
        let groups = self.collect_targets_by_root(changes);
        if groups.is_empty() {
            return Ok(None);
        }
        let mut sections = Vec::new();
        let mut outcome = AfterOutcome::Clean;
        for (target_root, targets) in groups {
            let Some(report) = self.check_root_targets(&target_root, &targets)? else {
                continue;
            };
            outcome = merge_outcome(outcome, report.outcome);
            if let Some(message) = report.message {
                sections.push(message);
            }
        }
        Ok((!sections.is_empty()).then(|| AfterCellReport {
            outcome,
            message: Some(sections.join("\n")),
        }))
    }

    fn after_read(&self, path: &Path, content: &str, _cwd: &Path, _lane: &str) -> Vec<String> {
        let Some((target_root, relative)) = self.target_root_and_relative(path) else {
            return Vec::new();
        };
        if loki::taint::is_confidential_path(&relative)
            && let Some(git_dir) = git_dir_for(&target_root)
        {
            loki::taint::record_read(&git_dir, &self.session_id, &relative);
        }
        let mut notes = Vec::new();
        if let Some(warning) = loki::trojan::read_trojan_warning(&relative, content) {
            notes.push(warning);
        }
        if let Some(hint) = self.impact_hint(&target_root, &relative) {
            notes.push(hint);
        }
        notes
    }

    fn before_shell(&self, command: &str, cwd: &Path) -> Result<Verdict, String> {
        if let Some(reason) = loki::pre_pr::check_push_gate(&self.root, command) {
            return Ok(self.refused(reason, "would block push/PR (advise-only mode)"));
        }
        if loki::taint::is_outbound_shell_command(command)
            && let Some(git_dir) = git_dir_for(&self.root)
            && let Some(reason) = loki::taint::check_any_active_session_sink(
                &git_dir,
                &self.session_id,
                command,
                loki::taint::PrivilegeTier::Full,
            )
        {
            return Ok(self.refused(reason, "would block outbound command (advise-only mode)"));
        }
        if !crate::file_hooks::may_write_files(command) {
            return Ok(Verdict::Allow(None));
        }
        Ok(match loki::shell::command_refusal(&self.root, command, cwd) {
            None => Verdict::Allow(None),
            Some(reason) if reason.contains("would skip Loki's write check") => {
                Verdict::Allow(Some(format!("Loki shell advisory: {}", reason.trim())))
            }
            Some(reason) => self.refused(
                reason.trim().to_string(),
                "would refuse this command (advise-only mode)",
            ),
        })
    }

    fn open_blocking(&self) -> Vec<(String, usize)> {
        if self.mode == LokiMode::Off {
            return Vec::new();
        }
        let candidates: Vec<String> = {
            let mut open = jsrt::sync::lock(&self.open);
            let Some(blocking) = open.get_mut("blocking") else {
                return Vec::new();
            };
            blocking.retain(|path, keys| {
                let exists = self.root.join(path).exists();
                let committed = loki_file_as_committed(&self.root, path);
                !keys.is_empty() && exists && !committed
            });
            let mut paths: Vec<String> = blocking.keys().cloned().collect();
            paths.sort();
            paths
        };
        if candidates.is_empty() {
            return Vec::new();
        }
        if self.post_write {
            let to_recheck: Vec<String> = candidates.iter().take(MAX_HOOK_FILES).cloned().collect();
            if let Ok(report) = (self.hook)(&self.root, &to_recheck)
                && !report.blocked_by_policy_changes()
            {
                let _ = self.unseen(&self.root, "blocking", &report.blocking, &to_recheck);
            }
        }
        let open = jsrt::sync::lock(&self.open);
        let Some(blocking) = open.get("blocking") else {
            return Vec::new();
        };
        let mut items: Vec<(String, usize)> = blocking
            .iter()
            .filter(|(_, keys)| !keys.is_empty())
            .map(|(path, keys)| (path.clone(), keys.len()))
            .collect();
        items.sort_by(|lhs, rhs| lhs.0.cmp(&rhs.0));
        items
    }
}

impl LokiGuard {
    fn check_root_targets(
        &self,
        target_root: &Path,
        targets: &[String],
    ) -> Result<Option<AfterCellReport>, String> {
        let checked: Vec<String> = targets.iter().take(MAX_HOOK_FILES).cloned().collect();
        let report = (self.hook)(target_root, &checked).map_err(|error| error.describe())?;
        if report.blocked_by_policy_changes() {
            return Ok(self.paused_report());
        }

        let (raw_hygiene, advisory): (Vec<String>, Vec<String>) = report
            .advisory()
            .cloned()
            .partition(|line| line.contains("loki/hygiene-"));
        let env_allows_hygiene = std::env::var(loki::hygiene::HYGIENE_ENV)
            .ok()
            .as_deref()
            .is_none_or(|val| !jsrt::env::flag_off_or_none(Some(val)));
        let (hygiene_gaps, hygiene): (Vec<String>, Vec<String>) = match self.hygiene {
            loki::hygiene::Level::Off => (Vec::new(), Vec::new()),
            loki::hygiene::Level::On if !self.custom_hook && env_allows_hygiene => {
                (Vec::new(), raw_hygiene)
            }
            level => loki::hygiene::written(target_root, &checked, level)
                .into_iter()
                .partition(|line| line.starts_with(loki::run::NOT_CHECKED)),
        };
        let not_checked: Vec<String> = report.not_checked().cloned().chain(hygiene_gaps).collect();

        let blocking = self.unseen(target_root, "blocking", &report.blocking, &checked);
        let advisory = self.unseen(target_root, "advisory", &advisory, &checked);
        let hygiene = self.unseen(target_root, "hygiene", &hygiene, &checked);
        let sections = self.format_after_cell_sections(
            &blocking,
            &advisory,
            &hygiene,
            &not_checked,
            targets.len() - checked.len(),
        );
        let outcome = after_cell_outcome(!report.blocking.is_empty(), &hygiene, &advisory);
        Ok((!sections.is_empty()).then(|| AfterCellReport {
            outcome,
            message: Some(sections.join("\n")),
        }))
    }

    fn collect_targets_by_root(&self, changes: &CellChanges) -> Vec<(PathBuf, Vec<String>)> {
        let mut groups: Vec<(PathBuf, Vec<String>)> = Vec::new();
        for path in changes.files.iter().chain(&changes.checked) {
            let Some((root, relative)) = self.target_root_and_relative(path) else {
                continue;
            };
            if relative == ".loki/graph.json" || loki_file_as_committed(&root, &relative) {
                continue;
            }
            push_unique_target(&mut groups, root, relative);
        }
        groups
    }

    fn impact_hint(&self, target_root: &Path, relative: &str) -> Option<String> {
        let mut cache = jsrt::sync::lock(&self.impact_cache);
        let entry = cache
            .entry(target_root.to_path_buf())
            .or_insert_with(|| build_impact_cache(target_root));
        let suggestions = loki::impact::rank_impact(
            &entry.graph,
            &entry.cochange,
            &entry.all_files,
            relative,
            3,
            loki::impact::ImpactMode::Combined,
        );
        loki::impact::format_impact_hint(relative, &suggestions)
    }

    fn paused_report(&self) -> Option<AfterCellReport> {
        if self.paused_shown.swap(true, Ordering::SeqCst) {
            return None;
        }
        let message = concat!(
            "post-write checks are paused: .loki/ has uncommitted changes, ",
            "and Loki checks against the committed policy. ",
            "Before-write checks of edit() and write() still run. ",
            "Commit .loki/ to resume them ",
            "(git add .loki && git commit -m 'Add Loki guardrails' -- .loki)."
        );
        Some(AfterCellReport {
            outcome: AfterOutcome::Clean,
            message: Some(message.into()),
        })
    }

    fn format_after_cell_sections(
        &self,
        blocking: &Unseen,
        advisory: &Unseen,
        hygiene: &Unseen,
        not_checked: &[String],
        unchecked_count: usize,
    ) -> Vec<String> {
        let mut sections = Vec::new();
        if !blocking.fresh.is_empty() {
            sections.push(format!(
                "{} from this cell's changes; fix these:\n{}",
                count_noun(blocking.fresh.len(), "new finding"),
                blocking.fresh.join("\n")
            ));
        }
        if blocking.earlier > 0 {
            sections.push(format_earlier_line(
                blocking.earlier,
                "finding",
                &blocking.paths,
                ".",
            ));
        }
        if !advisory.fresh.is_empty() {
            sections.push(format!(
                "FYI (advisory, not blocking; no change required):\n{}",
                advisory.fresh.join("\n")
            ));
        }
        if !hygiene.fresh.is_empty() {
            sections.push(format!(
                "{} on lines this cell added; fix these:\n{}",
                count_noun(hygiene.fresh.len(), "hygiene note"),
                hygiene.fresh.join("\n")
            ));
        }
        if hygiene.earlier > 0 {
            sections.push(format_earlier_line(
                hygiene.earlier,
                "hygiene note",
                &hygiene.paths,
                "; fix these.",
            ));
        }
        sections.extend(self.notice(not_checked));
        if unchecked_count > 0 {
            sections.push(format!(
                "({unchecked_count} more changed files were not checked)"
            ));
        }
        sections
    }
}

fn build_impact_cache(target_root: &Path) -> ImpactCache {
    let graph = std::fs::read_to_string(target_root.join(".loki/graph.json"))
        .ok()
        .and_then(|raw| loki::graph_jepa::RepoGraph::from_json_str(&raw))
        .unwrap_or_else(|| loki::graph_jepa::RepoGraph::build(target_root));
    let commits = loki::impact::load_recent_commits(target_root, 120);
    let cochange = loki::impact::CochangeIndex::from_commits(&commits);

    let mut files: Vec<String> = graph.nodes.keys().cloned().collect();
    for file in commits.iter().flatten() {
        if !files.contains(file) {
            files.push(file.clone());
        }
    }

    ImpactCache {
        graph,
        cochange,
        all_files: files,
    }
}

fn format_earlier_line(earlier: usize, noun: &str, paths: &[String], suffix: &str) -> String {
    let verb = if earlier == 1 { "is" } else { "are" };
    format!(
        "{} reported earlier {verb} still open in {}{suffix}",
        count_noun(earlier, noun),
        paths.join(", ")
    )
}

fn after_cell_outcome(has_blocking: bool, hygiene: &Unseen, advisory: &Unseen) -> AfterOutcome {
    if has_blocking || !hygiene.fresh.is_empty() || hygiene.earlier > 0 {
        AfterOutcome::Findings
    } else if !advisory.fresh.is_empty() {
        AfterOutcome::Advisory
    } else {
        AfterOutcome::Clean
    }
}

fn push_unique_target(groups: &mut Vec<(PathBuf, Vec<String>)>, root: PathBuf, relative: String) {
    if let Some((_, files)) = groups.iter_mut().find(|(existing, _)| *existing == root) {
        if !files.contains(&relative) {
            files.push(relative);
        }
        return;
    }
    groups.push((root, vec![relative]));
}

fn merge_outcome(current: AfterOutcome, next: AfterOutcome) -> AfterOutcome {
    match (current, next) {
        (AfterOutcome::Findings, _) | (_, AfterOutcome::Findings) => AfterOutcome::Findings,
        (AfterOutcome::Advisory, _) | (_, AfterOutcome::Advisory) => AfterOutcome::Advisory,
        (AfterOutcome::Clean, AfterOutcome::Clean) => AfterOutcome::Clean,
    }
}

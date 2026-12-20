//! Path, snapshot, shell-write detection and statistics support types for [`crate::file_hooks`].

use jsrt::sync;
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError};
use std::time::Duration;
use ultron_json::{JsonMap, JsonValue};
use ultron_regex::Regex;

/// A picture of a working directory: relative path (with `/`) to a metadata signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub root: PathBuf,
    pub entries: BTreeMap<String, String>,
    pub complete: bool,
}

pub type Snapshotter = Arc<dyn Fn(&Path) -> Result<Snapshot, String> + Send + Sync>;

/// How long an after-cell check waits for work outside the cells still running.
pub const OUTSIDE_WAIT: Duration = Duration::from_secs(60);

/// Files the session's own work changed outside the cells.
#[derive(Clone, Default)]
pub struct OutsideChanges {
    state: Arc<(Mutex<OutsideState>, Condvar)>,
}

#[derive(Default)]
struct OutsideState {
    running: usize,
    after: HashMap<PathBuf, Option<String>>,
}

/// Work outside the cells that has begun ([`OutsideChanges::begin`]).
pub struct OutsideWork {
    changes: OutsideChanges,
}

impl OutsideChanges {
    pub fn begin(&self) -> OutsideWork {
        sync::lock(&self.state.0).running += 1;
        OutsideWork {
            changes: self.clone(),
        }
    }

    pub(crate) fn wait(&self, limit: Duration) {
        let (state, ended) = &*self.state;
        let mut state = sync::lock(state);
        let end = std::time::Instant::now() + limit;
        while state.running > 0 {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return;
            }
            state = ended
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    pub(crate) fn explains(&self, path: &Path, signature: Option<&String>) -> bool {
        sync::lock(&self.state.0)
            .after
            .get(path)
            .is_some_and(|left| left.as_ref() == signature)
    }
}

impl OutsideWork {
    /// Run `work`, recording what it changed between pictures of `root` taken before and after it.
    pub fn record<R>(self, root: &Path, snapshot: &Snapshotter, work: impl FnOnce() -> R) -> R {
        let before = snapshot(root);
        let result = work();
        let (Ok(before), Ok(after)) = (before, snapshot(root)) else {
            return result;
        };
        let (added, modified, deleted, _) = diff_snapshots(&before, &after);
        let mut state = sync::lock(&self.changes.state.0);
        for relative in added.iter().chain(&modified) {
            let signature = after.entries.get(relative).cloned();
            let resolved = resolve_lexical(&after.root, relative);
            state.after.insert(resolved, signature);
        }
        for relative in &deleted {
            state.after.insert(resolve_lexical(&after.root, relative), None);
        }
        result
    }
}

impl Drop for OutsideWork {
    fn drop(&mut self) {
        let (state, ended) = &*self.changes.state;
        let mut state = sync::lock(state);
        state.running = state.running.saturating_sub(1);
        ended.notify_all();
    }
}

pub const DEFAULT_AFTER_CELL_TIMEOUT: Duration = Duration::from_secs(120);
pub const DEFAULT_BEFORE_WRITE_TIMEOUT: Duration = Duration::from_millis(5_000);

/// One guard's time and outcomes, for the RLM pane and diagnostics (`GuardStats`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuardStats {
    pub name: String,
    pub checks: u64,
    pub blocked: u64,
    pub unchecked: u64,
    pub after_checks: u64,
    pub after_findings: u64,
    pub total_ms: u64,
    pub turn_ms: u64,
}

impl GuardStats {
    /// The TS object (`fileHooks.stats()` entries).
    pub fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("name".into(), JsonValue::from(self.name.as_str()));
        map.insert("checks".into(), JsonValue::from(self.checks));
        map.insert("blocked".into(), JsonValue::from(self.blocked));
        map.insert("unchecked".into(), JsonValue::from(self.unchecked));
        map.insert("afterChecks".into(), JsonValue::from(self.after_checks));
        map.insert("afterFindings".into(), JsonValue::from(self.after_findings));
        map.insert("totalMs".into(), JsonValue::from(self.total_ms));
        map.insert("turnMs".into(), JsonValue::from(self.turn_ms));
        JsonValue::Object(map)
    }
}

/// Every guard outcome, for logs (`GuardRecord`, `ULTRON_LOKI_LOG`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardRecord {
    pub guard: String,
    pub phase: &'static str,
    pub outcome: &'static str,
    pub ms: u64,
    pub paths: Vec<String>,
    pub lane: String,
    pub detail: Option<String>,
}

impl GuardRecord {
    /// The record as TS writes it (`detail` left out when unset).
    pub fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("guard".into(), JsonValue::from(self.guard.as_str()));
        map.insert("phase".into(), JsonValue::from(self.phase));
        map.insert("outcome".into(), JsonValue::from(self.outcome));
        map.insert("ms".into(), JsonValue::from(self.ms));
        let paths = self
            .paths
            .iter()
            .map(|path| JsonValue::from(path.as_str()))
            .collect();
        map.insert("paths".into(), JsonValue::Array(paths));
        map.insert("lane".into(), JsonValue::from(self.lane.as_str()));
        if let Some(detail) = &self.detail {
            map.insert("detail".into(), JsonValue::from(detail.as_str()));
        }
        JsonValue::Object(map)
    }
}

pub type OnRecord = Arc<dyn Fn(&GuardRecord) + Send + Sync>;
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn compile_regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static pattern")
}

static DEV_NULL: LazyLock<Regex> =
    LazyLock::new(|| compile_regex(r"[0-9]*>>?\s*/dev/null(?![A-Za-z0-9_])"));
static FD_DUP: LazyLock<Regex> = LazyLock::new(|| compile_regex(r"[0-9]*>&[0-9]+"));
static WRITERS: LazyLock<[Regex; 5]> = LazyLock::new(|| {
    [
        compile_regex(r"(^|[^<>-])>{1,2}\|?(?!&)"),
        compile_regex(r"(^|[\s;&|(])(tee|cp|mv|install)\s"),
        compile_regex(r"(^|[\s;&|(])sed\s+(?:[^|;&]*\s)?(-i|--in-place)"),
        compile_regex(r"(^|[\s;&|(])perl\s+(?:[^|;&]*\s)?-[a-zA-Z]*i"),
        compile_regex(r"(^|[\s;&|(])dd\s[^|;&]*\bof="),
    ]
});

static PROTECTED_MUTATORS: LazyLock<[Regex; 4]> = LazyLock::new(|| {
    [
        compile_regex(r"(^|[\s;&|(])(rm|unlink|truncate|chmod|chown|ln|rsync|patch)\s"),
        compile_regex(r"(^|[\s;&|(])(python3?|python)\s+[^|;&]*-c\b"),
        compile_regex(r"(^|[\s;&|(])(node|ruby|perl)\s+[^|;&]*-e\b"),
        compile_regex(r"(^|[\s;&|(])((sh|bash|zsh)\s+[^|;&]*-c\b|eval\s)"),
    ]
});

/// Whether a command may write a file (redirects, `tee`, `sed -i`, `perl -i`, `cp`/`mv`/`install`, `dd of=`).
pub fn may_write_files(command: &str) -> bool {
    let text = DEV_NULL.replace_all(command, " ");
    let text = FD_DUP.replace_all(&text, " ");
    WRITERS.iter().any(|pattern| pattern.is_match(&text))
}

/// Whether a shell command may mutate or delete a protected path.
pub(crate) fn may_mutate_protected(command: &str) -> bool {
    may_write_files(command)
        || PROTECTED_MUTATORS
            .iter()
            .any(|pattern| pattern.is_match(command))
}

/// `path.resolve(cwd, path)`: lexical, `..` and `.` removed.
pub fn resolve_lexical(cwd: &Path, path: &str) -> PathBuf {
    let mut out = PathBuf::from("/");
    for component in cwd.join(path).components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            _ => {}
        }
    }
    out
}

/// `path.relative(from, to)` when `to` is inside `from`, as a `/` path; None for `from` itself or outside it.
pub fn inside(from: &Path, to: &Path) -> Option<String> {
    let relative = to.strip_prefix(from).ok()?.to_string_lossy().into_owned();
    (!relative.is_empty() && !relative.starts_with("..")).then_some(relative)
}

/// `diffSnapshots`: added, modified and deleted paths (each sorted), and whether both pictures were complete.
pub fn diff_snapshots(
    before: &Snapshot,
    after: &Snapshot,
) -> (Vec<String>, Vec<String>, Vec<String>, bool) {
    let mut added = Vec::new();
    let mut modified = Vec::new();
    for (path, value) in &after.entries {
        match before.entries.get(path) {
            None => added.push(path.clone()),
            Some(previous) if previous != value => modified.push(path.clone()),
            Some(_) => {}
        }
    }
    let deleted = before
        .entries
        .keys()
        .filter(|path| !after.entries.contains_key(*path))
        .cloned()
        .collect();
    (added, modified, deleted, before.complete && after.complete)
}

/// The first `limit` UTF-16 code units of `text` (JavaScript's `slice(0, limit)`), and total count.
pub(crate) fn js_cut(text: &str, limit: usize) -> (String, usize) {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= limit {
        return (text.to_string(), units.len());
    }
    (String::from_utf16_lossy(&units[..limit]), units.len())
}

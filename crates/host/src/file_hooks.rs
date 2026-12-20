//! Generic file-write hooks for the RLM REPL (`ultron/file-hooks.ts`):
//! 1. Before a write (blocking): `files.before_write`.
//! 2. After a cell (advisory): workspace snapshot diffs in the background.
//! 3. Before a shell command (blocking): commands that may write files.

use crate::Guard;
pub use crate::file_hooks_support::{
    Clock, GuardRecord, GuardStats, OUTSIDE_WAIT, OnRecord, OutsideChanges, OutsideWork,
};
pub use crate::file_hooks_support::DEFAULT_AFTER_CELL_TIMEOUT;
pub use crate::file_hooks_support::DEFAULT_BEFORE_WRITE_TIMEOUT;
pub use crate::file_hooks_support::{
    Snapshot, Snapshotter, diff_snapshots, inside, may_write_files, resolve_lexical,
};
use crate::file_hooks_support::{js_cut, may_mutate_protected};
use jsrt::sync;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;
use ultron_json::{JsonMap, JsonValue};

/// A guard's answer: block with a reason, or allow with an optional note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Block(String),
    Allow(Option<String>),
}

/// Files one cell changed (absolute paths).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CellChanges {
    pub files: Vec<PathBuf>,
    pub checked: Vec<PathBuf>,
    pub deleted: Vec<PathBuf>,
    pub complete: bool,
}

/// Whether an after-cell report holds something to fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterOutcome {
    Clean,
    Advisory,
    Findings,
}

/// What an after-cell check has to say (`AfterCellReport`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterCellReport {
    pub message: Option<String>,
    pub outcome: AfterOutcome,
}

/// One registered guard (Loki). `Err` means the guard could not check (the write proceeds unchecked).
pub trait FileWriteGuard: Send + Sync {
    fn name(&self) -> &str;
    fn enabled(&self) -> bool {
        true
    }
    fn list_when_disabled(&self) -> bool {
        true
    }
    fn checks_writes(&self) -> bool {
        true
    }
    fn checks_shell(&self) -> bool {
        true
    }
    fn checks_command(&self, command: &str) -> bool {
        self.checks_shell() && may_write_files(command)
    }
    fn timeout(&self) -> Option<Duration> {
        Some(DEFAULT_BEFORE_WRITE_TIMEOUT)
    }
    fn before_write(
        &self,
        _path: &Path,
        _content: &str,
        _cwd: &Path,
        _lane: &str,
    ) -> Result<Verdict, String> {
        Ok(Verdict::Allow(None))
    }
    fn after_read(&self, _path: &Path, _content: &str, _cwd: &Path, _lane: &str) -> Vec<String> {
        Vec::new()
    }
    fn before_shell(&self, _command: &str, _cwd: &Path) -> Result<Verdict, String> {
        Ok(Verdict::Allow(None))
    }
    fn before_shell_on_lane(&self, command: &str, cwd: &Path, _lane: &str) -> Result<Verdict, String> {
        self.before_shell(command, cwd)
    }
    fn watches_cells(&self) -> bool {
        false
    }
    fn after_cell_changes(
        &self,
        _changes: &CellChanges,
        _cwd: &Path,
        _lane: &str,
    ) -> Result<Option<AfterCellReport>, String> {
        Ok(None)
    }
    fn after_timeout(&self) -> Duration {
        DEFAULT_AFTER_CELL_TIMEOUT
    }
    fn open_blocking(&self) -> Vec<(String, usize)> {
        Vec::new()
    }
}

/// Observer that sees what each cell changed without being a guard.
pub trait CellObserver: Send + Sync {
    fn enabled(&self) -> bool {
        true
    }
    fn cell_changed(&self, changes: &CellChanges, cwd: &Path, lane: &str) -> Vec<String>;
    fn before_shell(&self, _command: &str, _lane: &str) -> Option<String> {
        None
    }
}

fn js_seconds(timeout: Duration) -> String {
    jsrt::number::to_string(jsrt::number::round(timeout.as_millis() as f64 / 100.0) / 10.0)
}

enum Answer<T> {
    Value(T),
    Error(String),
    TimedOut,
}

fn timed<T: Send + 'static>(
    timeout: Option<Duration>,
    call: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Answer<T> {
    let (sender, answer) = channel();
    std::thread::spawn(move || {
        let _ = sender.send(call());
    });
    let received = match timeout {
        Some(timeout) => answer.recv_timeout(timeout).ok(),
        None => answer.recv().ok(),
    };
    match received {
        Some(Ok(value)) => Answer::Value(value),
        Some(Err(error)) => Answer::Error(error),
        None => Answer::TimedOut,
    }
}

type Pending = std::sync::mpsc::Receiver<Answer<Verdict>>;

#[derive(Clone)]
struct Registered {
    guard: Arc<dyn FileWriteGuard>,
    stats: Arc<Mutex<GuardStats>>,
}

const MAX_PENDING_CHARS: usize = 10_000;

/// The guards of one working directory, answering `files.before_write` and shell checks.
#[derive(Clone)]
pub struct FileHooks {
    inner: Arc<Inner>,
}

struct Inner {
    cwd: PathBuf,
    guards: Mutex<Vec<Registered>>,
    observers: Mutex<Vec<Arc<dyn CellObserver>>>,
    on_record: Mutex<Option<OnRecord>>,
    now: Mutex<Clock>,
    snapshot: Option<Snapshotter>,
    checked: Mutex<HashMap<String, HashMap<PathBuf, String>>>,
    pending: Mutex<HashMap<String, Vec<String>>>,
    latest: Mutex<Option<Snapshot>>,
    baselines: Mutex<HashMap<String, Snapshot>>,
    claimed: Mutex<HashMap<String, HashMap<String, Option<String>>>>,
    live: Mutex<HashSet<String>>,
    outside: Mutex<Option<OutsideChanges>>,
    protected: Mutex<Vec<Protected>>,
    queued: Mutex<usize>,
    idle: Condvar,
    worker: Mutex<Option<Sender<CellEvent>>>,
}

enum CellEvent {
    Started(String, Option<Snapshot>),
    Ended(String),
}

struct Protected {
    path: PathBuf,
    named: String,
}

const PROTECTOR: &str = "Ultron";

fn append_unique_notes(notes: &mut Vec<String>, incoming: Vec<String>) {
    for note in incoming {
        if !note.trim().is_empty() && !notes.contains(&note) {
            notes.push(note);
        }
    }
}

fn unchecked_write_note(name: &str, display: &str, detail: &str) -> String {
    format!("[{name}] {name} did not check this write to {display} ({detail}); it was written unchecked.")
}

fn verdict_json(blocked: bool, reason: Option<String>, notes: Vec<String>) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("blocked".into(), JsonValue::from(blocked));
    if let Some(reason) = reason {
        map.insert("reason".into(), JsonValue::from(reason));
    }
    let notes_arr = notes.into_iter().map(JsonValue::from).collect();
    map.insert("notes".into(), JsonValue::Array(notes_arr));
    JsonValue::Object(map)
}

fn run_cell_worker(inner: std::sync::Weak<Inner>, events: std::sync::mpsc::Receiver<CellEvent>) {
    for event in events {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        match event {
            CellEvent::Started(lane, picture) => inner.started(lane, picture),
            CellEvent::Ended(lane) => inner.after_cell(&lane),
        }
        let mut queued = sync::lock(&inner.queued);
        *queued -= 1;
        inner.idle.notify_all();
    }
}

fn spawn_timed<T: Send + 'static>(
    timeout: Option<Duration>,
    call: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> std::sync::mpsc::Receiver<Answer<T>> {
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        let _ = sender.send(timed(timeout, call));
    });
    receiver
}

impl FileHooks {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        FileHooks {
            inner: Arc::new(Inner {
                cwd: cwd.into(),
                guards: Mutex::new(Vec::new()),
                observers: Mutex::new(Vec::new()),
                on_record: Mutex::new(None),
                now: Mutex::new({
                    let started = std::time::Instant::now();
                    Arc::new(move || started.elapsed().as_millis() as u64)
                }),
                snapshot: None,
                checked: Mutex::new(HashMap::new()),
                pending: Mutex::new(HashMap::new()),
                latest: Mutex::new(None),
                baselines: Mutex::new(HashMap::new()),
                claimed: Mutex::new(HashMap::new()),
                live: Mutex::new(HashSet::new()),
                outside: Mutex::new(None),
                protected: Mutex::new(Vec::new()),
                queued: Mutex::new(0),
                idle: Condvar::new(),
                worker: Mutex::new(None),
            }),
        }
    }

    pub fn with_snapshots(cwd: impl Into<PathBuf>, snapshot: Snapshotter) -> Self {
        let mut hooks = FileHooks::new(cwd);
        if let Some(inner) = Arc::get_mut(&mut hooks.inner) {
            inner.snapshot = Some(snapshot);
        }
        hooks
    }

    pub fn add(&mut self, guard: Box<dyn FileWriteGuard>) {
        let stats = GuardStats {
            name: guard.name().to_string(),
            ..GuardStats::default()
        };
        sync::lock(&self.inner.guards).push(Registered {
            guard: Arc::from(guard),
            stats: Arc::new(Mutex::new(stats)),
        });
    }

    pub fn protect(&self, paths: Vec<PathBuf>, home: &Path) {
        let mut protected = Vec::new();
        for path in paths {
            let named = path
                .strip_prefix(home)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            if let Ok(real) = std::fs::canonicalize(&path).or_else(|_| {
                let parent = std::fs::canonicalize(path.parent().unwrap_or(&path))?;
                Ok::<_, std::io::Error>(parent.join(path.file_name().unwrap_or_default()))
            }) && real != path
            {
                protected.push(Protected {
                    path: real,
                    named: named.clone(),
                });
            }
            protected.push(Protected { path, named });
        }
        *sync::lock(&self.inner.protected) = protected;
    }

    fn protected_by(&self, path: &Path) -> Option<PathBuf> {
        let real = path
            .ancestors()
            .find_map(|existing| {
                let resolved = std::fs::canonicalize(existing).ok()?;
                Some(resolved.join(path.strip_prefix(existing).ok()?))
            })
            .unwrap_or_else(|| path.to_path_buf());
        sync::lock(&self.inner.protected)
            .iter()
            .find(|entry| {
                [path, real.as_path()]
                    .iter()
                    .any(|candidate| candidate.starts_with(&entry.path))
            })
            .map(|entry| entry.path.clone())
    }

    fn protected_in_command(&self, command: &str) -> Option<PathBuf> {
        sync::lock(&self.inner.protected)
            .iter()
            .find(|entry| command.contains(&entry.named))
            .map(|entry| entry.path.clone())
    }

    pub fn observe(&self, observer: Arc<dyn CellObserver>) {
        sync::lock(&self.inner.observers).push(observer);
    }

    pub fn ignore_outside(&self, changes: OutsideChanges) {
        *sync::lock(&self.inner.outside) = Some(changes);
    }

    pub fn on_record(&self, on_record: OnRecord) {
        *sync::lock(&self.inner.on_record) = Some(on_record);
    }

    pub fn set_clock(&self, now: Clock) {
        *sync::lock(&self.inner.now) = now;
    }

    pub fn begin_turn(&self) {
        for registered in sync::lock(&self.inner.guards).iter() {
            sync::lock(&registered.stats).turn_ms = 0;
        }
    }

    pub fn stats(&self) -> Vec<GuardStats> {
        sync::lock(&self.inner.guards)
            .iter()
            .filter_map(|registered| {
                let stats = sync::lock(&registered.stats).clone();
                (registered.guard.enabled()
                    || registered.guard.list_when_disabled()
                    || stats.checks > 0
                    || stats.blocked > 0)
                    .then_some(stats)
            })
            .collect()
    }

    pub fn watches_cells(&self) -> bool {
        self.inner.watches_cells()
    }

    pub fn cell_started(&self, lane: &str) {
        let inner = &self.inner;
        if !inner.watches_cells() {
            return;
        }
        let concurrent = {
            let mut live = sync::lock(&inner.live);
            live.insert(lane.to_string());
            live.len() > 1
        };
        let picture = (concurrent || sync::lock(&inner.latest).is_none())
            .then(|| inner.picture())
            .flatten();
        self.send(CellEvent::Started(lane.to_string(), picture));
    }

    pub fn cell_ended(&self, lane: &str) {
        let inner = &self.inner;
        let watched = sync::lock(&inner.live).remove(lane);
        if !inner.watches_cells() {
            return;
        }
        if !watched {
            if sync::lock(&inner.latest).is_none() {
                let picture = inner.picture();
                let mut latest = sync::lock(&inner.latest);
                if latest.is_none() {
                    *latest = picture;
                }
                return;
            }
            self.send(CellEvent::Started(lane.to_string(), None));
        }
        self.send(CellEvent::Ended(lane.to_string()));
    }

    fn send(&self, event: CellEvent) {
        let inner = &self.inner;
        *sync::lock(&inner.queued) += 1;
        let mut worker = sync::lock(&inner.worker);
        let sender = worker.get_or_insert_with(|| {
            let (sender, events) = channel::<CellEvent>();
            let weak = Arc::downgrade(&self.inner);
            std::thread::spawn(move || run_cell_worker(weak, events));
            sender
        });
        if sender.send(event).is_err() {
            *sync::lock(&inner.queued) -= 1;
        }
    }

    pub fn after_read(&self, lane: &str, raw_path: &str, content: &str) -> Vec<String> {
        let path = resolve_lexical(&self.inner.cwd, raw_path);
        let mut notes = Vec::new();
        for registered in self.guards().into_iter().filter(|entry| entry.guard.enabled()) {
            let returned = registered
                .guard
                .after_read(&path, content, &self.inner.cwd, lane);
            append_unique_notes(&mut notes, returned);
        }
        notes
    }

    pub fn settled(&self) {
        let mut queued = sync::lock(&self.inner.queued);
        while *queued > 0 {
            queued = self
                .inner
                .idle
                .wait(queued)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub fn is_checking(&self) -> bool {
        *sync::lock(&self.inner.queued) > 0
    }

    pub fn take_pending(&self, lane: &str) -> Option<String> {
        let pending = sync::lock(&self.inner.pending).remove(lane)?;
        if pending.is_empty() {
            return None;
        }
        let text = pending.join("\n");
        let (head, total) = js_cut(&text, MAX_PENDING_CHARS);
        Some(if total > MAX_PENDING_CHARS {
            format!(
                "{head}\n… ({} more characters of findings)",
                total - MAX_PENDING_CHARS
            )
        } else {
            text
        })
    }

    pub fn open_blocking_findings(&self) -> Option<String> {
        let mut lines = Vec::new();
        for registered in self.guards() {
            if !registered.guard.enabled() {
                continue;
            }
            let open = registered.guard.open_blocking();
            if open.is_empty() {
                continue;
            }
            let summary = open
                .iter()
                .map(|(path, count)| format!("{count} in {path}"))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "[{}] Unresolved blocking findings remain: {summary}",
                registered.guard.name()
            ));
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    fn display(&self, path: &Path) -> String {
        self.inner.display(path)
    }

    fn refuse_protected(&self, lane: &str, phase: &'static str, protected: &Path) -> String {
        let path_display = protected.display();
        let reason = format!(
            "[{PROTECTOR}] {path_display} is the user's to change \
             (the profile's settings, keys and skills): a cell may not write it. \
             Ask the user to make the change."
        );
        self.inner.record(GuardRecord {
            guard: PROTECTOR.into(),
            phase,
            outcome: "blocked",
            ms: 0,
            paths: vec![protected.display().to_string()],
            lane: lane.to_string(),
            detail: Some(reason.clone()),
        });
        reason
    }

    fn guards(&self) -> Vec<Registered> {
        sync::lock(&self.inner.guards).clone()
    }
}

impl Inner {
    fn watching(guard: &dyn FileWriteGuard) -> bool {
        guard.enabled() && guard.watches_cells()
    }

    fn watches_cells(&self) -> bool {
        self.snapshot.is_some()
            && (sync::lock(&self.guards)
                .iter()
                .any(|entry| Inner::watching(&*entry.guard))
                || sync::lock(&self.observers)
                    .iter()
                    .any(|observer| observer.enabled()))
    }

    fn now(&self) -> u64 {
        let clock = sync::lock(&self.now).clone();
        clock()
    }

    fn record(&self, record: GuardRecord) {
        let on_record = sync::lock(&self.on_record).clone();
        if let Some(on_record) = on_record {
            on_record(&record);
        }
    }

    fn display(&self, path: &Path) -> String {
        inside(&self.cwd, path).unwrap_or_else(|| path.to_string_lossy().into_owned())
    }

    fn picture(&self) -> Option<Snapshot> {
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot(&self.cwd).ok())
    }

    fn started(&self, lane: String, picture: Option<Snapshot>) {
        let mut latest = sync::lock(&self.latest);
        let Some(baseline) = picture.or_else(|| latest.clone()) else {
            return;
        };
        latest.get_or_insert_with(|| baseline.clone());
        sync::lock(&self.claimed).remove(&lane);
        sync::lock(&self.baselines).insert(lane, baseline);
    }

    fn after_cell(&self, lane: &str) {
        let before = sync::lock(&self.baselines).remove(lane);
        let outside = sync::lock(&self.outside).clone();
        if let Some(outside) = &outside {
            outside.wait(OUTSIDE_WAIT);
        }
        let after = self.picture();
        if let Some(after) = &after {
            *sync::lock(&self.latest) = Some(after.clone());
        }
        let (Some(before), Some(after)) = (before, after) else {
            return;
        };
        if before.root != after.root {
            return;
        }
        let (mut added, mut modified, mut deleted, complete) = diff_snapshots(&before, &after);
        self.filter_claimed_and_owned(lane, &after, &mut added, &mut modified, &mut deleted);
        filter_outside_changes(
            outside.as_ref(),
            &after,
            &mut added,
            &mut modified,
            &mut deleted,
        );
        let elsewhere = self.take_checked_elsewhere(lane, &after.root);
        if added.is_empty() && modified.is_empty() && deleted.is_empty() && elsewhere.is_empty() {
            return;
        }
        let changes = Arc::new(self.build_cell_changes(
            lane,
            &after.root,
            &added,
            &modified,
            &deleted,
            elsewhere,
            complete,
        ));
        let paths: Vec<String> = changes
            .files
            .iter()
            .chain(&changes.checked)
            .map(|path| self.display(path))
            .collect();
        let mut found = self.run_after_cell_guards(lane, &changes, &paths);
        self.collect_observer_notes(lane, &changes, &mut found);
        if !found.is_empty() {
            sync::lock(&self.pending)
                .entry(lane.to_string())
                .or_default()
                .extend(found);
        }
    }

    fn owned_by_other_lane(&self, lane: &str, path: &Path) -> bool {
        let checked = sync::lock(&self.checked);
        let has_other_candidate = checked
            .iter()
            .any(|(other_lane, map)| other_lane != lane && map.contains_key(path));
        if !has_other_candidate {
            return false;
        }
        let Some(current_hash) = std::fs::read(path)
            .ok()
            .map(|bytes| jsrt::hash::sha256_hex(&bytes))
        else {
            return false;
        };
        checked
            .iter()
            .any(|(other_lane, map)| other_lane != lane && map.get(path) == Some(&current_hash))
    }

    fn filter_claimed_and_owned(
        &self,
        lane: &str,
        after: &Snapshot,
        added: &mut Vec<String>,
        modified: &mut Vec<String>,
        deleted: &mut Vec<String>,
    ) {
        let mut claimed = sync::lock(&self.claimed);
        if let Some(theirs) = claimed.remove(lane) {
            let unchanged =
                |relative: &String| theirs.get(relative) == Some(&after.entries.get(relative).cloned());
            added.retain(|relative| !unchanged(relative));
            modified.retain(|relative| !unchanged(relative));
            deleted.retain(|relative| !unchanged(relative));
        }
        let owned = |relative: &String| {
            self.owned_by_other_lane(lane, &resolve_lexical(&after.root, relative))
        };
        added.retain(|relative| !owned(relative));
        modified.retain(|relative| !owned(relative));
        for other in sync::lock(&self.baselines).keys() {
            let theirs = claimed.entry(other.clone()).or_default();
            for relative in added.iter().chain(modified.iter()).chain(deleted.iter()) {
                theirs.insert(relative.clone(), after.entries.get(relative).cloned());
            }
        }
    }

    fn take_checked_elsewhere(&self, lane: &str, root: &Path) -> Vec<PathBuf> {
        let mut checked = sync::lock(&self.checked);
        let Some(mine) = checked.get_mut(lane) else {
            return Vec::new();
        };
        let outside: Vec<PathBuf> = mine
            .keys()
            .filter(|path| inside(root, path).is_none())
            .cloned()
            .collect();
        outside
            .into_iter()
            .filter(|path| {
                mine.remove(path).is_some_and(|approved| {
                    std::fs::read(path).is_ok_and(|now| jsrt::hash::sha256_hex(&now) == approved)
                })
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments, reason = "internal helper decomposed from after_cell")]
    fn build_cell_changes(
        &self,
        lane: &str,
        root: &Path,
        added: &[String],
        modified: &[String],
        deleted: &[String],
        elsewhere: Vec<PathBuf>,
        complete: bool,
    ) -> CellChanges {
        let mut changes = CellChanges {
            complete,
            checked: elsewhere,
            ..CellChanges::default()
        };
        for relative in added.iter().chain(modified) {
            let path = resolve_lexical(root, relative);
            let approved = sync::lock(&self.checked)
                .get_mut(lane)
                .and_then(|map| map.remove(&path));
            if let Some(approved) = approved
                && std::fs::read(&path).is_ok_and(|current| jsrt::hash::sha256_hex(&current) == approved)
            {
                changes.checked.push(path);
                continue;
            }
            changes.files.push(path);
        }
        for relative in deleted {
            let path = resolve_lexical(root, relative);
            if let Some(map) = sync::lock(&self.checked).get_mut(lane) {
                map.remove(&path);
            }
            changes.deleted.push(path);
        }
        changes
    }

    fn run_after_cell_guards(
        &self,
        lane: &str,
        changes: &Arc<CellChanges>,
        paths: &[String],
    ) -> Vec<String> {
        let guards: Vec<Registered> = sync::lock(&self.guards)
            .iter()
            .filter(|entry| Inner::watching(&*entry.guard))
            .cloned()
            .collect();
        let calls: Vec<_> = guards
            .into_iter()
            .map(|registered| {
                let started = self.now();
                let task = registered.guard.clone();
                let cwd = self.cwd.clone();
                let lane_name = lane.to_string();
                let checked = changes.clone();
                let limit = registered.guard.after_timeout();
                let receiver = spawn_timed(Some(limit), move || {
                    task.after_cell_changes(&checked, &cwd, &lane_name)
                });
                (registered, started, receiver)
            })
            .collect();
        let mut found = Vec::new();
        for (registered, started, receiver) in calls {
            let answer = receiver.recv().unwrap_or(Answer::TimedOut);
            let ms = self.now().saturating_sub(started);
            let name = registered.guard.name().to_string();
            let (text, outcome) = interpret_after_cell_answer(&name, answer);
            record_after_cell_stats(&registered, ms, outcome);
            self.record(GuardRecord {
                guard: name.clone(),
                phase: "after_cell",
                outcome,
                ms,
                paths: paths.to_vec(),
                lane: lane.to_string(),
                detail: text.clone(),
            });
            if let Some(text) = text {
                found.push(format!("[{name}] {text}"));
            }
        }
        found
    }

    fn collect_observer_notes(&self, lane: &str, changes: &CellChanges, found: &mut Vec<String>) {
        let observers: Vec<Arc<dyn CellObserver>> = sync::lock(&self.observers)
            .iter()
            .filter(|observer| observer.enabled())
            .cloned()
            .collect();
        for observer in observers {
            found.extend(observer.cell_changed(changes, &self.cwd, lane));
        }
    }
}

fn filter_outside_changes(
    outside: Option<&OutsideChanges>,
    after: &Snapshot,
    added: &mut Vec<String>,
    modified: &mut Vec<String>,
    deleted: &mut Vec<String>,
) {
    let Some(outside) = outside else {
        return;
    };
    let theirs = |relative: &String| {
        outside.explains(
            &resolve_lexical(&after.root, relative),
            after.entries.get(relative),
        )
    };
    added.retain(|relative| !theirs(relative));
    modified.retain(|relative| !theirs(relative));
    deleted.retain(|relative| !theirs(relative));
}

fn interpret_after_cell_answer(
    name: &str,
    answer: Answer<Option<AfterCellReport>>,
) -> (Option<String>, &'static str) {
    match answer {
        Answer::TimedOut => (
            Some(format!(
                "{name} did not finish checking the files this cell changed."
            )),
            "unchecked",
        ),
        Answer::Error(error) => (
            Some(format!(
                "{name} could not check the files this cell changed: {error}"
            )),
            "unchecked",
        ),
        Answer::Value(None) => (None, "clean"),
        Answer::Value(Some(report)) => (
            report.message.filter(|message| !message.is_empty()),
            match report.outcome {
                AfterOutcome::Clean => "clean",
                AfterOutcome::Advisory => "advisory",
                AfterOutcome::Findings => "findings",
            },
        ),
    }
}

fn record_after_cell_stats(registered: &Registered, ms: u64, outcome: &str) {
    let mut stats = sync::lock(&registered.stats);
    stats.total_ms += ms;
    stats.turn_ms += ms;
    stats.after_checks += 1;
    if matches!(outcome, "findings" | "unchecked") {
        stats.after_findings += 1;
    }
}

impl FileHooks {
    fn check_shell_preflight(&self, lane: &str, command: &str) -> Option<String> {
        let observers: Vec<Arc<dyn CellObserver>> = sync::lock(&self.inner.observers)
            .iter()
            .filter(|observer| observer.enabled())
            .cloned()
            .collect();
        if let Some(reason) = observers
            .iter()
            .find_map(|observer| observer.before_shell(command, lane))
        {
            return Some(reason);
        }
        may_mutate_protected(command)
            .then(|| self.protected_in_command(command))
            .flatten()
            .map(|path| self.refuse_protected(lane, "before_shell", &path))
    }

    fn finish_before_shell_call(
        &self,
        lane: &str,
        display: &str,
        registered: Registered,
        started: u64,
        receiver: Pending,
    ) -> Option<String> {
        let answer = receiver.recv().unwrap_or(Answer::TimedOut);
        let ms = self.inner.now().saturating_sub(started);
        let name = registered.guard.name().to_string();
        let mut stats = sync::lock(&registered.stats);
        stats.total_ms += ms;
        stats.turn_ms += ms;
        stats.checks += 1;
        let (outcome, reason) = match answer {
            Answer::TimedOut | Answer::Error(_) => {
                stats.unchecked += 1;
                ("unchecked", None)
            }
            Answer::Value(Verdict::Block(reason)) => {
                stats.blocked += 1;
                ("blocked", Some(format!("[{name}] {reason}")))
            }
            Answer::Value(Verdict::Allow(_)) => ("allowed", None),
        };
        drop(stats);
        self.inner.record(GuardRecord {
            guard: name,
            phase: "before_shell",
            outcome,
            ms,
            paths: vec![display.to_string()],
            lane: lane.to_string(),
            detail: reason.clone(),
        });
        reason
    }

    fn finish_before_write_call(
        &self,
        lane: &str,
        display: &str,
        registered: Registered,
        started: u64,
        timeout: Option<Duration>,
        receiver: Pending,
    ) -> (Option<String>, Option<String>) {
        let answer = receiver.recv().unwrap_or(Answer::TimedOut);
        let ms = self.inner.now().saturating_sub(started);
        let name = registered.guard.name().to_string();
        let mut stats = sync::lock(&registered.stats);
        stats.total_ms += ms;
        stats.turn_ms += ms;
        stats.checks += 1;
        let (outcome, reason, note) = match answer {
            Answer::TimedOut => {
                stats.unchecked += 1;
                let detail = format!("no answer within {} s", js_seconds(timeout.unwrap_or_default()));
                ("unchecked", None, Some(unchecked_write_note(&name, display, &detail)))
            }
            Answer::Error(error) => {
                stats.unchecked += 1;
                ("unchecked", None, Some(unchecked_write_note(&name, display, &error)))
            }
            Answer::Value(Verdict::Block(reason)) => {
                stats.blocked += 1;
                ("blocked", Some(format!("[{name}] {reason}")), None)
            }
            Answer::Value(Verdict::Allow(Some(message))) if !message.is_empty() => {
                ("allowed", None, Some(format!("[{name}] {message}")))
            }
            Answer::Value(Verdict::Allow(_)) => ("allowed", None, None),
        };
        drop(stats);
        self.inner.record(GuardRecord {
            guard: name,
            phase: "before_write",
            outcome,
            ms,
            paths: vec![display.to_string()],
            lane: lane.to_string(),
            detail: reason.clone(),
        });
        (reason, note)
    }
    fn launch_shell_check(
        &self,
        registered: Registered,
        command: &str,
        lane: &str,
    ) -> (Registered, u64, Pending) {
        let started = self.inner.now();
        let timeout = registered.guard.timeout();
        let guard = registered.guard.clone();
        let cmd = command.to_string();
        let cwd = self.inner.cwd.clone();
        let lane_owned = lane.to_string();
        let receiver = spawn_timed(timeout, move || {
            guard.before_shell_on_lane(&cmd, &cwd, &lane_owned)
        });
        (registered, started, receiver)
    }

    fn launch_write_check(
        &self,
        registered: Registered,
        path: &Path,
        content: &str,
        lane: &str,
    ) -> (Registered, u64, Option<Duration>, Pending) {
        let started = self.inner.now();
        let timeout = registered.guard.timeout();
        let guard = registered.guard.clone();
        let target = path.to_path_buf();
        let text = content.to_string();
        let cwd = self.inner.cwd.clone();
        let lane_owned = lane.to_string();
        let receiver = spawn_timed(timeout, move || {
            guard.before_write(&target, &text, &cwd, &lane_owned)
        });
        (registered, started, timeout, receiver)
    }
}

impl Guard for FileHooks {
    fn before_shell(&self, lane: &str, command: &str) -> Option<String> {
        if let Some(reason) = self.check_shell_preflight(lane, command) {
            return Some(reason);
        }

        let guards: Vec<Registered> = self
            .guards()
            .into_iter()
            .filter(|entry| entry.guard.enabled() && entry.guard.checks_command(command))
            .collect();
        if guards.is_empty() {
            return None;
        }

        let display = if command.encode_utf16().count() > 80 {
            format!("{}...", js_cut(command, 77).0)
        } else {
            command.to_string()
        };

        let calls: Vec<_> = guards
            .into_iter()
            .map(|registered| self.launch_shell_check(registered, command, lane))
            .collect();

        let mut reasons = Vec::new();
        for (registered, started, receiver) in calls {
            reasons.extend(self.finish_before_shell_call(
                lane,
                &display,
                registered,
                started,
                receiver,
            ));
        }
        (!reasons.is_empty()).then(|| reasons.join("\n"))
    }

    fn before_write(&self, lane: &str, path: &str, content: &str) -> JsonValue {
        let path = resolve_lexical(&self.inner.cwd, path);
        if let Some(protected) = self.protected_by(&path) {
            let reason = self.refuse_protected(lane, "before_write", &protected);
            return verdict_json(true, Some(reason), Vec::new());
        }

        let display = self.display(&path);
        let calls: Vec<_> = self
            .guards()
            .into_iter()
            .filter(|entry| entry.guard.checks_writes() && entry.guard.enabled())
            .map(|registered| self.launch_write_check(registered, &path, content, lane))
            .collect();
        let mut reasons = Vec::new();
        let mut notes = Vec::new();
        for (registered, started, timeout, receiver) in calls {
            let (reason, note) = self.finish_before_write_call(
                lane,
                &display,
                registered,
                started,
                timeout,
                receiver,
            );
            reasons.extend(reason);
            notes.extend(note);
        }
        if reasons.is_empty() {
            sync::lock(&self.inner.checked)
                .entry(lane.to_string())
                .or_default()
                .insert(path, jsrt::hash::sha256_hex(content.as_bytes()));
            verdict_json(false, None, notes)
        } else {
            verdict_json(true, Some(reasons.join("\n")), notes)
        }
    }

    fn guard_stats(&self) -> Vec<JsonValue> {
        self.stats().iter().map(GuardStats::to_json).collect()
    }

    fn begin_turn(&self) {
        FileHooks::begin_turn(self);
    }

    fn cell_started(&self, lane: &str) {
        FileHooks::cell_started(self, lane);
    }

    fn cell_ended(&self, lane: &str) {
        FileHooks::cell_ended(self, lane);
    }

    fn take_pending(&self, lane: &str) -> Option<String> {
        FileHooks::take_pending(self, lane)
    }

    fn settled(&self) {
        FileHooks::settled(self);
    }

    fn is_checking(&self) -> bool {
        FileHooks::is_checking(self)
    }

    fn open_blocking_findings(&self) -> Option<String> {
        FileHooks::open_blocking_findings(self)
    }

    fn after_read(&self, lane: &str, path: &str, content: &str) -> Vec<String> {
        FileHooks::after_read(self, lane, path, content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_inside_matches_path_relative() {
        let root = Path::new("/r");
        assert_eq!(inside(root, Path::new("/r/a/b.txt")).as_deref(), Some("a/b.txt"));
        assert_eq!(inside(root, Path::new("/r")), None);
        assert_eq!(inside(root, Path::new("/rx/a")), None);
        assert_eq!(inside(root, Path::new("/r/..x")), None);
        assert_eq!(resolve_lexical(root, "a/../b/./c"), Path::new("/r/b/c"));
        assert_eq!(resolve_lexical(root, "/abs/../x"), Path::new("/x"));
    }

    struct OpenStub;
    impl FileWriteGuard for OpenStub {
        fn name(&self) -> &str {
            "Loki"
        }
        fn open_blocking(&self) -> Vec<(String, usize)> {
            vec![("src/app.rs".into(), 2)]
        }
    }

    #[test]
    fn reports_open_blocking_findings() {
        let mut hooks = FileHooks::new("/r");
        assert_eq!(hooks.open_blocking_findings(), None);
        hooks.add(Box::new(OpenStub));
        assert_eq!(
            hooks.open_blocking_findings().as_deref(),
            Some("[Loki] Unresolved blocking findings remain: 2 in src/app.rs")
        );
    }
}

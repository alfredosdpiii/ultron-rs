//! Monotonic config revision publisher, parent-directory watcher, owner fan-out, and ACK tracking.

use crate::config::reader::{ConfigEnv, ConfigError, ConfigFileSpec, ConfigReader, ResolvedFile};
use roam_core::config::{ConfigDiagnostic, ConfigSnapshot, DiagnosticSeverity, OwnerAck};
use rustix::fs::{lstat, readlink};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

pub const DEFAULT_WATCH_INTERVAL: Duration = Duration::from_millis(50);
pub const DEFAULT_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Redacted report returned by `config` / `config-check` over `server.sock` and offline CLI checks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigCommandReport {
    pub ok: bool,
    pub online: bool,
    pub revision: u64,
    pub snapshots: Vec<ConfigSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<ConfigDiagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acks: Vec<OwnerAck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unchecked_owners: Vec<String>,
}

/// Event pushed to async config owners whenever a new monotonic revision is published.
#[derive(Clone, Debug)]
pub struct ConfigUpdateEvent {
    pub revision: u64,
    pub snapshot: ConfigSnapshot,
    pub effective: Value,
}

/// Synchronous owner callback evaluated whenever a new revision is published for its file.
pub type SyncOwnerHandler = Arc<dyn Fn(&ConfigSnapshot, &Value) -> OwnerAck + Send + Sync>;

enum OwnerDispatch {
    Sync(SyncOwnerHandler),
    Async(mpsc::UnboundedSender<ConfigUpdateEvent>),
}

struct RegisteredOwner {
    owner: String,
    file_name: String,
    dispatch: OwnerDispatch,
}

struct PublisherState {
    reader: ConfigReader,
    revision: u64,
    last_digest: Option<[u8; 32]>,
    last_watch_digest: Option<[u8; 32]>,
    resolved: BTreeMap<String, ResolvedFile>,
    owners: Vec<RegisteredOwner>,
    acks: BTreeMap<(String, String), OwnerAck>,
}

/// Thread-safe, cloneable config publisher driving revision increments, parent watching, and owner ACKs.
#[derive(Clone)]
pub struct ConfigPublisher {
    state: Arc<Mutex<PublisherState>>,
    ack_notify: Arc<Notify>,
}

impl ConfigPublisher {
    /// Creates a publisher seeded with the primary `ultron-roam.json` / `pi.json` declaration and
    /// built-in `"base"` owner.
    pub fn with_primary(env: ConfigEnv) -> Self {
        let publisher = Self::new(env);
        let _ = publisher.register_file(ConfigFileSpec::primary_roam());
        publisher.register_sync_owner(
            "base",
            crate::config::reader::PRIMARY_CONFIG_FILE,
            Arc::new(|snapshot, _effective| OwnerAck {
                owner: "base".to_owned(),
                revision: snapshot.revision,
                ok: snapshot.is_healthy(),
                diagnostics: Vec::new(),
            }),
        );
        let _ = publisher.reconcile_now();
        publisher
    }

    pub fn new(env: ConfigEnv) -> Self {
        Self {
            state: Arc::new(Mutex::new(PublisherState {
                reader: ConfigReader::new(env),
                revision: 0,
                last_digest: None,
                last_watch_digest: None,
                resolved: BTreeMap::new(),
                owners: Vec::new(),
                acks: BTreeMap::new(),
            })),
            ack_notify: Arc::new(Notify::new()),
        }
    }

    /// Registers a declared config file, rejecting double ownership of the same file name.
    pub fn register_file(&self, spec: ConfigFileSpec) -> Result<(), ConfigError> {
        let mut guard = self.lock_state();
        guard.reader.register_file(spec)
    }

    /// Registers a synchronous owner callback for `file_name`.
    pub fn register_sync_owner(
        &self,
        owner: impl Into<String>,
        file_name: impl Into<String>,
        handler: SyncOwnerHandler,
    ) {
        let mut guard = self.lock_state();
        guard.owners.push(RegisteredOwner {
            owner: owner.into(),
            file_name: file_name.into(),
            dispatch: OwnerDispatch::Sync(handler),
        });
    }

    /// Registers an asynchronous owner receiving `ConfigUpdateEvent`s and acknowledging via `submit_ack`.
    pub fn register_async_owner(
        &self,
        owner: impl Into<String>,
        file_name: impl Into<String>,
    ) -> mpsc::UnboundedReceiver<ConfigUpdateEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut guard = self.lock_state();
        guard.owners.push(RegisteredOwner {
            owner: owner.into(),
            file_name: file_name.into(),
            dispatch: OwnerDispatch::Async(tx),
        });
        rx
    }

    pub fn current_revision(&self) -> u64 {
        self.lock_state().revision
    }

    /// Records an owner acknowledgment ONLY when `ack.revision` matches the current published revision.
    ///
    /// Stale ACKs from earlier revisions or future revisions are rejected (`false`).
    pub fn submit_ack(&self, file_name: &str, ack: OwnerAck) -> bool {
        let mut guard = self.lock_state();
        if ack.revision != guard.revision || guard.revision == 0 {
            return false;
        }
        let is_registered = guard
            .owners
            .iter()
            .any(|o| o.owner == ack.owner && o.file_name == file_name);
        let key = (file_name.to_owned(), ack.owner.clone());
        if !is_registered || guard.acks.contains_key(&key) {
            return false;
        }
        guard.acks.insert(key, ack);
        drop(guard);
        self.ack_notify.notify_waiters();
        true
    }

    /// Re-reads all registered files from disk; increments `revision` and notifies owners only when
    /// the observed state changed or on the first load. Returns the current monotonic revision.
    pub fn reconcile_now(&self) -> u64 {
        let (rev, dispatches) = {
            let mut guard = self.lock_state();
            let candidate_rev = guard.revision + 1;
            let files = guard.reader.read_all(candidate_rev);
            let combined = combined_digest(&files);
            if guard.last_digest == Some(combined) && guard.revision > 0 {
                return guard.revision;
            }
            guard.revision = candidate_rev;
            guard.last_digest = Some(combined);
            guard.acks.clear();
            guard.resolved.clear();
            for resolved in files {
                guard.resolved.insert(resolved.snapshot.name.clone(), resolved);
            }
            let dispatches = collect_dispatches(&guard);
            (candidate_rev, dispatches)
        };

        deliver_dispatches(self, rev, dispatches);
        rev
    }

    /// Serves either `config` (`check == false`) or `config-check` (`check == true`) as a `LocalAnswer`.
    pub async fn answer_local_command(&self, check: bool) -> crate::local::LocalAnswer {
        let report = if check {
            self.check_and_wait(DEFAULT_CHECK_TIMEOUT).await
        } else {
            let this = self.clone();
            tokio::task::spawn_blocking(move || this.snapshot_report())
                .await
                .unwrap_or_else(|_| self.build_report(true, None))
        };
        match serde_json::to_value(&report) {
            Ok(value) => crate::local::LocalAnswer::Answer { value },
            Err(err) => crate::local::LocalAnswer::Error {
                code: "config_serialize".to_owned(),
                message: format!("failed to serialize config report: {err}"),
            },
        }
    }

    /// Returns a redacted report of the latest published state (reconciling first if disk changed).
    pub fn snapshot_report(&self) -> ConfigCommandReport {
        let _ = self.reconcile_now();
        self.build_report(true, None)
    }

    /// Reconciles disk state, waits up to `timeout` for every registered owner to ACK the current
    /// revision, and returns a redacted `ConfigCommandReport`.
    pub async fn check_and_wait(&self, timeout: Duration) -> ConfigCommandReport {
        let target_rev = tokio::task::spawn_blocking({
            let this = self.clone();
            move || this.reconcile_now()
        })
        .await
        .unwrap_or_else(|_| self.current_revision());

        let deadline = Instant::now() + timeout;
        loop {
            if self.all_owners_acked(target_rev) {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let notified = self.ack_notify.notified();
            if tokio::time::timeout(remaining, notified).await.is_err() {
                break;
            }
        }
        self.build_report(true, Some(target_rev))
    }

    /// Runs an offline base check (no running server), marking `server_only_owners` as unchecked.
    pub fn offline_check(env: ConfigEnv, specs: Vec<ConfigFileSpec>) -> ConfigCommandReport {
        let mut reader = ConfigReader::new(env);
        for spec in specs {
            let _ = reader.register_file(spec);
        }
        let files = reader.read_all(1);
        let unchecked: Vec<String> = reader
            .specs()
            .flat_map(|s| s.server_only_owners.iter().cloned())
            .collect();
        build_offline_report(files, unchecked)
    }

    /// Spawns a background parent-directory watcher that reconciles whenever watched directories,
    /// files, or symlink targets change.
    pub fn spawn_watcher(&self, interval: Duration, mut shutdown_rx: watch::Receiver<bool>) -> JoinHandle<()> {
        let publisher = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        if publisher.watch_fingerprint_changed() {
                            let p = publisher.clone();
                            let _ = tokio::task::spawn_blocking(move || p.reconcile_now()).await;
                        }
                    }
                }
            }
        })
    }

    fn watch_fingerprint_changed(&self) -> bool {
        let dirs = {
            let guard = self.lock_state();
            guard.reader.env().watched_directories()
        };
        let digest = compute_watch_digest(&dirs);
        let mut guard = self.lock_state();
        if guard.last_watch_digest == Some(digest) {
            return false;
        }
        guard.last_watch_digest = Some(digest);
        true
    }

    fn all_owners_acked(&self, rev: u64) -> bool {
        let guard = self.lock_state();
        if guard.revision != rev {
            return false;
        }
        guard.owners.iter().all(|o| {
            guard
                .acks
                .get(&(o.file_name.clone(), o.owner.clone()))
                .is_some_and(|ack| ack.revision == rev)
        })
    }

    fn build_report(&self, online: bool, require_rev: Option<u64>) -> ConfigCommandReport {
        let guard = self.lock_state();
        let mut report = ConfigCommandReport {
            ok: true,
            online,
            revision: guard.revision,
            snapshots: Vec::with_capacity(guard.resolved.len()),
            diagnostics: Vec::new(),
            acks: Vec::new(),
            unchecked_owners: Vec::new(),
        };
        for (file_name, resolved) in &guard.resolved {
            append_online_snapshot(&guard, file_name, resolved, require_rev, &mut report);
        }
        if report
            .diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Error)
        {
            report.ok = false;
        }
        report
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, PublisherState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

enum PendingDelivery {
    Sync {
        file_name: String,
        handler: SyncOwnerHandler,
        snapshot: ConfigSnapshot,
        effective: Value,
    },
    Async {
        tx: mpsc::UnboundedSender<ConfigUpdateEvent>,
        event: ConfigUpdateEvent,
    },
}

fn collect_dispatches(guard: &PublisherState) -> Vec<PendingDelivery> {
    let mut out = Vec::new();
    for owner in &guard.owners {
        let Some(resolved) = guard.resolved.get(&owner.file_name) else {
            continue;
        };
        match &owner.dispatch {
            OwnerDispatch::Sync(handler) => out.push(PendingDelivery::Sync {
                file_name: owner.file_name.clone(),
                handler: Arc::clone(handler),
                snapshot: resolved.snapshot.clone(),
                effective: resolved.effective.clone(),
            }),
            OwnerDispatch::Async(tx) => out.push(PendingDelivery::Async {
                tx: tx.clone(),
                event: ConfigUpdateEvent {
                    revision: guard.revision,
                    snapshot: resolved.snapshot.clone(),
                    effective: resolved.effective.clone(),
                },
            }),
        }
    }
    out
}

fn deliver_dispatches(publisher: &ConfigPublisher, rev: u64, dispatches: Vec<PendingDelivery>) {
    for item in dispatches {
        match item {
            PendingDelivery::Sync {
                file_name,
                handler,
                snapshot,
                effective,
            } => {
                let mut ack = handler(&snapshot, &effective);
                ack.revision = rev;
                publisher.submit_ack(&file_name, ack);
            }
            PendingDelivery::Async { tx, event } => {
                // Dropped async owner receivers simply stop acknowledging future revisions.
                drop(tx.send(event));
            }
        }
    }
}

fn collect_file_acks(
    guard: &PublisherState,
    file_name: &str,
    rev: u64,
    require_rev: Option<u64>,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) -> Vec<OwnerAck> {
    let mut out = Vec::new();
    for owner in guard.owners.iter().filter(|o| o.file_name == file_name) {
        if let Some(ack) = guard.acks.get(&(file_name.to_owned(), owner.owner.clone())) {
            for diag in &ack.diagnostics {
                diagnostics.push(diag.clone());
            }
            out.push(ack.clone());
        } else if require_rev.is_some() {
            let msg = format!("owner `{}` did not acknowledge revision {rev}", owner.owner);
            diagnostics.push(ConfigDiagnostic::error(None, None, msg.clone()));
            out.push(OwnerAck {
                owner: owner.owner.clone(),
                revision: rev,
                ok: false,
                diagnostics: vec![ConfigDiagnostic::error(None, None, msg)],
            });
        }
    }
    out
}

fn append_online_snapshot(
    guard: &PublisherState,
    file_name: &str,
    resolved: &ResolvedFile,
    require_rev: Option<u64>,
    report: &mut ConfigCommandReport,
) {
    let mut snap = resolved.snapshot.clone();
    let file_acks = collect_file_acks(guard, file_name, guard.revision, require_rev, &mut report.diagnostics);
    if file_acks.iter().any(|a| !a.ok || a.revision != guard.revision) {
        report.ok = false;
    }
    report.acks.extend(file_acks.iter().cloned());
    snap.acks = file_acks;
    if !snap.is_healthy() {
        report.ok = false;
    }
    report.diagnostics.extend(snap.diagnostics.iter().cloned());
    report.snapshots.push(snap);
}

fn build_offline_report(files: Vec<ResolvedFile>, unchecked_owners: Vec<String>) -> ConfigCommandReport {
    let deduped: BTreeSet<String> = unchecked_owners.into_iter().collect();
    let mut report = ConfigCommandReport {
        ok: true,
        online: false,
        revision: 1,
        snapshots: Vec::with_capacity(files.len()),
        diagnostics: Vec::new(),
        acks: Vec::new(),
        unchecked_owners: deduped.into_iter().collect(),
    };
    for resolved in files {
        let mut snap = resolved.snapshot;
        let healthy = snap.is_healthy();
        let ack = OwnerAck {
            owner: snap.owner.clone(),
            revision: snap.revision,
            ok: healthy,
            diagnostics: Vec::new(),
        };
        report.ok &= healthy;
        report.diagnostics.extend(snap.diagnostics.iter().cloned());
        report.acks.push(ack.clone());
        snap.acks.push(ack);
        report.snapshots.push(snap);
    }
    report
}

fn combined_digest(files: &[ResolvedFile]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for file in files {
        hasher.update(file.snapshot.name.as_bytes());
        hasher.update([0]);
        hasher.update(file.digest);
    }
    hasher.finalize().into()
}

fn compute_watch_digest(dirs: &[std::path::PathBuf]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for dir in dirs {
        hash_path_meta(&mut hasher, dir);
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        for name in names {
            hash_path_meta(&mut hasher, &dir.join(&name));
        }
    }
    hasher.finalize().into()
}

fn hash_path_meta(hasher: &mut Sha256, path: &Path) {
    hasher.update(path.as_os_str().as_encoded_bytes());
    hasher.update([0]);
    if let Ok(st) = lstat(path) {
        hasher.update(st.st_dev.to_le_bytes());
        hasher.update(st.st_ino.to_le_bytes());
        hasher.update(st.st_mode.to_le_bytes());
        hasher.update(st.st_uid.to_le_bytes());
        hasher.update(st.st_size.to_le_bytes());
        hasher.update(st.st_mtime.to_le_bytes());
        hasher.update(st.st_mtime_nsec.to_le_bytes());
        if let Ok(target) = readlink(path, Vec::new()) {
            hasher.update(target.as_bytes());
        }
    } else {
        hasher.update([255]);
    }
}

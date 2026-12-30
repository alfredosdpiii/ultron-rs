//! Single-flight staged generation apply pipeline.

use crate::apply::diff::{
    ApplyDiff, ApplySnapshot, PluginFileTree, classify_apply_diff, scan_base_watch_dir, scan_plugin_tree,
};
use crate::apply::types::{
    ApplyAuthority, ApplyDiagnostics, ApplyError, ApplyOutcome, GenerationEvent, InFlightGuard, PluginDiagnostic,
    SupervisorControl, SupervisorRestartRecord,
};
use crate::boot::ShutdownHandle;
use crate::js::{GuestProcessHandle, ThirdPartyNodeHost};
use crate::local::{ApplyingStatus, epoch_now_ms};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{Mutex, Notify, watch};

pub const BASE_WATCH_DIR_ENV: &str = "ULTRON_ROAM_BASE_WATCH_DIR";
const DEFAULT_QUIESCE_TIMEOUT: Duration = Duration::from_secs(5);
const MANIFEST_FILENAME: &str = "plugin.json";

struct ActiveState {
    generation_num: u64,
    snapshot: ApplySnapshot,
    restart_needed: Vec<String>,
    last_status: String,
    diagnostics: Vec<PluginDiagnostic>,
    drained_generations: u64,
    staged_dirs: BTreeMap<u64, PathBuf>,
    schema_epoch: u64,
}

impl ActiveState {
    fn initial(snapshot: ApplySnapshot) -> Self {
        Self {
            generation_num: 1,
            snapshot,
            restart_needed: Vec::new(),
            last_status: "ready".to_owned(),
            diagnostics: Vec::new(),
            drained_generations: 0,
            staged_dirs: BTreeMap::new(),
            schema_epoch: 1,
        }
    }
}

pub struct ApplyEngine {
    apply_lock: Mutex<()>,
    data_dir: PathBuf,
    server_pid: u32,
    third_party_host: Option<Arc<ThirdPartyNodeHost>>,
    plugin_dirs: RwLock<Vec<PathBuf>>,
    base_watch_dir: RwLock<Option<PathBuf>>,
    protected_plugins: RwLock<BTreeSet<String>>,
    quiesce_timeout: Duration,
    in_flight: Arc<AtomicU64>,
    in_flight_notify: Arc<Notify>,
    state: RwLock<ActiveState>,
    applying_status: RwLock<Option<ApplyingStatus>>,
    events_tx: watch::Sender<GenerationEvent>,
    events_rx: watch::Receiver<GenerationEvent>,
    supervisor: Arc<SupervisorControl>,
}

impl ApplyEngine {
    pub fn new(
        data_dir: PathBuf,
        binary_version: impl Into<String>,
        third_party_host: Option<Arc<ThirdPartyNodeHost>>,
        shutdown: Option<ShutdownHandle>,
    ) -> Self {
        let server_pid = std::process::id();
        let (initial_snapshot, base_watch_dir) = build_initial_snapshot(binary_version.into());
        let (events_tx, events_rx) = watch::channel(GenerationEvent {
            generation_num: 1,
            generation_id: "gen_1".to_owned(),
            server_pid,
            kind: "initial".to_owned(),
            affected_plugins: Vec::new(),
            restart_needed: Vec::new(),
            published_at_ms: epoch_now_ms(),
        });

        Self {
            apply_lock: Mutex::new(()),
            data_dir,
            server_pid,
            third_party_host,
            plugin_dirs: RwLock::new(Vec::new()),
            base_watch_dir: RwLock::new(base_watch_dir),
            protected_plugins: RwLock::new(BTreeSet::new()),
            quiesce_timeout: DEFAULT_QUIESCE_TIMEOUT,
            in_flight: Arc::new(AtomicU64::new(0)),
            in_flight_notify: Arc::new(Notify::new()),
            state: RwLock::new(ActiveState::initial(initial_snapshot)),
            applying_status: RwLock::new(None),
            events_tx,
            events_rx,
            supervisor: Arc::new(SupervisorControl::new(server_pid, shutdown)),
        }
    }

    pub fn with_quiesce_timeout(mut self, timeout: Duration) -> Self {
        self.quiesce_timeout = timeout;
        self
    }

    pub fn supervisor(&self) -> &Arc<SupervisorControl> {
        &self.supervisor
    }

    pub fn subscribe_events(&self) -> watch::Receiver<GenerationEvent> {
        self.events_rx.clone()
    }

    pub fn current_event(&self) -> GenerationEvent {
        self.events_rx.borrow().clone()
    }

    pub fn applying_status(&self) -> Option<ApplyingStatus> {
        self.applying_status.read().ok().and_then(|g| g.clone())
    }

    pub fn set_base_watch_dir(&self, dir: Option<PathBuf>) -> Result<(), ApplyError> {
        let base_files = match &dir {
            Some(path) => scan_base_watch_dir(path).map_err(ApplyError::Internal)?,
            None => BTreeMap::new(),
        };
        if let Ok(mut guard) = self.base_watch_dir.write() {
            *guard = dir;
        }
        if let Ok(mut st) = self.state.write() {
            st.snapshot.base_files = base_files;
        }
        Ok(())
    }

    pub fn register_protected_plugin(&self, plugin_id: impl Into<String>) {
        if let Ok(mut guard) = self.protected_plugins.write() {
            guard.insert(plugin_id.into());
        }
    }

    pub fn register_plugin_dirs(&self, dirs: &[PathBuf]) -> Result<(), ApplyError> {
        let mut trees = BTreeMap::new();
        for dir in dirs {
            let tree = scan_plugin_tree(dir).map_err(ApplyError::ValidationFailed)?;
            trees.insert(tree.plugin_id.clone(), tree);
        }
        if let Ok(mut guard) = self.plugin_dirs.write() {
            *guard = dirs.to_vec();
        }
        if let Ok(mut st) = self.state.write() {
            st.snapshot.plugins.extend(trees);
        }
        Ok(())
    }

    pub fn track_in_flight_call(&self) -> InFlightGuard {
        InFlightGuard::acquire(Arc::clone(&self.in_flight), Arc::clone(&self.in_flight_notify))
    }

    pub fn bump_schema_epoch(&self) {
        if let Ok(mut st) = self.state.write() {
            st.schema_epoch = st.schema_epoch.saturating_add(1);
        }
    }

    pub fn diagnostics(&self) -> ApplyDiagnostics {
        let Ok(st) = self.state.read() else {
            return empty_error_diagnostics(self.server_pid);
        };
        ApplyDiagnostics {
            generation_num: st.generation_num,
            generation_id: format!("gen_{}", st.generation_num),
            server_pid: self.server_pid,
            restart_needed: st.restart_needed.clone(),
            last_status: st.last_status.clone(),
            diagnostics: st.diagnostics.clone(),
            drained_generations: st.drained_generations,
            active_plugins: st.snapshot.plugins.keys().cloned().collect(),
        }
    }

    pub async fn apply_from_disk(&self, authority: &ApplyAuthority) -> Result<ApplyOutcome, ApplyError> {
        authority.check_apply()?;
        let _lock = self.apply_lock.lock().await;
        self.set_waiting("scanning workspace");

        let next_snapshot = match self.scan_next_snapshot_async().await {
            Ok(snap) => snap,
            Err(err) => {
                self.record_failure(&err);
                self.clear_waiting();
                return Err(err);
            }
        };

        let result = self.execute_apply_locked(next_snapshot).await;
        self.clear_waiting();
        result
    }

    pub async fn apply_snapshot(
        &self,
        authority: &ApplyAuthority,
        next_snapshot: ApplySnapshot,
    ) -> Result<ApplyOutcome, ApplyError> {
        authority.check_apply()?;
        let _lock = self.apply_lock.lock().await;
        self.set_waiting("evaluating snapshot");
        let result = self.execute_apply_locked(next_snapshot).await;
        self.clear_waiting();
        result
    }

    pub fn request_restart(
        &self,
        authority: &ApplyAuthority,
        reason: Option<String>,
    ) -> Result<SupervisorRestartRecord, ApplyError> {
        let diag = self.diagnostics();
        let restart_reason = reason.unwrap_or_else(|| {
            if diag.restart_needed.is_empty() {
                "owner requested clean supervisor restart".to_owned()
            } else {
                format!("base restart for {} changed path(s)", diag.restart_needed.len())
            }
        });
        self.supervisor
            .trigger_clean_restart(authority, restart_reason, diag.restart_needed)
    }

    fn read_state_snapshot(&self) -> Result<(ApplySnapshot, u64, u64), ApplyError> {
        let st = self
            .state
            .read()
            .map_err(|_| ApplyError::Internal("apply state lock poisoned".to_owned()))?;
        Ok((st.snapshot.clone(), st.generation_num, st.schema_epoch))
    }

    fn current_schema_epoch(&self, fallback: u64) -> u64 {
        self.state.read().map_or(fallback, |st| st.schema_epoch)
    }

    async fn scan_next_snapshot_async(&self) -> Result<ApplySnapshot, ApplyError> {
        let binary_version = self.state.read().map_or_else(
            |_| env!("CARGO_PKG_VERSION").to_owned(),
            |st| st.snapshot.binary_version.clone(),
        );
        let watch_dir = self.base_watch_dir.read().ok().and_then(|g| g.clone());
        let dirs = self.plugin_dirs.read().map_or_default(|g| g.clone());

        tokio::task::spawn_blocking(move || {
            let mut next = ApplySnapshot::new(binary_version);
            if let Some(dir) = watch_dir {
                next.base_files = scan_base_watch_dir(&dir).map_err(ApplyError::Internal)?;
            }
            for dir in dirs {
                let tree = scan_plugin_tree(&dir).map_err(ApplyError::ValidationFailed)?;
                next.plugins.insert(tree.plugin_id.clone(), tree);
            }
            Ok(next)
        })
        .await
        .map_err(|err| ApplyError::Internal(format!("scan snapshot task failed: {err}")))?
    }

    async fn execute_apply_locked(&self, next_snapshot: ApplySnapshot) -> Result<ApplyOutcome, ApplyError> {
        let (current_snapshot, current_gen, start_epoch) = self.read_state_snapshot()?;
        let diff = classify_apply_diff(&current_snapshot, &next_snapshot);

        match diff.clone() {
            ApplyDiff::NoOp => Ok(self.noop_outcome(current_gen, diff)),
            ApplyDiff::RestartRequired { restart_paths, .. } => {
                Ok(self.record_restart_required(current_gen, restart_paths, diff))
            }
            ApplyDiff::LiveReload { affected_plugins, .. } => {
                self.check_protected_plugins(&affected_plugins)?;
                let next_gen = current_gen + 1;
                let staged_dir = self.data_dir.join("generations").join(format!("gen_{next_gen}"));
                let res = self
                    .stage_and_publish(
                        next_gen,
                        &staged_dir,
                        &affected_plugins,
                        &next_snapshot,
                        start_epoch,
                        diff,
                    )
                    .await;
                if let Err(err) = &res {
                    remove_dir_best_effort(staged_dir).await;
                    self.record_failure(err);
                }
                res
            }
        }
    }

    fn noop_outcome(&self, current_gen: u64, diff: ApplyDiff) -> ApplyOutcome {
        ApplyOutcome {
            status: "no_op".to_owned(),
            generation_num: current_gen,
            generation_id: format!("gen_{current_gen}"),
            server_pid: self.server_pid,
            diff,
            affected_plugins: Vec::new(),
            restart_needed: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    fn record_restart_required(&self, current_gen: u64, restart_paths: Vec<String>, diff: ApplyDiff) -> ApplyOutcome {
        if let Ok(mut st) = self.state.write() {
            st.restart_needed = restart_paths.clone();
            st.last_status = "restart_required".to_owned();
        }
        self.events_tx.send_replace(GenerationEvent {
            generation_num: current_gen,
            generation_id: format!("gen_{current_gen}"),
            server_pid: self.server_pid,
            kind: "restart_required".to_owned(),
            affected_plugins: Vec::new(),
            restart_needed: restart_paths.clone(),
            published_at_ms: epoch_now_ms(),
        });
        ApplyOutcome {
            status: "restart_required".to_owned(),
            generation_num: current_gen,
            generation_id: format!("gen_{current_gen}"),
            server_pid: self.server_pid,
            diff,
            affected_plugins: Vec::new(),
            restart_needed: restart_paths,
            diagnostics: Vec::new(),
        }
    }

    fn check_protected_plugins(&self, affected: &[String]) -> Result<(), ApplyError> {
        let protected = self
            .protected_plugins
            .read()
            .map_err(|_| ApplyError::Internal("protected plugins lock poisoned".to_owned()))?;
        for id in affected {
            if id == "pi" || id.starts_with("pi.") || protected.contains(id) {
                return Err(ApplyError::ProtectedPlugin(format!(
                    "plugin \"{id}\" is protected and cannot be hot-reloaded"
                )));
            }
        }
        Ok(())
    }

    async fn stage_and_publish(
        &self,
        next_gen: u64,
        staged_dir: &Path,
        affected_plugins: &[String],
        next_snapshot: &ApplySnapshot,
        start_epoch: u64,
        diff: ApplyDiff,
    ) -> Result<ApplyOutcome, ApplyError> {
        self.set_waiting("staging generation");
        let staged_guests = self
            .stage_affected_closure(affected_plugins, next_snapshot, staged_dir, next_gen)
            .await?;

        self.set_waiting("quiescing in-flight calls");
        if let Err(err) = self.quiesce_in_flight().await {
            dispose_staged_list(staged_guests).await;
            return Err(err);
        }

        let current_epoch = self.current_schema_epoch(start_epoch);
        if current_epoch != start_epoch {
            dispose_staged_list(staged_guests).await;
            return Err(ApplyError::MigrationRace(format!(
                "concurrent schema migration changed epoch ({start_epoch} -> {current_epoch}); staged gen_{next_gen} aborted"
            )));
        }

        self.set_waiting("publishing generation");
        let superseded_guests = self.swap_guests(staged_guests).await;
        let old_dirs = self.commit_active_generation(next_gen, staged_dir, next_snapshot)?;
        let gen_id = format!("gen_{next_gen}");
        self.events_tx.send_replace(GenerationEvent {
            generation_num: next_gen,
            generation_id: gen_id.clone(),
            server_pid: self.server_pid,
            kind: "live_reload".to_owned(),
            affected_plugins: affected_plugins.to_vec(),
            restart_needed: Vec::new(),
            published_at_ms: epoch_now_ms(),
        });

        self.set_waiting("draining superseded generation");
        for old_handle in superseded_guests {
            ThirdPartyNodeHost::dispose_superseded_guest(old_handle).await;
        }
        for old_dir in old_dirs {
            remove_dir_best_effort(old_dir).await;
        }

        Ok(ApplyOutcome {
            status: "live_reload".to_owned(),
            generation_num: next_gen,
            generation_id: gen_id,
            server_pid: self.server_pid,
            diff,
            affected_plugins: affected_plugins.to_vec(),
            restart_needed: Vec::new(),
            diagnostics: Vec::new(),
        })
    }

    async fn stage_affected_closure(
        &self,
        affected_plugins: &[String],
        next_snapshot: &ApplySnapshot,
        staged_dir: &Path,
        next_gen: u64,
    ) -> Result<Vec<GuestProcessHandle>, ApplyError> {
        let mut staged_guests = Vec::new();
        for plugin_id in affected_plugins {
            let Some(tree) = next_snapshot.plugins.get(plugin_id) else {
                continue;
            };
            if let Err(err) = self
                .stage_single_plugin(tree, staged_dir, next_gen, &mut staged_guests)
                .await
            {
                dispose_staged_list(staged_guests).await;
                return Err(err);
            }
        }
        Ok(staged_guests)
    }

    async fn swap_guests(
        &self,
        staged_guests: Vec<GuestProcessHandle>,
    ) -> Vec<Arc<tokio::sync::Mutex<GuestProcessHandle>>> {
        let mut superseded = Vec::new();
        if let Some(host) = &self.third_party_host {
            for guest in staged_guests {
                let (_summary, old) = host.swap_staged_guest(guest).await;
                if let Some(old_handle) = old {
                    superseded.push(old_handle);
                }
            }
        }
        superseded
    }

    async fn stage_single_plugin(
        &self,
        tree: &PluginFileTree,
        staged_dir: &Path,
        next_gen: u64,
        staged_guests: &mut Vec<GuestProcessHandle>,
    ) -> Result<(), ApplyError> {
        validate_js_syntax_async(tree).await?;
        let tree_owned = tree.clone();
        let staged_owned = staged_dir.to_path_buf();
        tokio::task::spawn_blocking(move || stage_plugin_files_blocking(&tree_owned, &staged_owned))
            .await
            .map_err(|err| ApplyError::Internal(format!("stage files task failed: {err}")))??;

        if let Some(host) = &self.third_party_host {
            let guest = host.stage_plugin_dir(&tree.plugin_dir, next_gen).await.map_err(|err| {
                ApplyError::ValidationFailed(format!("guest stage failed for {}: {err}", tree.plugin_id))
            })?;
            staged_guests.push(guest);
        }
        Ok(())
    }

    async fn quiesce_in_flight(&self) -> Result<(), ApplyError> {
        let deadline = tokio::time::Instant::now() + self.quiesce_timeout;
        while self.in_flight.load(Ordering::Acquire) > 0 {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(ApplyError::QuiesceTimeout(
                    "timed out waiting for in-flight calls to quiesce".to_owned(),
                ));
            }
            let remaining = deadline - now;
            if tokio::time::timeout(remaining, self.in_flight_notify.notified())
                .await
                .is_err()
                && self.in_flight.load(Ordering::Acquire) > 0
            {
                return Err(ApplyError::QuiesceTimeout(
                    "timed out waiting for in-flight calls to quiesce".to_owned(),
                ));
            }
        }
        Ok(())
    }

    fn commit_active_generation(
        &self,
        next_gen: u64,
        staged_dir: &Path,
        next_snapshot: &ApplySnapshot,
    ) -> Result<Vec<PathBuf>, ApplyError> {
        let mut st = self
            .state
            .write()
            .map_err(|_| ApplyError::Internal("apply state lock poisoned".to_owned()))?;
        let superseded_dirs: Vec<PathBuf> = std::mem::take(&mut st.staged_dirs)
            .into_iter()
            .filter_map(|(gen_num, dir)| (gen_num < next_gen).then_some(dir))
            .collect();
        st.generation_num = next_gen;
        st.snapshot = next_snapshot.clone();
        st.restart_needed.clear();
        st.last_status = "live_reload".to_owned();
        st.diagnostics.clear();
        st.drained_generations = st.drained_generations.saturating_add(1);
        st.staged_dirs.insert(next_gen, staged_dir.to_path_buf());
        Ok(superseded_dirs)
    }

    fn record_failure(&self, err: &ApplyError) {
        if let Ok(mut st) = self.state.write() {
            st.last_status = "failed".to_owned();
            st.diagnostics.push(PluginDiagnostic {
                plugin_id: "pi.control".to_owned(),
                severity: "error".to_owned(),
                message: err.to_string(),
            });
            if st.diagnostics.len() > 32 {
                let excess = st.diagnostics.len() - 32;
                st.diagnostics.drain(0..excess);
            }
        }
    }

    fn set_waiting(&self, on: &str) {
        if let Ok(mut guard) = self.applying_status.write() {
            *guard = Some(ApplyingStatus {
                on: on.to_owned(),
                since: epoch_now_ms(),
            });
        }
    }

    fn clear_waiting(&self) {
        if let Ok(mut guard) = self.applying_status.write() {
            *guard = None;
        }
    }
}

fn build_initial_snapshot(binary_version: String) -> (ApplySnapshot, Option<PathBuf>) {
    let mut snapshot = ApplySnapshot::new(binary_version);
    let base_watch_dir = std::env::var_os(BASE_WATCH_DIR_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    if let Some(dir) = &base_watch_dir
        && let Ok(files) = scan_base_watch_dir(dir)
    {
        snapshot.base_files = files;
    }
    (snapshot, base_watch_dir)
}

fn empty_error_diagnostics(server_pid: u32) -> ApplyDiagnostics {
    ApplyDiagnostics {
        generation_num: 1,
        generation_id: "gen_1".to_owned(),
        server_pid,
        restart_needed: Vec::new(),
        last_status: "error".to_owned(),
        diagnostics: Vec::new(),
        drained_generations: 0,
        active_plugins: Vec::new(),
    }
}

fn stage_plugin_files_blocking(tree: &PluginFileTree, staged_dir: &Path) -> Result<(), ApplyError> {
    if !tree.files.contains_key(MANIFEST_FILENAME) {
        return Err(ApplyError::ValidationFailed(format!(
            "plugin \"{}\" missing manifest",
            tree.plugin_id
        )));
    }
    for rel in tree.files.keys() {
        if rel.ends_with(".ts") || rel.ends_with(".tsx") {
            let full = tree.plugin_dir.join(rel);
            let text = std::fs::read_to_string(&full)
                .map_err(|err| ApplyError::ValidationFailed(format!("failed to read {rel}: {err}")))?;
            check_ts_basic_validity(&tree.plugin_id, rel, &text)?;
        }
    }
    let web_dir = staged_dir.join("web");
    std::fs::create_dir_all(&web_dir)
        .map_err(|err| ApplyError::Internal(format!("create staged dir failed: {err}")))?;
    if let Some(web_rel) = ["web.mjs", "web.js", "web.tsx", "web.ts"]
        .into_iter()
        .find(|candidate| tree.files.contains_key(*candidate))
    {
        let src_path = tree.plugin_dir.join(web_rel);
        let dst_path = web_dir.join(format!("{}.js", tree.plugin_id));
        let bytes = std::fs::read(&src_path)
            .map_err(|err| ApplyError::ValidationFailed(format!("read web bundle failed: {err}")))?;
        std::fs::write(&dst_path, bytes)
            .map_err(|err| ApplyError::Internal(format!("write staged web bundle failed: {err}")))?;
    }
    Ok(())
}

fn cleanup_staged_dir_blocking(path: &Path) {
    if path.exists() {
        let _rm = std::fs::remove_dir_all(path);
    }
}

async fn remove_dir_best_effort(path: PathBuf) {
    let _join = tokio::task::spawn_blocking(move || cleanup_staged_dir_blocking(&path)).await;
}

async fn dispose_staged_list(staged_guests: Vec<GuestProcessHandle>) {
    for guest in staged_guests {
        ThirdPartyNodeHost::dispose_staged_guest(guest).await;
    }
}

async fn validate_js_syntax_async(tree: &PluginFileTree) -> Result<(), ApplyError> {
    for rel in tree.files.keys() {
        if !(rel.ends_with(".mjs") || rel.ends_with(".js")) {
            continue;
        }
        let full = tree.plugin_dir.join(rel);
        let output = Command::new("node")
            .arg("--check")
            .arg(&full)
            .output()
            .await
            .map_err(|err| ApplyError::Internal(format!("node --check spawn failed: {err}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(ApplyError::ValidationFailed(format!(
                "syntax error in {}/{rel}: {stderr}",
                tree.plugin_id
            )));
        }
    }
    Ok(())
}

fn check_ts_basic_validity(plugin_id: &str, rel: &str, text: &str) -> Result<(), ApplyError> {
    if text.contains("@ts-syntax-error") || text.contains("TYPE_ERROR:") {
        return Err(ApplyError::ValidationFailed(format!("type error in {plugin_id}/{rel}")));
    }
    let mut brace_depth: i32 = 0;
    let mut paren_depth: i32 = 0;
    for ch in text.chars() {
        match ch {
            '{' => brace_depth += 1,
            '}' => brace_depth -= 1,
            '(' => paren_depth += 1,
            ')' => paren_depth -= 1,
            _ => {}
        }
        if brace_depth < 0 || paren_depth < 0 {
            return Err(ApplyError::ValidationFailed(format!(
                "unbalanced delimiter in {plugin_id}/{rel}"
            )));
        }
    }
    if brace_depth != 0 || paren_depth != 0 {
        return Err(ApplyError::ValidationFailed(format!(
            "unclosed delimiter in {plugin_id}/{rel}"
        )));
    }
    Ok(())
}

use super::ring::{OutputRateLimiter, ScrollbackRing};
use super::sanitize::{Utf8ChunkDecoder, sanitize_terminal_output};
use super::types::{
    AttachTicket, DEFAULT_MAX_WRITE_BYTES, DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS, DEFAULT_TICKET_TTL_MS,
    OpenTerminalRequest, ReadReplayResponse, TerminalError, TerminalHandle, TerminalServerEvent, TerminalState,
    ViewerSizeRequest, clamp_dimensions,
};
use crate::identity::wall_now_ms;
use crate::machine::pty::{PortablePtyConfig, PortablePtyDriver};
use crate::machine::ssh::{SshHostState, SshMachineManager};
use roam_core::MachineId;
use rustix::fs::rename as atomic_rename;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::{broadcast, watch};

const BROADCAST_CAPACITY: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedTerminal {
    handle: TerminalHandle,
    ring: ScrollbackRing,
}

struct LiveViewer {
    principal: String,
    size: ViewerSizeRequest,
    revoke_tx: watch::Sender<Option<String>>,
}

struct TerminalEntry {
    handle: TerminalHandle,
    ring: ScrollbackRing,
    utf8: Utf8ChunkDecoder,
    rate_limiter: OutputRateLimiter,
    driver: Option<Arc<PortablePtyDriver>>,
    viewers: HashMap<String, LiveViewer>,
    events_tx: broadcast::Sender<TerminalServerEvent>,
}

impl TerminalEntry {
    fn new(handle: TerminalHandle, ring: ScrollbackRing, driver: Option<Arc<PortablePtyDriver>>) -> Self {
        let (events_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            handle,
            ring,
            utf8: Utf8ChunkDecoder::default(),
            rate_limiter: OutputRateLimiter::default(),
            driver,
            viewers: HashMap::new(),
            events_tx,
        }
    }

    fn has_write_grant(&self, principal: &str) -> bool {
        self.handle.owner_principal == principal || self.handle.write_grants.contains(principal)
    }

    fn emit_event(&self, event: TerminalServerEvent) {
        // Zero active WebSocket subscribers is normal when detached.
        drop(self.events_tx.send(event));
    }

    fn effective_dimensions(&self, fallback: (u16, u16)) -> (u16, u16) {
        let latest_writer = self
            .viewers
            .values()
            .filter(|v| v.size.writable)
            .max_by_key(|v| (v.size.updated_at_ms, v.size.viewer_id.clone()));
        if let Some(writer) = latest_writer {
            return (writer.size.cols, writer.size.rows);
        }
        let mut iter = self.viewers.values();
        let Some(first) = iter.next() else {
            return fallback;
        };
        let mut cols = first.size.cols;
        let mut rows = first.size.rows;
        for viewer in iter {
            cols = cols.min(viewer.size.cols);
            rows = rows.min(viewer.size.rows);
        }
        (cols, rows)
    }

    fn sync_effective_size(&mut self, fallback: (u16, u16), now_ms: u64) -> (u16, u16) {
        let (cols, rows) = self.effective_dimensions(fallback);
        if (cols, rows) != (self.handle.cols, self.handle.rows) {
            self.handle.cols = cols;
            self.handle.rows = rows;
            self.handle.updated_at_ms = now_ms;
            if let Some(driver) = &self.driver {
                // Best-effort resize: exited PTYs return EIO on TIOCSWINSZ.
                drop(driver.resize(cols, rows));
            }
            self.emit_event(TerminalServerEvent::Resize {
                terminal_id: self.handle.id.clone(),
                cols,
                rows,
            });
        }
        (cols, rows)
    }
}

struct EnvTerminalBucket {
    entries: Mutex<BTreeMap<String, Arc<Mutex<TerminalEntry>>>>,
    tickets: Mutex<HashMap<String, AttachTicket>>,
    next_id: AtomicU64,
}

impl EnvTerminalBucket {
    fn new() -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
            tickets: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }
}

fn global_env_buckets() -> &'static Mutex<HashMap<PathBuf, Arc<EnvTerminalBucket>>> {
    static BUCKETS: OnceLock<Mutex<HashMap<PathBuf, Arc<EnvTerminalBucket>>>> = OnceLock::new();
    BUCKETS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn bucket_for_state_dir(state_dir: &Path) -> Arc<EnvTerminalBucket> {
    let key = std::fs::canonicalize(state_dir).unwrap_or_else(|_| state_dir.to_path_buf());
    let Ok(mut map) = global_env_buckets().lock() else {
        return Arc::new(EnvTerminalBucket::new());
    };
    Arc::clone(map.entry(key).or_insert_with(|| Arc::new(EnvTerminalBucket::new())))
}

/// Live viewer subscription returned on attach.
pub struct ViewerAttachmentHandle {
    pub viewer_id: String,
    pub terminal_id: String,
    pub principal: String,
    pub writable: bool,
    pub events_rx: broadcast::Receiver<TerminalServerEvent>,
    pub revoke_rx: watch::Receiver<Option<String>>,
}

/// Env-owned persistent terminal manager decoupled from HTTP/WebSocket and worker lifetimes.
#[derive(Clone)]
pub struct TerminalManager {
    state_dir: Option<PathBuf>,
    bucket: Arc<EnvTerminalBucket>,
    ssh_machines: Option<Arc<SshMachineManager>>,
}

impl Default for TerminalManager {
    fn default() -> Self {
        Self::new_in_memory()
    }
}

impl TerminalManager {
    pub fn new_in_memory() -> Self {
        Self {
            state_dir: None,
            bucket: Arc::new(EnvTerminalBucket::new()),
            ssh_machines: None,
        }
    }

    pub fn open(state_dir: PathBuf, ssh_machines: Option<Arc<SshMachineManager>>) -> Self {
        let term_dir = state_dir.join("terminals");
        drop(std::fs::create_dir_all(&term_dir));
        let bucket = bucket_for_state_dir(&state_dir);
        let manager = Self {
            state_dir: Some(state_dir),
            bucket,
            ssh_machines,
        };
        manager.load_persisted_entries();
        manager
    }

    pub fn with_ssh_machines(mut self, ssh_machines: Arc<SshMachineManager>) -> Self {
        self.ssh_machines = Some(ssh_machines);
        self
    }

    fn terminals_dir(&self) -> Option<PathBuf> {
        self.state_dir.as_ref().map(|d| d.join("terminals"))
    }

    fn load_persisted_entries(&self) {
        let Some(dir) = self.terminals_dir() else {
            return;
        };
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            return;
        };
        let Ok(mut entries) = self.bucket.entries.lock() else {
            return;
        };
        for item in read_dir.flatten() {
            let path = item.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(persisted) = serde_json::from_str::<PersistedTerminal>(&raw) else {
                continue;
            };
            // Keep any already-live env-owned PTY entry intact across server restarts.
            entries
                .entry(persisted.handle.id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(TerminalEntry::new(persisted.handle, persisted.ring, None))));
        }
    }

    fn persist_entry(&self, entry: &TerminalEntry) {
        let Some(dir) = self.terminals_dir() else {
            return;
        };
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let persisted = PersistedTerminal {
            handle: entry.handle.clone(),
            ring: entry.ring.clone(),
        };
        let Ok(bytes) = serde_json::to_vec(&persisted) else {
            return;
        };
        let Ok(mut tmp) = tempfile::NamedTempFile::new_in(&dir) else {
            return;
        };
        if tmp.write_all(&bytes).is_err() || tmp.flush().is_err() {
            return;
        }
        let target = dir.join(format!("{}.json", safe_file_stem(&entry.handle.id)));
        // Best-effort atomic snapshot; live PTY remains authoritative in memory.
        let _ = atomic_rename(tmp.path(), &target);
    }

    fn next_token(&self, prefix: &str) -> String {
        let seq = self.bucket.next_id.fetch_add(1, Ordering::Relaxed);
        let mut rand_bytes = [0u8; 8];
        // Fallback to zeroed suffix only if OS CSPRNG is unavailable; seq still guarantees uniqueness.
        let _ = getrandom::fill(&mut rand_bytes);
        let hex: String = rand_bytes.iter().map(|b| format!("{b:02x}")).collect();
        format!("{prefix}-{seq}-{hex}")
    }

    fn get_entry(&self, terminal_id: &str) -> Result<Arc<Mutex<TerminalEntry>>, TerminalError> {
        let entries = self
            .bucket
            .entries
            .lock()
            .map_err(|_| TerminalError::Io("terminal registry lock poisoned".to_owned()))?;
        entries
            .get(terminal_id)
            .cloned()
            .ok_or_else(|| TerminalError::NotFound(format!("terminal `{terminal_id}` not found")))
    }

    pub fn open_terminal(
        &self,
        req: OpenTerminalRequest,
        principal: &str,
        now_ms: u64,
    ) -> Result<TerminalHandle, TerminalError> {
        let machine_id = req.machine_id.clone().unwrap_or_else(|| "local".to_owned());
        if machine_id != "local" {
            self.ensure_remote_machine_connected(&machine_id)?;
        }
        let (handle, pty_cfg) = self.build_open_spec(req, &machine_id, principal, now_ms);
        let id = handle.id.clone();
        let entry = Arc::new(Mutex::new(TerminalEntry::new(handle, ScrollbackRing::default(), None)));
        if machine_id == "local" {
            let driver = self.spawn_bound_pty(&pty_cfg, Arc::clone(&entry))?;
            if let Ok(mut guard) = entry.lock() {
                guard.handle.pid = driver.pid();
                guard.driver = Some(driver);
            }
        }
        let snapshot = {
            let guard = entry
                .lock()
                .map_err(|_| TerminalError::Io("terminal entry lock poisoned".to_owned()))?;
            self.persist_entry(&guard);
            guard.handle.clone()
        };
        let mut entries = self
            .bucket
            .entries
            .lock()
            .map_err(|_| TerminalError::Io("terminal registry lock poisoned".to_owned()))?;
        entries.insert(id, entry);
        Ok(snapshot)
    }

    fn build_open_spec(
        &self,
        req: OpenTerminalRequest,
        machine_id: &str,
        principal: &str,
        now_ms: u64,
    ) -> (TerminalHandle, PortablePtyConfig) {
        let dims = clamp_dimensions(
            req.cols.unwrap_or(DEFAULT_TERMINAL_COLS),
            req.rows.unwrap_or(DEFAULT_TERMINAL_ROWS),
        );
        let program = req.program.unwrap_or_else(|| "/bin/sh".to_owned());
        let cwd = req
            .cwd
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let handle = TerminalHandle {
            id: req
                .id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| self.next_token("term")),
            machine_id: machine_id.to_owned(),
            pid: None,
            seq: 0,
            cols: dims.0,
            rows: dims.1,
            owner_principal: principal.to_owned(),
            write_grants: BTreeSet::from([principal.to_owned()]),
            state: TerminalState::Running,
            command: format_command_label(&program, &req.args),
            cwd: cwd.display().to_string(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        let cfg = PortablePtyConfig {
            program,
            args: req.args,
            cwd,
            env: req.env,
            cols: dims.0,
            rows: dims.1,
        };
        (handle, cfg)
    }

    /// Opens a synthetic (driver-less) terminal for deterministic stateful fuzzing and unit tests.
    pub fn open_synthetic(
        &self,
        id: Option<String>,
        machine_id: &str,
        owner_principal: &str,
        size: (u16, u16),
        max_ring_bytes: usize,
        now_ms: u64,
    ) -> Result<TerminalHandle, TerminalError> {
        let (cols, rows) = clamp_dimensions(size.0, size.1);
        let id = id.unwrap_or_else(|| self.next_token("term"));
        let mut write_grants = BTreeSet::new();
        write_grants.insert(owner_principal.to_owned());
        let handle = TerminalHandle {
            id: id.clone(),
            machine_id: machine_id.to_owned(),
            pid: None,
            seq: 0,
            cols,
            rows,
            owner_principal: owner_principal.to_owned(),
            write_grants,
            state: TerminalState::Running,
            command: "synthetic".to_owned(),
            cwd: ".".to_owned(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        let entry = Arc::new(Mutex::new(TerminalEntry::new(
            handle.clone(),
            ScrollbackRing::new(max_ring_bytes, 64),
            None,
        )));
        let mut entries = self
            .bucket
            .entries
            .lock()
            .map_err(|_| TerminalError::Io("terminal registry lock poisoned".to_owned()))?;
        entries.insert(id, entry);
        Ok(handle)
    }

    fn spawn_bound_pty(
        &self,
        cfg: &PortablePtyConfig,
        entry: Arc<Mutex<TerminalEntry>>,
    ) -> Result<Arc<PortablePtyDriver>, TerminalError> {
        let mgr_out = self.clone();
        let entry_out = Arc::clone(&entry);
        let mgr_exit = self.clone();
        let entry_exit = Arc::clone(&entry);
        let driver = PortablePtyDriver::spawn(
            cfg,
            move |bytes| {
                mgr_out.ingest_raw_bytes(&entry_out, bytes, wall_now_ms());
            },
            move |code| {
                mgr_exit.mark_exited(&entry_exit, code, wall_now_ms());
            },
        )
        .map_err(|err| TerminalError::Io(err.to_string()))?;
        Ok(Arc::new(driver))
    }

    fn ensure_remote_machine_connected(&self, machine_id: &str) -> Result<(), TerminalError> {
        let Some(ssh) = &self.ssh_machines else {
            return Err(TerminalError::RemoteDisconnected(format!(
                "remote machine `{machine_id}` unavailable: ssh manager not configured"
            )));
        };
        let id = MachineId::try_from(machine_id).map_err(|err| {
            TerminalError::RemoteDisconnected(format!("invalid remote machine `{machine_id}`: {err}"))
        })?;
        let host = ssh.get_host(&id).map_err(|_| {
            TerminalError::RemoteDisconnected(format!("remote machine `{machine_id}` is not registered"))
        })?;
        if host.state != SshHostState::Connected {
            return Err(TerminalError::RemoteDisconnected(format!(
                "remote machine `{machine_id}` is disconnected (never falls back to local)"
            )));
        }
        Ok(())
    }

    fn ingest_raw_bytes(&self, entry: &Arc<Mutex<TerminalEntry>>, bytes: &[u8], now_ms: u64) {
        let Ok(mut guard) = entry.lock() else {
            return;
        };
        if guard.handle.state == TerminalState::Closed {
            return;
        }
        let (allowed, throttled) = guard.rate_limiter.admit(bytes.len(), now_ms);
        if allowed == 0 {
            return;
        }
        let decoded = guard.utf8.push(&bytes[..allowed]);
        let sanitized = sanitize_terminal_output(&decoded);
        if sanitized.is_empty() {
            return;
        }
        let chunk = guard.ring.push(sanitized, now_ms);
        guard.handle.seq = chunk.seq;
        guard.handle.updated_at_ms = now_ms;
        guard.emit_event(TerminalServerEvent::Output {
            terminal_id: guard.handle.id.clone(),
            seq: chunk.seq,
            data: chunk.data,
            ts_ms: chunk.ts_ms,
            throttled,
        });
        self.persist_entry(&guard);
    }

    /// Injects raw PTY bytes directly (for tests/fuzzers verifying split UTF-8, sanitization, and rate caps).
    pub fn push_raw_output(&self, terminal_id: &str, bytes: &[u8], now_ms: u64) -> Result<u64, TerminalError> {
        let entry = self.get_entry(terminal_id)?;
        self.ingest_raw_bytes(&entry, bytes, now_ms);
        let guard = entry
            .lock()
            .map_err(|_| TerminalError::Io("terminal entry lock poisoned".to_owned()))?;
        Ok(guard.handle.seq)
    }

    fn mark_exited(&self, entry: &Arc<Mutex<TerminalEntry>>, code: i32, now_ms: u64) {
        let Ok(mut guard) = entry.lock() else {
            return;
        };
        if guard.handle.state == TerminalState::Closed {
            return;
        }
        let flushed = guard.utf8.flush();
        let sanitized = sanitize_terminal_output(&flushed);
        if !sanitized.is_empty() {
            let chunk = guard.ring.push(sanitized, now_ms);
            guard.handle.seq = chunk.seq;
            guard.emit_event(TerminalServerEvent::Output {
                terminal_id: guard.handle.id.clone(),
                seq: chunk.seq,
                data: chunk.data,
                ts_ms: chunk.ts_ms,
                throttled: false,
            });
        }
        guard.handle.state = TerminalState::Exited { code };
        guard.handle.updated_at_ms = now_ms;
        guard.emit_event(TerminalServerEvent::State {
            terminal_id: guard.handle.id.clone(),
            state: TerminalState::Exited { code },
        });
        self.persist_entry(&guard);
    }

    /// Marks remote SSH terminals lost when the remote SSH transport disconnects.
    pub fn notify_remote_loss(&self, machine_id: &str, now_ms: u64) -> usize {
        let Ok(entries) = self.bucket.entries.lock() else {
            return 0;
        };
        let mut affected = 0usize;
        for entry in entries.values() {
            if let Ok(mut guard) = entry.lock()
                && guard.handle.machine_id == machine_id
                && guard.handle.state == TerminalState::Running
            {
                guard.handle.state = TerminalState::Exited { code: 255 };
                guard.handle.updated_at_ms = now_ms;
                guard.emit_event(TerminalServerEvent::State {
                    terminal_id: guard.handle.id.clone(),
                    state: TerminalState::Exited { code: 255 },
                });
                self.persist_entry(&guard);
                affected += 1;
            }
        }
        affected
    }

    pub fn issue_ticket(
        &self,
        terminal_id: &str,
        principal: &str,
        writable_requested: bool,
        now_ms: u64,
        ttl_ms: Option<u64>,
    ) -> Result<AttachTicket, TerminalError> {
        let entry = self.get_entry(terminal_id)?;
        let writable = {
            let guard = entry
                .lock()
                .map_err(|_| TerminalError::Io("terminal entry lock poisoned".to_owned()))?;
            if guard.handle.state == TerminalState::Closed {
                return Err(TerminalError::Closed(format!("terminal `{terminal_id}` is closed")));
            }
            writable_requested && guard.has_write_grant(principal)
        };
        let ticket = AttachTicket {
            ticket_id: self.next_token("tkt"),
            terminal_id: terminal_id.to_owned(),
            principal: principal.to_owned(),
            writable,
            issued_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl_ms.unwrap_or(DEFAULT_TICKET_TTL_MS).clamp(100, 300_000)),
            used: false,
            revoked: false,
        };
        let mut tickets = self
            .bucket
            .tickets
            .lock()
            .map_err(|_| TerminalError::Io("ticket lock poisoned".to_owned()))?;
        tickets.insert(ticket.ticket_id.clone(), ticket.clone());
        Ok(ticket)
    }

    pub fn consume_ticket(
        &self,
        ticket_id: &str,
        terminal_id: &str,
        now_ms: u64,
    ) -> Result<AttachTicket, TerminalError> {
        let mut tickets = self
            .bucket
            .tickets
            .lock()
            .map_err(|_| TerminalError::Io("ticket lock poisoned".to_owned()))?;
        let Some(ticket) = tickets.get_mut(ticket_id) else {
            return Err(TerminalError::InvalidTicket("unknown attach ticket".to_owned()));
        };
        if ticket.terminal_id != terminal_id {
            return Err(TerminalError::InvalidTicket("ticket terminal mismatch".to_owned()));
        }
        if ticket.revoked {
            return Err(TerminalError::InvalidTicket("attach ticket revoked".to_owned()));
        }
        if ticket.used {
            return Err(TerminalError::InvalidTicket("attach ticket already used".to_owned()));
        }
        if now_ms > ticket.expires_at_ms {
            return Err(TerminalError::InvalidTicket("attach ticket expired".to_owned()));
        }
        ticket.used = true;
        Ok(ticket.clone())
    }

    pub fn attach_viewer(
        &self,
        terminal_id: &str,
        principal: &str,
        writable: bool,
        size: (u16, u16),
        after_seq: u64,
        now_ms: u64,
    ) -> Result<(ViewerAttachmentHandle, TerminalServerEvent), TerminalError> {
        let entry = self.get_entry(terminal_id)?;
        let viewer_id = self.next_token("view");
        let (revoke_tx, revoke_rx) = watch::channel(None);
        let mut guard = entry
            .lock()
            .map_err(|_| TerminalError::Io("terminal entry lock poisoned".to_owned()))?;
        if guard.handle.state == TerminalState::Closed {
            return Err(TerminalError::Closed(format!("terminal `{terminal_id}` is closed")));
        }
        let effective_writable = writable && guard.has_write_grant(principal);
        let (clamped_cols, clamped_rows) = clamp_dimensions(size.0, size.1);
        guard.viewers.insert(
            viewer_id.clone(),
            LiveViewer {
                principal: principal.to_owned(),
                size: ViewerSizeRequest {
                    viewer_id: viewer_id.clone(),
                    principal: principal.to_owned(),
                    writable: effective_writable,
                    cols: clamped_cols,
                    rows: clamped_rows,
                    updated_at_ms: now_ms,
                },
                revoke_tx,
            },
        );
        let fallback = (guard.handle.cols, guard.handle.rows);
        guard.sync_effective_size(fallback, now_ms);
        let (chunks, gap, truncated_before_seq, _) = guard.ring.read_after(after_seq, 0);
        let hello = TerminalServerEvent::Hello {
            terminal: guard.handle.clone(),
            viewer_id: viewer_id.clone(),
            writable: effective_writable,
            gap,
            truncated_before_seq,
            chunks,
        };
        let handle = ViewerAttachmentHandle {
            viewer_id,
            terminal_id: terminal_id.to_owned(),
            principal: principal.to_owned(),
            writable: effective_writable,
            events_rx: guard.events_tx.subscribe(),
            revoke_rx,
        };
        Ok((handle, hello))
    }

    pub fn detach_viewer(&self, terminal_id: &str, viewer_id: &str, now_ms: u64) {
        let Ok(entry) = self.get_entry(terminal_id) else {
            return;
        };
        let Ok(mut guard) = entry.lock() else {
            return;
        };
        if guard.viewers.remove(viewer_id).is_some() {
            let fallback = (guard.handle.cols, guard.handle.rows);
            guard.sync_effective_size(fallback, now_ms);
        }
    }

    pub fn write_input(
        &self,
        terminal_id: &str,
        principal: &str,
        data: &str,
        now_ms: u64,
    ) -> Result<usize, TerminalError> {
        if data.len() > DEFAULT_MAX_WRITE_BYTES {
            return Err(TerminalError::InvalidInput(format!(
                "write payload exceeds max {DEFAULT_MAX_WRITE_BYTES} bytes"
            )));
        }
        let entry = self.get_entry(terminal_id)?;
        let driver = {
            let mut guard = entry
                .lock()
                .map_err(|_| TerminalError::Io("terminal entry lock poisoned".to_owned()))?;
            if guard.handle.state != TerminalState::Running {
                return Err(TerminalError::Closed(format!(
                    "terminal `{terminal_id}` is not running"
                )));
            }
            if !guard.has_write_grant(principal) {
                return Err(TerminalError::Forbidden(format!(
                    "principal `{principal}` lacks write grant on terminal `{terminal_id}`"
                )));
            }
            guard.handle.updated_at_ms = now_ms;
            guard.driver.clone()
        };
        if let Some(drv) = driver {
            drv.write_bytes(data.as_bytes())
                .map_err(|err| TerminalError::Io(err.to_string()))
        } else {
            Ok(data.len())
        }
    }

    pub fn resize(
        &self,
        terminal_id: &str,
        viewer_id: Option<&str>,
        principal: &str,
        cols: u16,
        rows: u16,
        now_ms: u64,
    ) -> Result<(u16, u16), TerminalError> {
        let entry = self.get_entry(terminal_id)?;
        let clamped = clamp_dimensions(cols, rows);
        let mut guard = entry
            .lock()
            .map_err(|_| TerminalError::Io("terminal entry lock poisoned".to_owned()))?;
        if guard.handle.state == TerminalState::Closed {
            return Err(TerminalError::Closed(format!("terminal `{terminal_id}` is closed")));
        }
        let writable = guard.has_write_grant(principal);
        if let Some(vid) = viewer_id
            && let Some(viewer) = guard.viewers.get_mut(vid)
        {
            viewer.size.cols = clamped.0;
            viewer.size.rows = clamped.1;
            viewer.size.writable = writable;
            viewer.size.updated_at_ms = now_ms;
        }
        let effective = guard.sync_effective_size(clamped, now_ms);
        self.persist_entry(&guard);
        Ok(effective)
    }

    pub fn grant_write(
        &self,
        terminal_id: &str,
        actor: &str,
        target_principal: &str,
        now_ms: u64,
    ) -> Result<TerminalHandle, TerminalError> {
        let entry = self.get_entry(terminal_id)?;
        let mut guard = entry
            .lock()
            .map_err(|_| TerminalError::Io("terminal entry lock poisoned".to_owned()))?;
        if guard.handle.owner_principal != actor {
            return Err(TerminalError::Forbidden(
                "only terminal owner may modify write grants".to_owned(),
            ));
        }
        guard.handle.write_grants.insert(target_principal.to_owned());
        guard.handle.updated_at_ms = now_ms;
        for viewer in guard.viewers.values_mut() {
            if viewer.principal == target_principal {
                viewer.size.writable = true;
            }
        }
        self.persist_entry(&guard);
        Ok(guard.handle.clone())
    }

    pub fn revoke_viewer(
        &self,
        terminal_id: &str,
        actor: &str,
        target_principal: &str,
        now_ms: u64,
    ) -> Result<TerminalHandle, TerminalError> {
        let entry = self.get_entry(terminal_id)?;
        let handle = {
            let mut guard = entry
                .lock()
                .map_err(|_| TerminalError::Io("terminal entry lock poisoned".to_owned()))?;
            if guard.handle.owner_principal != actor && actor != target_principal {
                return Err(TerminalError::Forbidden(
                    "only terminal owner or self may revoke viewer".to_owned(),
                ));
            }
            guard.handle.write_grants.remove(target_principal);
            guard.handle.updated_at_ms = now_ms;
            let to_drop: Vec<String> = guard
                .viewers
                .iter()
                .filter(|(_, v)| v.principal == target_principal)
                .map(|(id, _)| id.clone())
                .collect();
            for vid in to_drop {
                if let Some(removed) = guard.viewers.remove(&vid) {
                    // Receiver may already be dropped if socket closed concurrently.
                    drop(removed.revoke_tx.send(Some("viewer_revoked".to_owned())));
                }
            }
            self.persist_entry(&guard);
            guard.handle.clone()
        };
        if let Ok(mut tickets) = self.bucket.tickets.lock() {
            for ticket in tickets.values_mut() {
                if ticket.terminal_id == terminal_id && ticket.principal == target_principal {
                    ticket.revoked = true;
                }
            }
        }
        Ok(handle)
    }

    pub fn read_scrollback(
        &self,
        terminal_id: &str,
        after_seq: u64,
        max_bytes: usize,
    ) -> Result<ReadReplayResponse, TerminalError> {
        let entry = self.get_entry(terminal_id)?;
        let guard = entry
            .lock()
            .map_err(|_| TerminalError::Io("terminal entry lock poisoned".to_owned()))?;
        let (chunks, gap, truncated_before_seq, head_seq) = guard.ring.read_after(after_seq, max_bytes);
        Ok(ReadReplayResponse {
            terminal_id: guard.handle.id.clone(),
            chunks,
            next_seq: head_seq,
            gap,
            truncated_before_seq,
            state: guard.handle.state.clone(),
            cols: guard.handle.cols,
            rows: guard.handle.rows,
            pid: guard.handle.pid,
        })
    }

    pub fn get(&self, terminal_id: &str) -> Result<TerminalHandle, TerminalError> {
        let entry = self.get_entry(terminal_id)?;
        let guard = entry
            .lock()
            .map_err(|_| TerminalError::Io("terminal entry lock poisoned".to_owned()))?;
        Ok(guard.handle.clone())
    }

    pub fn list(&self) -> Vec<TerminalHandle> {
        let Ok(entries) = self.bucket.entries.lock() else {
            return Vec::new();
        };
        entries
            .values()
            .filter_map(|e| e.lock().ok().map(|g| g.handle.clone()))
            .collect()
    }

    pub fn active_viewer_count(&self, terminal_id: &str) -> usize {
        self.get_entry(terminal_id)
            .ok()
            .and_then(|e| e.lock().ok().map(|g| g.viewers.len()))
            .unwrap_or(0)
    }

    pub fn close(&self, terminal_id: &str, actor: &str, now_ms: u64) -> Result<TerminalHandle, TerminalError> {
        let entry = self.get_entry(terminal_id)?;
        let (driver, handle) = {
            let mut guard = entry
                .lock()
                .map_err(|_| TerminalError::Io("terminal entry lock poisoned".to_owned()))?;
            if !guard.has_write_grant(actor) {
                return Err(TerminalError::Forbidden(format!(
                    "principal `{actor}` cannot close terminal `{terminal_id}`"
                )));
            }
            guard.handle.state = TerminalState::Closed;
            guard.handle.updated_at_ms = now_ms;
            let drv = guard.driver.take();
            for (_, viewer) in guard.viewers.drain() {
                drop(viewer.revoke_tx.send(Some("terminal_closed".to_owned())));
            }
            guard.emit_event(TerminalServerEvent::State {
                terminal_id: guard.handle.id.clone(),
                state: TerminalState::Closed,
            });
            self.persist_entry(&guard);
            (drv, guard.handle.clone())
        };
        if let Some(drv) = driver {
            // Explicit close always terminates the underlying OS PTY child process.
            drop(drv.terminate());
        }
        Ok(handle)
    }

    pub fn is_pty_alive(&self, terminal_id: &str) -> bool {
        self.get_entry(terminal_id)
            .ok()
            .and_then(|e| e.lock().ok().and_then(|g| g.driver.as_ref().map(|d| d.is_alive())))
            .unwrap_or(false)
    }
}

fn format_command_label(program: &str, args: &[String]) -> String {
    if args.is_empty() {
        program.to_owned()
    } else {
        format!("{program} {}", args.join(" "))
    }
}

fn safe_file_stem(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

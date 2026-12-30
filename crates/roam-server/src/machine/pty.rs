use super::process::kill_process_group_safe;
use super::protocol::{MachineError, MachineLeaseId, PtyId};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::ChildStdin;
use tokio::sync::Mutex as AsyncMutex;

const MAX_PTY_BUFFER_BYTES: usize = 256 * 1024;

struct RetainedPty {
    lease_id: MachineLeaseId,
    pgid: Option<i32>,
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    output: Arc<Mutex<Vec<u8>>>,
    alive: Arc<AtomicBool>,
}

/// Manages retained terminal/PTY sessions owned independently of client socket reconnects.
///
/// Zero `unsafe`: uses `process_group(0)` + safe `kill_process_group` on lease revocation.
#[derive(Clone, Default)]
pub struct PtyManager {
    next_id: Arc<AtomicU64>,
    sessions: Arc<Mutex<HashMap<PtyId, RetainedPty>>>,
}

fn spawn_pty_session(
    lease_id: &MachineLeaseId,
    program: &str,
    args: &[String],
    cwd: &Path,
    env_vars: &BTreeMap<String, String>,
) -> Result<(u32, RetainedPty), MachineError> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .envs(env_vars)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|err| MachineError::Io {
        message: format!("pty spawn `{program}` failed: {err}"),
    })?;
    let pid = child.id().unwrap_or(0);
    let output = Arc::new(Mutex::new(Vec::new()));
    let alive = Arc::new(AtomicBool::new(true));
    if let Some(stdout) = child.stdout.take() {
        spawn_pty_reader(stdout, Arc::clone(&output));
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_pty_reader(stderr, Arc::clone(&output));
    }
    let stdin = Arc::new(AsyncMutex::new(child.stdin.take()));
    let alive_flag = Arc::clone(&alive);
    tokio::spawn(async move {
        let _ = child.wait().await;
        alive_flag.store(false, Ordering::SeqCst);
    });
    let session = RetainedPty {
        lease_id: lease_id.clone(),
        pgid: i32::try_from(pid).ok().filter(|&p| p > 0),
        stdin,
        output,
        alive,
    };
    Ok((pid, session))
}

impl PtyManager {
    pub fn new() -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn open(
        &self,
        lease_id: &MachineLeaseId,
        program: &str,
        args: &[String],
        cwd: &Path,
        env_vars: &BTreeMap<String, String>,
    ) -> Result<(PtyId, u32), MachineError> {
        let (pid, session) = spawn_pty_session(lease_id, program, args, cwd, env_vars)?;
        let pty_id = PtyId(self.next_id.fetch_add(1, Ordering::Relaxed));
        if let Ok(mut map) = self.sessions.lock() {
            map.insert(pty_id, session);
        }
        Ok((pty_id, pid))
    }

    pub async fn write(&self, lease_id: &MachineLeaseId, pty_id: PtyId, data: &str) -> Result<usize, MachineError> {
        let stdin = {
            let map = self.sessions.lock().map_err(|_| MachineError::Io {
                message: "pty lock poisoned".to_owned(),
            })?;
            let session = map.get(&pty_id).ok_or_else(|| MachineError::NotFound {
                message: format!("pty {} not found", pty_id.0),
            })?;
            if &session.lease_id != lease_id {
                return Err(MachineError::InvalidLease {
                    lease_id: lease_id.0.clone(),
                });
            }
            Arc::clone(&session.stdin)
        };
        let mut guard = stdin.lock().await;
        let Some(writer) = guard.as_mut() else {
            return Err(MachineError::Io {
                message: "pty stdin closed".to_owned(),
            });
        };
        writer
            .write_all(data.as_bytes())
            .await
            .map_err(|err| MachineError::Io {
                message: format!("pty write failed: {err}"),
            })?;
        writer.flush().await.map_err(|err| MachineError::Io {
            message: format!("pty flush failed: {err}"),
        })?;
        Ok(data.len())
    }

    pub fn read(&self, lease_id: &MachineLeaseId, pty_id: PtyId) -> Result<(String, bool), MachineError> {
        let map = self.sessions.lock().map_err(|_| MachineError::Io {
            message: "pty lock poisoned".to_owned(),
        })?;
        let session = map.get(&pty_id).ok_or_else(|| MachineError::NotFound {
            message: format!("pty {} not found", pty_id.0),
        })?;
        if &session.lease_id != lease_id {
            return Err(MachineError::InvalidLease {
                lease_id: lease_id.0.clone(),
            });
        }
        let data = session
            .output
            .lock()
            .map_or_else(|_| Vec::new(), |mut buf| std::mem::take(&mut *buf));
        Ok((
            String::from_utf8_lossy(&data).into_owned(),
            session.alive.load(Ordering::SeqCst),
        ))
    }

    pub fn close(&self, lease_id: &MachineLeaseId, pty_id: PtyId) -> Result<bool, MachineError> {
        let mut map = self.sessions.lock().map_err(|_| MachineError::Io {
            message: "pty lock poisoned".to_owned(),
        })?;
        let Some(session) = map.get(&pty_id) else {
            return Ok(false);
        };
        if &session.lease_id != lease_id {
            return Err(MachineError::InvalidLease {
                lease_id: lease_id.0.clone(),
            });
        }
        if let Some(removed) = map.remove(&pty_id) {
            terminate_pty(&removed);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn revoke_lease(&self, lease_id: &MachineLeaseId) -> usize {
        let Ok(mut map) = self.sessions.lock() else {
            return 0;
        };
        let ids: Vec<PtyId> = map
            .iter()
            .filter(|(_, s)| &s.lease_id == lease_id)
            .map(|(id, _)| *id)
            .collect();
        for id in &ids {
            if let Some(removed) = map.remove(id) {
                terminate_pty(&removed);
            }
        }
        ids.len()
    }

    pub fn active_count(&self, lease_id: &MachineLeaseId) -> usize {
        self.sessions
            .lock()
            .ok()
            .map_or(0, |map| map.values().filter(|s| &s.lease_id == lease_id).count())
    }
}

fn terminate_pty(session: &RetainedPty) {
    session.alive.store(false, Ordering::SeqCst);
    if let Some(pg) = session.pgid {
        kill_process_group_safe(pg);
    }
}

fn spawn_pty_reader<R: tokio::io::AsyncRead + Unpin + Send + 'static>(mut reader: R, buf: Arc<Mutex<Vec<u8>>>) {
    tokio::spawn(async move {
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut guard) = buf.lock() {
                        guard.extend_from_slice(&chunk[..n]);
                        if guard.len() > MAX_PTY_BUFFER_BYTES {
                            let excess = guard.len() - MAX_PTY_BUFFER_BYTES;
                            guard.drain(..excess);
                        }
                    }
                }
            }
        }
    });
}

/// Configuration for spawning a real OS PTY via `portable-pty`.
#[derive(Debug, Clone)]
pub struct PortablePtyConfig {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: std::path::PathBuf,
    pub env: BTreeMap<String, String>,
    pub cols: u16,
    pub rows: u16,
}

/// Safe OS PTY wrapper backed by `portable-pty` under `unsafe_code = "forbid"`.
pub struct PortablePtyDriver {
    pid: Option<u32>,
    master: Mutex<Box<dyn portable_pty::MasterPty + Send>>,
    writer: Mutex<Box<dyn std::io::Write + Send>>,
    killer: Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
    alive: Arc<AtomicBool>,
    exit_code: Arc<Mutex<Option<i32>>>,
}

fn spawn_portable_reader_thread<FOut>(
    mut reader: Box<dyn std::io::Read + Send>,
    alive: Arc<AtomicBool>,
    on_output: FOut,
) -> Result<(), MachineError>
where
    FOut: Fn(&[u8]) + Send + 'static,
{
    std::thread::Builder::new()
        .name("roam-pty-reader".to_owned())
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match std::io::Read::read(&mut reader, &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => on_output(&buf[..n]),
                }
            }
            alive.store(false, Ordering::SeqCst);
        })
        .map(|_| ())
        .map_err(|err| MachineError::Io {
            message: format!("spawn pty reader thread failed: {err}"),
        })
}

fn spawn_portable_waiter_thread<FExit>(
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
    alive: Arc<AtomicBool>,
    exit_code: Arc<Mutex<Option<i32>>>,
    on_exit: FExit,
) -> Result<(), MachineError>
where
    FExit: Fn(i32) + Send + 'static,
{
    std::thread::Builder::new()
        .name("roam-pty-waiter".to_owned())
        .spawn(move || {
            let code = match child.wait() {
                Ok(status) => i32::try_from(status.exit_code()).unwrap_or(1),
                Err(_) => -1,
            };
            if let Ok(mut guard) = exit_code.lock() {
                *guard = Some(code);
            }
            alive.store(false, Ordering::SeqCst);
            on_exit(code);
        })
        .map(|_| ())
        .map_err(|err| MachineError::Io {
            message: format!("spawn pty waiter thread failed: {err}"),
        })
}

fn build_portable_command(cfg: &PortablePtyConfig) -> portable_pty::CommandBuilder {
    let mut cmd = portable_pty::CommandBuilder::new(&cfg.program);
    cmd.args(&cfg.args);
    cmd.cwd(&cfg.cwd);
    for (k, v) in &cfg.env {
        cmd.env(k, v);
    }
    cmd
}

impl PortablePtyDriver {
    pub fn spawn<FOut, FExit>(cfg: &PortablePtyConfig, on_output: FOut, on_exit: FExit) -> Result<Self, MachineError>
    where
        FOut: Fn(&[u8]) + Send + 'static,
        FExit: Fn(i32) + Send + 'static,
    {
        let size = portable_pty::PtySize {
            rows: cfg.rows.max(1),
            cols: cfg.cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = portable_pty::native_pty_system()
            .openpty(size)
            .map_err(|err| MachineError::Io {
                message: format!("openpty failed: {err}"),
            })?;
        let child = pair
            .slave
            .spawn_command(build_portable_command(cfg))
            .map_err(|err| MachineError::Io {
                message: format!("pty spawn `{}` failed: {err}", cfg.program),
            })?;
        drop(pair.slave);

        let pid = child.process_id();
        let killer = child.clone_killer();
        let reader = pair.master.try_clone_reader().map_err(|err| MachineError::Io {
            message: format!("pty clone reader failed: {err}"),
        })?;
        let writer = pair.master.take_writer().map_err(|err| MachineError::Io {
            message: format!("pty take writer failed: {err}"),
        })?;

        let alive = Arc::new(AtomicBool::new(true));
        let exit_code = Arc::new(Mutex::new(None));
        spawn_portable_reader_thread(reader, Arc::clone(&alive), on_output)?;
        spawn_portable_waiter_thread(child, Arc::clone(&alive), Arc::clone(&exit_code), on_exit)?;

        Ok(Self {
            pid,
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            killer: Mutex::new(killer),
            alive,
            exit_code,
        })
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code.lock().ok().and_then(|g| *g)
    }

    pub fn write_bytes(&self, data: &[u8]) -> Result<usize, MachineError> {
        let mut writer = self.writer.lock().map_err(|_| MachineError::Io {
            message: "pty writer lock poisoned".to_owned(),
        })?;
        std::io::Write::write_all(&mut *writer, data).map_err(|err| MachineError::Io {
            message: format!("pty write failed: {err}"),
        })?;
        let _ = std::io::Write::flush(&mut *writer);
        Ok(data.len())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), MachineError> {
        let master = self.master.lock().map_err(|_| MachineError::Io {
            message: "pty master lock poisoned".to_owned(),
        })?;
        master
            .resize(portable_pty::PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| MachineError::Io {
                message: format!("pty resize failed: {err}"),
            })
    }

    pub fn terminate(&self) -> Result<(), MachineError> {
        self.alive.store(false, Ordering::SeqCst);
        if let Ok(mut killer) = self.killer.lock() {
            let _ = killer.kill();
        }
        if let Some(pid) = self.pid
            && let Ok(pg) = i32::try_from(pid)
            && pg > 0
        {
            kill_process_group_safe(pg);
        }
        Ok(())
    }
}

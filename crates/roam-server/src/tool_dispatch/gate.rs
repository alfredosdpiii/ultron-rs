//! Live `Work` grant + `MachineRule` + `ProtectedPaths` authorization gate shared by
//! coding tools (`read`, `write`, `edit`, `bash`) and Python RLM file operations.

use roam_core::access::Audience;
use roam_core::machine::{MachineRule, ProtectedPaths};
use roam_core::ports::machine::MachineAccess;
use sandbox::settings::Mode as SandboxMode;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use tokio::sync::watch;

/// Logical coding-tool operation checked against `Work` grants and `MachineRule`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkGateOperation {
    Read,
    Write,
    Edit,
    Bash,
}

impl WorkGateOperation {
    pub const fn tool_name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Edit => "edit",
            Self::Bash => "bash",
        }
    }

    pub const fn requires_write_or_exec(self) -> bool {
        matches!(self, Self::Write | Self::Edit | Self::Bash)
    }
}

/// Structured error returned by the live `Work` gate and coding-tool executors.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ToolDispatchError {
    WorkGrantMissing {
        session_id: String,
    },
    WorkGrantRevoked {
        session_id: String,
        grant_id: String,
    },
    MachineAccessDenied {
        tool: String,
        message: String,
    },
    ToolDisabled {
        session_id: String,
        tool: String,
    },
    ProtectedPath {
        path: String,
    },
    OutsideWorkRoot {
        path: String,
    },
    InvalidRequest {
        message: String,
    },
    NotFound {
        path: String,
    },
    BinaryFile {
        path: String,
    },
    StaleEdit {
        path: String,
        message: String,
        expected_sha256: Option<String>,
        actual_sha256: String,
    },
    PatchMismatch {
        path: String,
        message: String,
        occurrences: usize,
    },
    Cancelled {
        message: String,
    },
    TimedOut {
        timeout_ms: u64,
    },
    SandboxUnavailable {
        message: String,
    },
    Io {
        message: String,
    },
}

impl ToolDispatchError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::WorkGrantMissing { .. } => "work_grant_missing",
            Self::WorkGrantRevoked { .. } => "work_grant_revoked",
            Self::MachineAccessDenied { .. } => "machine_access_denied",
            Self::ToolDisabled { .. } => "tool_disabled",
            Self::ProtectedPath { .. } => "protected_path",
            Self::OutsideWorkRoot { .. } => "outside_work_root",
            Self::InvalidRequest { .. } => "invalid_request",
            Self::NotFound { .. } => "not_found",
            Self::BinaryFile { .. } => "binary_file",
            Self::StaleEdit { .. } => "stale_edit",
            Self::PatchMismatch { .. } => "patch_mismatch",
            Self::Cancelled { .. } => "cancelled",
            Self::TimedOut { .. } => "timed_out",
            Self::SandboxUnavailable { .. } => "sandbox_unavailable",
            Self::Io { .. } => "io_error",
        }
    }

    pub const fn http_status(&self) -> u16 {
        match self {
            Self::WorkGrantMissing { .. }
            | Self::WorkGrantRevoked { .. }
            | Self::MachineAccessDenied { .. }
            | Self::ToolDisabled { .. }
            | Self::ProtectedPath { .. }
            | Self::OutsideWorkRoot { .. } => 403,
            Self::InvalidRequest { .. } | Self::BinaryFile { .. } => 400,
            Self::NotFound { .. } => 404,
            Self::StaleEdit { .. } | Self::PatchMismatch { .. } => 409,
            Self::Cancelled { .. } => 499,
            Self::TimedOut { .. } => 504,
            Self::SandboxUnavailable { .. } => 503,
            Self::Io { .. } => 500,
        }
    }
}

impl fmt::Display for ToolDispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WorkGrantMissing { session_id } => {
                write!(f, "no active work grant for session `{session_id}`")
            }
            Self::WorkGrantRevoked { session_id, grant_id } => {
                write!(f, "work grant `{grant_id}` for session `{session_id}` is revoked")
            }
            Self::MachineAccessDenied { tool, message } => {
                write!(f, "machine access denied for `{tool}`: {message}")
            }
            Self::ToolDisabled { session_id, tool } => {
                write!(f, "tool `{tool}` is disabled for session `{session_id}`")
            }
            Self::ProtectedPath { path } => {
                write!(f, "path `{path}` is protected and cannot be accessed")
            }
            Self::OutsideWorkRoot { path } => {
                write!(f, "path `{path}` escapes the granted work folder")
            }
            Self::InvalidRequest { message } | Self::SandboxUnavailable { message } | Self::Io { message } => {
                f.write_str(message)
            }
            Self::NotFound { path } => write!(f, "file or directory not found: `{path}`"),
            Self::BinaryFile { path } => write!(f, "cannot edit binary file `{path}`"),
            Self::StaleEdit { path, message, .. } => write!(f, "stale edit on `{path}`: {message}"),
            Self::PatchMismatch { path, message, .. } => write!(f, "patch mismatch on `{path}`: {message}"),
            Self::Cancelled { message } => write!(f, "cancelled: {message}"),
            Self::TimedOut { timeout_ms } => write!(f, "command timed out after {timeout_ms} ms"),
        }
    }
}

impl std::error::Error for ToolDispatchError {}

/// Live `Work` grant binding a session to one machine work folder and capability ticks.
#[derive(Clone, Debug)]
pub struct ToolWorkGrant {
    pub grant_id: String,
    pub session_id: String,
    pub machine_id: String,
    pub work_root: PathBuf,
    pub audience: Audience,
    pub ticks: Vec<String>,
    pub active: bool,
    pub protected_paths: ProtectedPaths,
    pub disabled_tools: HashSet<String>,
    pub sandbox_mode: SandboxMode,
}

impl ToolWorkGrant {
    pub fn writable(
        grant_id: impl Into<String>,
        session_id: impl Into<String>,
        machine_id: impl Into<String>,
        work_root: PathBuf,
    ) -> Self {
        let protected_paths = default_protected_paths(&work_root);
        Self {
            grant_id: grant_id.into(),
            session_id: session_id.into(),
            machine_id: machine_id.into(),
            work_root,
            audience: Audience::Agents,
            ticks: vec!["work".to_owned()],
            active: true,
            protected_paths,
            disabled_tools: HashSet::new(),
            sandbox_mode: SandboxMode::Auto,
        }
    }

    pub fn read_only(
        grant_id: impl Into<String>,
        session_id: impl Into<String>,
        machine_id: impl Into<String>,
        work_root: PathBuf,
    ) -> Self {
        let protected_paths = default_protected_paths(&work_root);
        Self {
            grant_id: grant_id.into(),
            session_id: session_id.into(),
            machine_id: machine_id.into(),
            work_root,
            audience: Audience::People,
            ticks: vec!["read".to_owned()],
            active: true,
            protected_paths,
            disabled_tools: HashSet::new(),
            sandbox_mode: SandboxMode::Auto,
        }
    }

    pub fn with_protected_paths(mut self, protected_paths: ProtectedPaths) -> Self {
        self.protected_paths = protected_paths;
        self
    }

    pub fn with_sandbox_mode(mut self, sandbox_mode: SandboxMode) -> Self {
        self.sandbox_mode = sandbox_mode;
        self
    }
}

/// Verified target returned by [`ToolWorkGate::authorize_and_resolve`].
#[derive(Clone, Debug)]
pub struct AuthorizedWorkTarget {
    pub grant_id: String,
    pub session_id: String,
    pub machine_id: String,
    pub work_root: PathBuf,
    pub resolved_path: PathBuf,
    pub access: MachineAccess,
    pub protected_paths: ProtectedPaths,
    pub sandbox_mode: SandboxMode,
}

struct GrantEntry {
    grant: ToolWorkGrant,
    revoke_tx: watch::Sender<bool>,
}

/// Thread-safe registry of live `Work` grants re-checked on every tool and RLM file call.
#[derive(Clone, Default)]
pub struct ToolWorkGate {
    entries: Arc<RwLock<HashMap<String, GrantEntry>>>,
}

impl ToolWorkGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn grant(&self, grant: ToolWorkGrant) {
        let (revoke_tx, _) = watch::channel(!grant.active);
        let session_id = grant.session_id.clone();
        if let Ok(mut map) = self.entries.write()
            && let Some(prev) = map.insert(session_id, GrantEntry { grant, revoke_tx })
        {
            prev.revoke_tx.send_replace(true);
        }
    }

    pub fn revoke(&self, session_id: &str) -> bool {
        if let Ok(mut map) = self.entries.write()
            && let Some(entry) = map.get_mut(session_id)
        {
            entry.grant.active = false;
            entry.revoke_tx.send_replace(true);
            return true;
        }
        false
    }

    pub fn revoke_grant_id(&self, grant_id: &str) -> bool {
        let mut revoked_any = false;
        if let Ok(mut map) = self.entries.write() {
            for entry in map.values_mut() {
                if entry.grant.grant_id == grant_id {
                    entry.grant.active = false;
                    entry.revoke_tx.send_replace(true);
                    revoked_any = true;
                }
            }
        }
        revoked_any
    }

    pub fn update_ticks(&self, session_id: &str, ticks: Vec<String>) -> bool {
        if let Ok(mut map) = self.entries.write()
            && let Some(entry) = map.get_mut(session_id)
        {
            entry.grant.ticks = ticks;
            return true;
        }
        false
    }

    pub fn set_tool_disabled(&self, session_id: &str, tool: &str, disabled: bool) -> bool {
        if let Ok(mut map) = self.entries.write()
            && let Some(entry) = map.get_mut(session_id)
        {
            if disabled {
                entry.grant.disabled_tools.insert(tool.to_owned());
            } else {
                entry.grant.disabled_tools.remove(tool);
            }
            return true;
        }
        false
    }

    pub fn set_sandbox_mode(&self, session_id: &str, mode: SandboxMode) -> bool {
        if let Ok(mut map) = self.entries.write()
            && let Some(entry) = map.get_mut(session_id)
        {
            entry.grant.sandbox_mode = mode;
            return true;
        }
        false
    }

    pub fn is_active(&self, session_id: &str) -> bool {
        self.entries
            .read()
            .ok()
            .and_then(|map| map.get(session_id).map(|e| e.grant.active))
            .unwrap_or(false)
    }

    pub fn subscribe_revocation(&self, session_id: &str) -> Option<watch::Receiver<bool>> {
        self.entries
            .read()
            .ok()
            .and_then(|map| map.get(session_id).map(|e| e.revoke_tx.subscribe()))
    }

    pub fn recheck_active(
        &self,
        session_id: &str,
        op: WorkGateOperation,
        expected_grant_id: Option<&str>,
    ) -> Result<(), ToolDispatchError> {
        let guard = self.entries.read().map_err(|_| ToolDispatchError::Io {
            message: "work grant registry lock poisoned".to_owned(),
        })?;
        let Some(entry) = guard.get(session_id) else {
            return Err(ToolDispatchError::WorkGrantMissing {
                session_id: session_id.to_owned(),
            });
        };
        let grant = &entry.grant;
        if !grant.active {
            return Err(ToolDispatchError::WorkGrantRevoked {
                session_id: session_id.to_owned(),
                grant_id: grant.grant_id.clone(),
            });
        }
        if let Some(expected) = expected_grant_id
            && !expected.is_empty()
            && grant.grant_id != expected
        {
            return Err(ToolDispatchError::WorkGrantRevoked {
                session_id: session_id.to_owned(),
                grant_id: expected.to_owned(),
            });
        }
        if grant.disabled_tools.contains(op.tool_name()) {
            return Err(ToolDispatchError::ToolDisabled {
                session_id: session_id.to_owned(),
                tool: op.tool_name().to_owned(),
            });
        }
        authorize_machine_rule(grant, op)?;
        Ok(())
    }

    pub fn authorize_and_resolve(
        &self,
        session_id: &str,
        op: WorkGateOperation,
        raw_path: Option<&str>,
        expected_grant_id: Option<&str>,
    ) -> Result<AuthorizedWorkTarget, ToolDispatchError> {
        let grant = {
            let guard = self.entries.read().map_err(|_| ToolDispatchError::Io {
                message: "work grant registry lock poisoned".to_owned(),
            })?;
            let Some(entry) = guard.get(session_id) else {
                return Err(ToolDispatchError::WorkGrantMissing {
                    session_id: session_id.to_owned(),
                });
            };
            entry.grant.clone()
        };

        if !grant.active {
            return Err(ToolDispatchError::WorkGrantRevoked {
                session_id: session_id.to_owned(),
                grant_id: grant.grant_id,
            });
        }
        if let Some(expected) = expected_grant_id
            && !expected.is_empty()
            && grant.grant_id != expected
        {
            return Err(ToolDispatchError::WorkGrantRevoked {
                session_id: session_id.to_owned(),
                grant_id: expected.to_owned(),
            });
        }
        if grant.disabled_tools.contains(op.tool_name()) {
            return Err(ToolDispatchError::ToolDisabled {
                session_id: session_id.to_owned(),
                tool: op.tool_name().to_owned(),
            });
        }

        let access = authorize_machine_rule(&grant, op)?;

        let canonical_root = std::fs::canonicalize(&grant.work_root).unwrap_or_else(|_| grant.work_root.clone());
        if grant.protected_paths.is_protected(&canonical_root) {
            return Err(ToolDispatchError::ProtectedPath {
                path: canonical_root.to_string_lossy().into_owned(),
            });
        }

        let resolved_path = match raw_path {
            Some(p) if !p.is_empty() => resolve_confined_work_path(&canonical_root, &grant.protected_paths, p)?,
            _ => canonical_root.clone(),
        };

        Ok(AuthorizedWorkTarget {
            grant_id: grant.grant_id,
            session_id: grant.session_id,
            machine_id: grant.machine_id,
            work_root: canonical_root,
            resolved_path,
            access,
            protected_paths: grant.protected_paths,
            sandbox_mode: grant.sandbox_mode,
        })
    }
}

fn default_protected_paths(work_root: &Path) -> ProtectedPaths {
    ProtectedPaths::new(
        work_root.join(".roam-protected-data"),
        work_root.join(".roam-protected-state"),
    )
}

fn authorize_machine_rule(grant: &ToolWorkGrant, op: WorkGateOperation) -> Result<MachineAccess, ToolDispatchError> {
    let tick_refs: Vec<&str> = grant.ticks.iter().map(String::as_str).collect();
    let res = if op.requires_write_or_exec() {
        MachineRule::authorize_exec(grant.audience, Some(&tick_refs))
    } else {
        MachineRule::authorize_read(grant.audience, Some(&tick_refs))
    };
    res.map_err(|err| ToolDispatchError::MachineAccessDenied {
        tool: op.tool_name().to_owned(),
        message: err.to_string(),
    })
}

/// Resolves `raw` strictly inside `canonical_root`, rejecting `..` traversal, external absolute
/// paths, symlink escapes outside `canonical_root`, and any `ProtectedPaths` hit.
pub fn resolve_confined_work_path(
    canonical_root: &Path,
    protected: &ProtectedPaths,
    raw: &str,
) -> Result<PathBuf, ToolDispatchError> {
    if raw.contains('\0') {
        return Err(ToolDispatchError::InvalidRequest {
            message: "path must not contain NUL bytes".to_owned(),
        });
    }
    let requested = Path::new(raw);
    let candidate = if requested.is_absolute() {
        let normalized = normalize_lexical(requested);
        if protected.is_protected(&normalized) {
            return Err(ToolDispatchError::ProtectedPath { path: raw.to_owned() });
        }
        if !normalized.starts_with(canonical_root) {
            return Err(ToolDispatchError::OutsideWorkRoot { path: raw.to_owned() });
        }
        normalized
    } else {
        let mut joined = canonical_root.to_path_buf();
        for comp in requested.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => joined.push(seg),
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(ToolDispatchError::OutsideWorkRoot { path: raw.to_owned() });
                }
            }
        }
        joined
    };

    if protected.is_protected(&candidate) {
        return Err(ToolDispatchError::ProtectedPath { path: raw.to_owned() });
    }

    let resolved = canonicalize_deepest_ancestor(&candidate);
    if protected.is_protected(&resolved) {
        return Err(ToolDispatchError::ProtectedPath { path: raw.to_owned() });
    }
    if !resolved.starts_with(canonical_root) {
        return Err(ToolDispatchError::OutsideWorkRoot { path: raw.to_owned() });
    }
    Ok(resolved)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonicalize_deepest_ancestor(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut full = canon_parent;
            for seg in tail.into_iter().rev() {
                full.push(seg);
            }
            return full;
        }
        cur = parent;
    }
    path.to_path_buf()
}

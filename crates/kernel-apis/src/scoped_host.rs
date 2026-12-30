//! Scoped host adapter for Ultron's persistent Python RLM kernel.
//!
//! Wraps any [`kernel::HostHandler`] (and optional [`host::Guard`]) to enforce:
//! - Live `(session_id, epoch)` fencing on every callback from Python.
//! - Mid-execution cancellation fencing with zero post-cancel side effects.
//! - Capability gating across file, command, model, child, tool, and output handle callbacks.
//! - Receiver-scoped output handles keyed strictly by `(session_id, epoch, handle_id)`.
//! - Strict environment scrubbing so host credentials and provider secrets never enter Python.

use host::Guard;
use kernel::{HostHandler, Signal, kernel_environment};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

const SAFE_ENV_ALLOWLIST: &[&str] = &[
    "HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LOGNAME",
    "PATH",
    "PYTHONDONTWRITEBYTECODE",
    "PYTHONUNBUFFERED",
    "PYTHONUTF8",
    "TERM",
    "TMPDIR",
    "TZ",
    "USER",
];

const EXTRA_BLOCKED_PREFIXES: &[&str] = &[
    "ANTHROPIC_",
    "AWS_",
    "AZURE_",
    "CLOUDFLARE_",
    "GEMINI_",
    "GH_",
    "GITHUB_",
    "GOOGLE_",
    "HUGGING_FACE_",
    "HF_",
    "OPENAI_",
    "OPENROUTER_",
    "PI_SESSION_WORKER_",
    "ROAM_",
    "STRIPE_",
    "ULTRON_SESSION_WORKER_",
    "XAI_",
];

const EXTRA_BLOCKED_SUBSTRINGS: &[&str] = &[
    "APIKEY",
    "API_KEY",
    "ACCESSKEY",
    "ACCESS_KEY",
    "AUTH",
    "BEARER",
    "COOKIE",
    "CREDENTIAL",
    "PASSWD",
    "PASSWORD",
    "PRIVATEKEY",
    "PRIVATE_KEY",
    "SECRET",
    "SESSIONKEY",
    "SESSION_KEY",
    "TOKEN",
    "WEBHOOK",
];

/// Coarse capability category for every host callback originating from Python.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopedCapability {
    Command,
    FileRead,
    FileWrite,
    Model,
    Child,
    Tool,
    OutputHandle,
    Other,
}

impl ScopedCapability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::FileRead => "file_read",
            Self::FileWrite => "file_write",
            Self::Model => "model",
            Self::Child => "child",
            Self::Tool => "tool",
            Self::OutputHandle => "output_handle",
            Self::Other => "other",
        }
    }
}

const CALLBACK_RULES: &[(&[&str], &[&str], ScopedCapability)] = &[
    (&["bash", "command"], &["shell.", "command."], ScopedCapability::Command),
    (
        &[
            "write",
            "edit",
            "files.before_write",
            "files.write",
            "files.edit",
            "files.delete",
        ],
        &["file.write"],
        ScopedCapability::FileWrite,
    ),
    (
        &[
            "read",
            "files.after_read",
            "files.read",
            "files.list",
            "files.stat",
            "rlm.view_image",
        ],
        &["file.read"],
        ScopedCapability::FileRead,
    ),
    (
        &["infer", "rlm.infer", "rlm.map", "rlm.find_models"],
        &["model."],
        ScopedCapability::Model,
    ),
    (
        &["spawn", "rlm.spawn", "rlm.collect", "rlm.ask"],
        &["child.", "swarm.", "agents."],
        ScopedCapability::Child,
    ),
    (&[], &["tool.", "tools.", "mcp."], ScopedCapability::Tool),
    (&[], &["output."], ScopedCapability::OutputHandle),
];

/// Classifies a Python host callback `kind` into its [`ScopedCapability`].
pub fn classify_callback(kind: &str) -> ScopedCapability {
    let lower = kind.trim().to_ascii_lowercase();
    for &(exact, prefixes, cap) in CALLBACK_RULES {
        if exact.contains(&lower.as_str()) || prefixes.iter().any(|p| lower.starts_with(p)) {
            return cap;
        }
    }
    ScopedCapability::Other
}

/// Authorized session and epoch identity attached to one isolated Python kernel.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeIdentity {
    pub session_id: String,
    pub epoch: u64,
}

impl ScopeIdentity {
    pub fn new(session_id: impl Into<String>, epoch: u64) -> Self {
        Self {
            session_id: session_id.into(),
            epoch,
        }
    }
}

/// Live capability & fencing gate consulted before every host callback from Python.
pub trait CapabilityGate: Send + Sync {
    /// Checks whether `(session_id, epoch)` is still the active, unrevoked, uncancelled scope.
    fn check_scope(&self, scope: &ScopeIdentity) -> Result<(), String>;

    /// Checks whether `scope` is currently authorized to invoke `capability` / `kind`.
    fn authorize(
        &self,
        scope: &ScopeIdentity,
        capability: ScopedCapability,
        kind: &str,
        payload: &Map<String, Value>,
    ) -> Result<(), String>;
}

/// A receiver-scoped spilled output handle owned strictly by `(session_id, epoch)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputHandleEntry {
    pub handle_id: String,
    pub session_id: String,
    pub epoch: u64,
    pub content: String,
    pub byte_len: usize,
    pub created_at_ms: u64,
}

/// Thread-safe registry of output handles keyed by `(session_id, epoch, handle_id)`.
#[derive(Debug, Default)]
pub struct OutputHandleRegistry {
    next_id: AtomicU64,
    entries: RwLock<HashMap<(String, u64, String), OutputHandleEntry>>,
}

impl OutputHandleRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn create(&self, session_id: &str, epoch: u64, content: String) -> OutputHandleEntry {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let handle_id = format!("out_{seq}");
        let byte_len = content.len();
        let entry = OutputHandleEntry {
            handle_id: handle_id.clone(),
            session_id: session_id.to_owned(),
            epoch,
            content,
            byte_len,
            created_at_ms: now_ms(),
        };
        let mut guard = self.entries.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert((session_id.to_owned(), epoch, handle_id), entry.clone());
        entry
    }

    pub fn resolve(&self, session_id: &str, epoch: u64, handle_id: &str) -> Result<OutputHandleEntry, String> {
        let guard = self.entries.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&(session_id.to_owned(), epoch, handle_id.to_owned()))
            .cloned()
            .ok_or_else(|| format!("output_handle_denied: handle `{handle_id}` is not accessible in this scope"))
    }

    pub fn list_for_scope(&self, session_id: &str, epoch: u64) -> Vec<OutputHandleEntry> {
        let guard = self.entries.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut items: Vec<OutputHandleEntry> = guard
            .iter()
            .filter(|((sid, ep, _), _)| sid == session_id && *ep == epoch)
            .map(|(_, entry)| entry.clone())
            .collect();
        items.sort_by(|a, b| a.handle_id.cmp(&b.handle_id));
        items
    }

    pub fn revoke_scope(&self, session_id: &str, epoch: u64) -> usize {
        let mut guard = self.entries.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.len();
        guard.retain(|(sid, ep, _), _| !(sid == session_id && *ep == epoch));
        before.saturating_sub(guard.len())
    }

    pub fn len(&self) -> usize {
        self.entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Returns `true` if `key` looks like a secret, credential, or control variable that must never enter Python.
pub fn is_blocked_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    EXTRA_BLOCKED_PREFIXES.iter().any(|prefix| upper.starts_with(prefix))
        || EXTRA_BLOCKED_SUBSTRINGS.iter().any(|word| upper.contains(word))
}

/// Filters host environment variables down to a strict allowlist after applying [`kernel::kernel_environment`],
/// ensuring no host secrets, provider API keys, or session-worker tokens leak into Python globals.
pub fn scrub_kernel_environment<K, V>(
    source: impl IntoIterator<Item = (K, V)>,
    extra_allow: &[&str],
) -> Vec<(String, String)>
where
    K: Into<String>,
    V: Into<String>,
{
    let allow: HashSet<&str> = SAFE_ENV_ALLOWLIST
        .iter()
        .copied()
        .chain(extra_allow.iter().copied())
        .collect();
    let pairs: Vec<(String, String)> = source.into_iter().map(|(k, v)| (k.into(), v.into())).collect();
    kernel_environment(pairs)
        .into_iter()
        .filter(|(k, _)| allow.contains(k.as_str()) && !is_blocked_env_key(k))
        .collect()
}

/// Wraps a [`HostHandler`] with live `(session_id, epoch)` fencing, capability gating,
/// optional [`host::Guard`] checks, and receiver-scoped output handles.
pub struct ScopedHostHandler {
    scope: ScopeIdentity,
    gate: Arc<dyn CapabilityGate>,
    inner: Arc<dyn HostHandler>,
    guard: Option<Arc<dyn Guard>>,
    handles: Arc<OutputHandleRegistry>,
    cancelled: Arc<AtomicBool>,
    allowed_callbacks: AtomicU64,
    denied_callbacks: AtomicU64,
}

impl ScopedHostHandler {
    pub fn new(
        scope: ScopeIdentity,
        gate: Arc<dyn CapabilityGate>,
        inner: Arc<dyn HostHandler>,
        handles: Arc<OutputHandleRegistry>,
        cancelled: Arc<AtomicBool>,
    ) -> Self {
        Self {
            scope,
            gate,
            inner,
            guard: None,
            handles,
            cancelled,
            allowed_callbacks: AtomicU64::new(0),
            denied_callbacks: AtomicU64::new(0),
        }
    }

    pub fn with_guard(mut self, guard: Arc<dyn Guard>) -> Self {
        self.guard = Some(guard);
        self
    }

    pub fn scope(&self) -> &ScopeIdentity {
        &self.scope
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn allowed_callbacks(&self) -> u64 {
        self.allowed_callbacks.load(Ordering::Relaxed)
    }

    pub fn denied_callbacks(&self) -> u64 {
        self.denied_callbacks.load(Ordering::Relaxed)
    }

    fn handle_output_op(&self, kind: &str, payload: &Map<String, Value>) -> Result<Value, String> {
        match kind {
            "output.create" => {
                let content = payload
                    .get("content")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "output.create requires string `content`".to_owned())?;
                let entry = self
                    .handles
                    .create(&self.scope.session_id, self.scope.epoch, content.to_owned());
                Ok(json!({
                    "handleId": entry.handle_id,
                    "byteLen": entry.byte_len,
                    "sessionId": entry.session_id,
                    "epoch": entry.epoch,
                }))
            }
            "output.read" | "output.resolve" => {
                let handle_id = payload
                    .get("handleId")
                    .or_else(|| payload.get("handle_id"))
                    .or_else(|| payload.get("id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "output.read requires string `handleId`".to_owned())?;
                let entry = self
                    .handles
                    .resolve(&self.scope.session_id, self.scope.epoch, handle_id)?;
                Ok(json!({
                    "handleId": entry.handle_id,
                    "content": entry.content,
                    "byteLen": entry.byte_len,
                    "sessionId": entry.session_id,
                    "epoch": entry.epoch,
                }))
            }
            "output.list" => {
                let items: Vec<Value> = self
                    .handles
                    .list_for_scope(&self.scope.session_id, self.scope.epoch)
                    .into_iter()
                    .map(|e| {
                        json!({
                            "handleId": e.handle_id,
                            "byteLen": e.byte_len,
                            "createdAtMs": e.created_at_ms,
                        })
                    })
                    .collect();
                Ok(json!({ "handles": items }))
            }
            _ => Err(format!("unknown output handle operation `{kind}`")),
        }
    }

    fn apply_host_guard(&self, capability: ScopedCapability, payload: &Map<String, Value>) -> Result<(), String> {
        let Some(guard) = self.guard.as_ref() else {
            return Ok(());
        };
        match capability {
            ScopedCapability::Command => {
                if let Some(cmd) = payload.get("command").and_then(Value::as_str)
                    && let Some(reason) = guard.before_shell(&self.scope.session_id, cmd)
                {
                    return Err(format!("rlm_guard_denied: command blocked: {reason}"));
                }
            }
            ScopedCapability::FileWrite => {
                if let Some(path) = payload.get("path").and_then(Value::as_str) {
                    let content = payload.get("content").and_then(Value::as_str).unwrap_or("");
                    let verdict = guard.before_write(&self.scope.session_id, path, content);
                    if verdict.get("blocked").and_then(Value::as_bool) == Some(true) {
                        let reason = verdict
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("write guard blocked operation");
                        return Err(format!("rlm_guard_denied: {reason}"));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl ScopedHostHandler {
    fn check_not_cancelled(&self, signal: &Signal) -> Result<(), String> {
        if self.is_cancelled() || signal.is_aborted() {
            return Err("rlm_cancelled: post-cancel host callback refused".to_owned());
        }
        Ok(())
    }

    fn dispatch_checked(&self, kind: &str, payload: Map<String, Value>, signal: &Signal) -> Result<Value, String> {
        self.check_not_cancelled(signal)?;
        self.gate
            .check_scope(&self.scope)
            .map_err(|err| format!("rlm_epoch_fenced: {err}"))?;
        let capability = classify_callback(kind);
        self.gate
            .authorize(&self.scope, capability, kind, &payload)
            .map_err(|err| format!("rlm_capability_denied: {err}"))?;
        self.apply_host_guard(capability, &payload)?;
        self.check_not_cancelled(signal)?;
        if capability == ScopedCapability::OutputHandle {
            self.handle_output_op(kind, &payload)
        } else {
            self.inner.handle(kind, payload, signal)
        }
    }
}

impl HostHandler for ScopedHostHandler {
    fn handle(&self, kind: &str, payload: Map<String, Value>, signal: &Signal) -> Result<Value, String> {
        match self.dispatch_checked(kind, payload, signal) {
            Ok(val) => {
                self.allowed_callbacks.fetch_add(1, Ordering::Relaxed);
                Ok(val)
            }
            Err(err) => {
                self.denied_callbacks.fetch_add(1, Ordering::Relaxed);
                Err(err)
            }
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

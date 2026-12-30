pub mod resolver;
pub mod store;

use crate::local::LocalAnswer;
use crate::sources::resolver::{ResolveError, check_remote_version, resolve_source_into_staging};
use crate::sources::store::{SourceLedgerStore, SourceLockMap, SourceStoreError, hash_directory, now_ms};
use roam_core::ROAM_API_VERSION;
use roam_core::source::{
    CandidatePlugin, DevicePluginPolicy, PluginDiscoveryEntry, SelectedPluginReport, SelectionReport, SelectionVerdict,
    SourceKey, SourceKind, SourceLedgerSnapshot, SourceRecord, SourceState, SwitchRefusal, evaluate_selection,
    parse_source_spec, redact_auth_in_url, redact_source_kind,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceManagerError {
    Spec(String),
    PolicyRefused(String),
    NotFound(String),
    SwitchRefused(SwitchRefusal),
    Resolve(ResolveError),
    Store(SourceStoreError),
}

impl SourceManagerError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Spec(_) => "invalid_spec",
            Self::PolicyRefused(_) => "policy_refused",
            Self::NotFound(_) => "source_not_found",
            Self::SwitchRefused(_) => "switch_refused",
            Self::Resolve(ResolveError::Store(SourceStoreError::PathEscape(_))) => "path_escape",
            Self::Resolve(ResolveError::BadManifest(_)) => "bad_manifest",
            Self::Resolve(ResolveError::PinnedRevMismatch { .. }) => "pinned_rev_mismatch",
            Self::Resolve(_) => "resolve_failed",
            Self::Store(SourceStoreError::PathEscape(_)) => "path_escape",
            Self::Store(_) => "store_error",
        }
    }
}

impl fmt::Display for SourceManagerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spec(msg) => write!(f, "{msg}"),
            Self::PolicyRefused(msg) => write!(f, "policy refused: {msg}"),
            Self::NotFound(msg) => write!(f, "source not found: {msg}"),
            Self::SwitchRefused(e) => write!(f, "{e}"),
            Self::Resolve(e) => write!(f, "{e}"),
            Self::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SourceManagerError {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewReport {
    pub ok: bool,
    pub key: SourceKey,
    pub kind: SourceKind,
    pub resolved_version: String,
    pub content_digest: String,
    pub scripts_ignored: bool,
    pub plugins: Vec<PluginDiscoveryEntry>,
    pub selection: SelectionReport,
    pub policy_admitted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_reason: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallReport {
    pub ok: bool,
    pub record: SourceRecord,
    pub selection: SelectionReport,
    pub scripts_ignored: bool,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveReport {
    pub ok: bool,
    pub key: SourceKey,
    pub preserved_user_checkout: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckEntry {
    pub key: SourceKey,
    pub current_version: Option<String>,
    pub latest_version: Option<String>,
    pub update_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateReport {
    pub ok: bool,
    pub updated: Vec<SourceKey>,
    pub unchanged: Vec<SourceKey>,
    pub failed: Vec<UpdateFailure>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFailure {
    pub key: SourceKey,
    pub reason: String,
    pub last_valid_preserved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcesListReport {
    pub ok: bool,
    pub sources: Vec<SourceRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginsListReport {
    pub ok: bool,
    pub plugins: Vec<SelectedPluginReport>,
    pub active_order: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchReport {
    pub ok: bool,
    pub plugin: String,
    pub enabled: bool,
    pub only: bool,
    pub switches: BTreeMap<String, bool>,
}

struct CommittedCopy {
    key: SourceKey,
    kind: SourceKind,
    resolved_version: String,
    digest: String,
    copy_path: PathBuf,
    plugins: Vec<PluginDiscoveryEntry>,
}

#[derive(Clone)]
pub struct SourceManager {
    store: SourceLedgerStore,
    locks: SourceLockMap,
    policy: Arc<RwLock<DevicePluginPolicy>>,
    default_registry: Option<String>,
    supported_api_version: u32,
}

impl SourceManager {
    pub fn new(data_dir: &Path, policy: DevicePluginPolicy) -> Self {
        Self {
            store: SourceLedgerStore::new(data_dir),
            locks: SourceLockMap::default(),
            policy: Arc::new(RwLock::new(policy)),
            default_registry: None,
            supported_api_version: ROAM_API_VERSION,
        }
    }

    pub fn with_default_registry(mut self, registry: Option<String>) -> Self {
        self.default_registry = registry;
        self
    }

    pub fn set_policy(&self, next: DevicePluginPolicy) {
        if let Ok(mut guard) = self.policy.write() {
            *guard = next;
        }
    }

    pub fn policy(&self) -> DevicePluginPolicy {
        self.policy
            .read()
            .map_or_else(|_| DevicePluginPolicy::default_with_base(), |g| g.clone())
    }

    pub fn store(&self) -> &SourceLedgerStore {
        &self.store
    }

    fn load_ledger(&self) -> Result<SourceLedgerSnapshot, SourceManagerError> {
        self.store.load_ledger().map_err(SourceManagerError::Store)
    }

    /// Pure preview: resolves into a temporary staging dir (dropped on return) and evaluates policy
    /// and selection without mutating `ledger.json` or `copies/`.
    pub async fn preview_install(&self, raw_spec: &str, base_dir: &Path) -> Result<PreviewReport, SourceManagerError> {
        let kind = parse_source_spec(raw_spec, base_dir, self.default_registry.as_deref())
            .map_err(|e| SourceManagerError::Spec(e.to_string()))?;
        let key = SourceKey::from_kind(&kind);
        let payload = resolve_source_into_staging(&kind, &self.store)
            .await
            .map_err(SourceManagerError::Resolve)?;
        let digest = hash_directory(payload.staging.path()).map_err(SourceManagerError::Store)?;
        let policy = self.policy();
        let policy_reason = policy.admits_source(&kind, &key).err();

        let mut ledger = self.load_ledger()?;
        let order = ledger.next_order;
        let simulated = SourceRecord {
            key: key.clone(),
            kind: redact_source_kind(&kind),
            resolved_version: Some(payload.resolved_version.clone()),
            content_digest: Some(digest.clone()),
            active_copy_path: None,
            last_valid_copy_path: None,
            state: SourceState::Active,
            plugins: payload.plugins.clone(),
            switches: BTreeMap::new(),
            updated_at_ms: now_ms(),
            order,
        };
        ledger.sources.insert(key.as_str().to_owned(), simulated);
        let selection = evaluate_ledger_selection(&ledger, &policy, self.supported_api_version);

        Ok(PreviewReport {
            ok: policy_reason.is_none(),
            key,
            kind: redact_source_kind(&kind),
            resolved_version: payload.resolved_version,
            content_digest: digest,
            scripts_ignored: payload.scripts_ignored,
            plugins: payload.plugins,
            selection,
            policy_admitted: policy_reason.is_none(),
            policy_reason,
            warnings: payload.warnings,
        })
    }

    pub async fn install(&self, raw_spec: &str, base_dir: &Path) -> Result<InstallReport, SourceManagerError> {
        let kind = parse_source_spec(raw_spec, base_dir, self.default_registry.as_deref())
            .map_err(|e| SourceManagerError::Spec(e.to_string()))?;
        let key = SourceKey::from_kind(&kind);
        let lock = self.locks.lock_for(&key);
        let _guard = lock.lock().await;

        let policy = self.policy();
        if let Err(reason) = policy.admits_source(&kind, &key) {
            return Err(SourceManagerError::PolicyRefused(reason));
        }
        self.install_locked(&key, &kind, &policy).await
    }

    async fn install_locked(
        &self,
        key: &SourceKey,
        kind: &SourceKind,
        policy: &DevicePluginPolicy,
    ) -> Result<InstallReport, SourceManagerError> {
        let mut payload = match resolve_source_into_staging(kind, &self.store).await {
            Ok(p) => p,
            Err(err) => {
                self.record_failed_attempt(key, kind, &err.to_string())?;
                return Err(SourceManagerError::Resolve(err));
            }
        };

        let digest = hash_directory(payload.staging.path()).map_err(SourceManagerError::Store)?;
        let copy_path = self
            .store
            .commit_immutable_copy(payload.staging.path(), &digest)
            .map_err(SourceManagerError::Store)?;
        payload.staging.disarm();

        let committed = CommittedCopy {
            key: key.clone(),
            kind: kind.clone(),
            resolved_version: payload.resolved_version,
            digest,
            copy_path,
            plugins: payload.plugins,
        };
        let (record, selection) = self.commit_active_record(committed, policy)?;
        Ok(InstallReport {
            ok: true,
            record,
            selection,
            scripts_ignored: payload.scripts_ignored,
            warnings: payload.warnings,
        })
    }

    fn commit_active_record(
        &self,
        copy: CommittedCopy,
        policy: &DevicePluginPolicy,
    ) -> Result<(SourceRecord, SelectionReport), SourceManagerError> {
        let mut ledger = self.load_ledger()?;
        let order = match ledger.sources.get(copy.key.as_str()) {
            Some(prev) => prev.order,
            None => {
                let assigned = ledger.next_order;
                ledger.next_order = ledger.next_order.saturating_add(1);
                assigned
            }
        };
        let record = SourceRecord {
            key: copy.key.clone(),
            kind: redact_source_kind(&copy.kind),
            resolved_version: Some(copy.resolved_version),
            content_digest: Some(copy.digest),
            active_copy_path: Some(copy.copy_path.clone()),
            last_valid_copy_path: Some(copy.copy_path),
            state: SourceState::Active,
            plugins: copy.plugins,
            switches: BTreeMap::new(),
            updated_at_ms: now_ms(),
            order,
        };
        ledger.sources.insert(copy.key.as_str().to_owned(), record.clone());
        self.store.save_ledger(&ledger).map_err(SourceManagerError::Store)?;
        let selection = evaluate_ledger_selection(&ledger, policy, self.supported_api_version);
        Ok((record, selection))
    }

    fn record_failed_attempt(
        &self,
        key: &SourceKey,
        kind: &SourceKind,
        raw_reason: &str,
    ) -> Result<(), SourceManagerError> {
        let mut ledger = self.load_ledger()?;
        let reason = redact_auth_in_url(raw_reason);
        if let Some(existing) = ledger.sources.get_mut(key.as_str()) {
            if existing.last_valid_copy_path.is_none() {
                existing.last_valid_copy_path = existing.active_copy_path.clone();
            }
            existing.state = SourceState::Failed { reason };
            existing.updated_at_ms = now_ms();
        } else {
            let order = ledger.next_order;
            ledger.next_order = ledger.next_order.saturating_add(1);
            ledger.sources.insert(
                key.as_str().to_owned(),
                SourceRecord {
                    key: key.clone(),
                    kind: redact_source_kind(kind),
                    resolved_version: None,
                    content_digest: None,
                    active_copy_path: None,
                    last_valid_copy_path: None,
                    state: SourceState::Failed { reason },
                    plugins: Vec::new(),
                    switches: BTreeMap::new(),
                    updated_at_ms: now_ms(),
                    order,
                },
            );
        }
        self.store.save_ledger(&ledger).map_err(SourceManagerError::Store)
    }

    /// Removes a source from the ledger without ever deleting the user's original folder checkout.
    pub async fn remove(&self, target: &str, base_dir: &Path) -> Result<RemoveReport, SourceManagerError> {
        let key = self.resolve_existing_key(target, base_dir)?;
        let lock = self.locks.lock_for(&key);
        let _guard = lock.lock().await;

        let mut ledger = self.load_ledger()?;
        let Some(removed) = ledger.sources.remove(key.as_str()) else {
            return Err(SourceManagerError::NotFound(key.to_string()));
        };
        let preserved_user_checkout = matches!(removed.kind, SourceKind::Folder { .. });
        self.store.save_ledger(&ledger).map_err(SourceManagerError::Store)?;

        Ok(RemoveReport {
            ok: true,
            key,
            preserved_user_checkout,
        })
    }

    pub async fn retry(&self, target: &str, base_dir: &Path) -> Result<InstallReport, SourceManagerError> {
        let key = self.resolve_existing_key(target, base_dir)?;
        let lock = self.locks.lock_for(&key);
        let _guard = lock.lock().await;

        let ledger = self.load_ledger()?;
        let Some(rec) = ledger.sources.get(key.as_str()) else {
            return Err(SourceManagerError::NotFound(key.to_string()));
        };
        let policy = self.policy();
        if let Err(reason) = policy.admits_source(&rec.kind, &key) {
            return Err(SourceManagerError::PolicyRefused(reason));
        }
        self.install_locked(&key, &rec.kind, &policy).await
    }

    pub async fn check_updates(
        &self,
        filter: Option<&str>,
        base_dir: &Path,
    ) -> Result<Vec<UpdateCheckEntry>, SourceManagerError> {
        let ledger = self.load_ledger()?;
        let keys = select_matching_keys(&ledger, filter, base_dir, self.default_registry.as_deref());
        let mut results = Vec::with_capacity(keys.len());

        for key in keys {
            let Some(rec) = ledger.sources.get(key.as_str()) else {
                continue;
            };
            match check_remote_version(&rec.kind).await {
                Ok(latest) => {
                    let update_available = latest
                        .as_ref()
                        .is_some_and(|v| rec.resolved_version.as_ref() != Some(v));
                    results.push(UpdateCheckEntry {
                        key: rec.key.clone(),
                        current_version: rec.resolved_version.clone(),
                        latest_version: latest,
                        update_available,
                        error: None,
                    });
                }
                Err(err) => results.push(UpdateCheckEntry {
                    key: rec.key.clone(),
                    current_version: rec.resolved_version.clone(),
                    latest_version: None,
                    update_available: false,
                    error: Some(err.to_string()),
                }),
            }
        }
        Ok(results)
    }

    pub async fn update(&self, filter: Option<&str>, base_dir: &Path) -> Result<UpdateReport, SourceManagerError> {
        let ledger = self.load_ledger()?;
        let keys = select_matching_keys(&ledger, filter, base_dir, self.default_registry.as_deref());
        let policy = self.policy();

        let mut updated = Vec::new();
        let mut unchanged = Vec::new();
        let mut failed = Vec::new();

        for key in keys {
            let lock = self.locks.lock_for(&key);
            let _guard = lock.lock().await;
            let current_ledger = self.load_ledger()?;
            let Some(rec) = current_ledger.sources.get(key.as_str()).cloned() else {
                continue;
            };
            let prev_digest = rec.content_digest.clone();
            let prev_valid = rec
                .last_valid_copy_path
                .clone()
                .or_else(|| rec.active_copy_path.clone());
            match self.install_locked(&key, &rec.kind, &policy).await {
                Ok(report) if report.record.content_digest != prev_digest => updated.push(key),
                Ok(_) => unchanged.push(key),
                Err(err) => failed.push(UpdateFailure {
                    key,
                    reason: err.to_string(),
                    last_valid_preserved: prev_valid.is_some(),
                }),
            }
        }

        Ok(UpdateReport {
            ok: failed.is_empty(),
            updated,
            unchanged,
            failed,
        })
    }

    /// Fast offline read of all recorded sources (zero network calls).
    pub fn list_sources_offline(&self) -> Result<SourcesListReport, SourceManagerError> {
        let ledger = self.load_ledger()?;
        let mut sources: Vec<SourceRecord> = ledger.sources.into_values().collect();
        sources.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.key.cmp(&b.key)));
        Ok(SourcesListReport { ok: true, sources })
    }

    /// Fast offline scan and selection evaluation over installed sources (zero network calls).
    pub fn scan_installed_sources_offline(&self) -> Result<PluginsListReport, SourceManagerError> {
        let ledger = self.load_ledger()?;
        let policy = self.policy();
        let selection = evaluate_ledger_selection(&ledger, &policy, self.supported_api_version);
        Ok(PluginsListReport {
            ok: true,
            plugins: selection.plugins,
            active_order: selection.active_order,
        })
    }

    pub fn set_switch(&self, plugin_name: &str, enable: bool, only: bool) -> Result<SwitchReport, SourceManagerError> {
        let mut ledger = self.load_ledger()?;
        let mut known: BTreeMap<String, PluginDiscoveryEntry> = BTreeMap::new();
        for rec in ledger.sources.values() {
            if rec.effective_copy_path().is_none() {
                continue;
            }
            for plugin in &rec.plugins {
                known.entry(plugin.name.clone()).or_insert_with(|| plugin.clone());
            }
        }

        let next = self
            .policy()
            .apply_switch(&known, &ledger.switches, plugin_name, enable, only)
            .map_err(SourceManagerError::SwitchRefused)?;
        ledger.switches = next.clone();
        self.store.save_ledger(&ledger).map_err(SourceManagerError::Store)?;

        Ok(SwitchReport {
            ok: true,
            plugin: plugin_name.to_owned(),
            enabled: enable,
            only,
            switches: next,
        })
    }

    fn resolve_existing_key(&self, target: &str, base_dir: &Path) -> Result<SourceKey, SourceManagerError> {
        let ledger = self.load_ledger()?;
        find_existing_key(&ledger, target, base_dir, self.default_registry.as_deref())
            .ok_or_else(|| SourceManagerError::NotFound(redact_auth_in_url(target)))
    }

    /// Dispatches `plugin.*` commands received over `<data_dir>/server.sock`.
    pub async fn handle_local_command(&self, name: &str, args: Option<&Value>) -> LocalAnswer {
        let base_dir = args
            .and_then(|v| v.get("baseDir"))
            .and_then(Value::as_str)
            .map_or_else(|| PathBuf::from("."), PathBuf::from);
        let source_arg = args.and_then(|v| v.get("source")).and_then(Value::as_str);

        match name {
            "plugin.preview" => {
                self.run_with_source_arg(source_arg, |s| self.preview_install(s, &base_dir))
                    .await
            }
            "plugin.install" => {
                self.run_with_source_arg(source_arg, |s| self.install(s, &base_dir))
                    .await
            }
            "plugin.remove" => {
                self.run_with_source_arg(source_arg, |s| self.remove(s, &base_dir))
                    .await
            }
            "plugin.retry" => self.run_with_source_arg(source_arg, |s| self.retry(s, &base_dir)).await,
            "plugin.check-updates" => to_local_answer(self.check_updates(source_arg, &base_dir).await),
            "plugin.update" => to_local_answer(self.update(source_arg, &base_dir).await),
            "plugin.sources" => to_local_answer(self.list_sources_offline()),
            "plugin.list" => to_local_answer(self.scan_installed_sources_offline()),
            "plugin.on" | "plugin.off" => self.handle_switch_command(name == "plugin.on", args),
            other => LocalAnswer::Error {
                code: "unknown_command".to_owned(),
                message: format!("unknown plugin source command `{other}`"),
            },
        }
    }

    async fn run_with_source_arg<'a, T, F, Fut>(&self, arg: Option<&'a str>, f: F) -> LocalAnswer
    where
        T: Serialize,
        F: FnOnce(&'a str) -> Fut,
        Fut: std::future::Future<Output = Result<T, SourceManagerError>>,
    {
        match arg {
            Some(spec) => to_local_answer(f(spec).await),
            None => LocalAnswer::Error {
                code: "invalid_request".to_owned(),
                message: "missing required `source` argument".to_owned(),
            },
        }
    }

    fn handle_switch_command(&self, enable: bool, args: Option<&Value>) -> LocalAnswer {
        let Some(plugin) = args.and_then(|v| v.get("plugin")).and_then(Value::as_str) else {
            return LocalAnswer::Error {
                code: "invalid_request".to_owned(),
                message: "missing required `plugin` argument".to_owned(),
            };
        };
        let only = args
            .and_then(|v| v.get("only"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        to_local_answer(self.set_switch(plugin, enable, only))
    }
}

fn find_existing_key(
    ledger: &SourceLedgerSnapshot,
    target: &str,
    base_dir: &Path,
    default_registry: Option<&str>,
) -> Option<SourceKey> {
    if ledger.sources.contains_key(target) {
        return Some(SourceKey::from_raw(target));
    }
    let kind = parse_source_spec(target, base_dir, default_registry).ok()?;
    let derived = SourceKey::from_kind(&kind);
    ledger.sources.contains_key(derived.as_str()).then_some(derived)
}

fn evaluate_ledger_selection(
    ledger: &SourceLedgerSnapshot,
    policy: &DevicePluginPolicy,
    supported_api: u32,
) -> SelectionReport {
    let mut candidates = Vec::new();
    for rec in ledger.sources.values() {
        if rec.effective_copy_path().is_none() || matches!(rec.state, SourceState::Removed) {
            continue;
        }
        for entry in &rec.plugins {
            let pre_error = match &rec.state {
                SourceState::Failed { .. } if rec.last_valid_copy_path.is_none() => {
                    Some(SelectionVerdict::BadManifest {
                        reason: "source failed with no valid copy".to_owned(),
                    })
                }
                _ => None,
            };
            candidates.push(CandidatePlugin {
                source_key: rec.key.clone(),
                source_kind: rec.kind.clone(),
                source_order: rec.order,
                builtin: false,
                entry: entry.clone(),
                pre_error,
            });
        }
    }
    evaluate_selection(&candidates, policy, &ledger.switches, supported_api)
}

fn select_matching_keys(
    ledger: &SourceLedgerSnapshot,
    filter: Option<&str>,
    base_dir: &Path,
    default_registry: Option<&str>,
) -> Vec<SourceKey> {
    match filter {
        None => ledger.sources.values().map(|r| r.key.clone()).collect(),
        Some(raw) => find_existing_key(ledger, raw, base_dir, default_registry)
            .into_iter()
            .collect(),
    }
}

fn to_local_answer<T: Serialize>(res: Result<T, SourceManagerError>) -> LocalAnswer {
    match res {
        Ok(val) => match serde_json::to_value(val) {
            Ok(value) => LocalAnswer::Answer { value },
            Err(e) => LocalAnswer::Error {
                code: "encode_error".to_owned(),
                message: e.to_string(),
            },
        },
        Err(err) => LocalAnswer::Error {
            code: err.code().to_owned(),
            message: err.to_string(),
        },
    }
}

/// Builds a JSON payload summarizing a `SourceManagerError` for CLI/HTTP callers.
pub fn error_payload(err: &SourceManagerError) -> Value {
    json!({
        "ok": false,
        "code": err.code(),
        "error": err.to_string(),
    })
}

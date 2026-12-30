//! Layered config discovery, trust-verified reading, 500 ms half-write / symlink-swap settling,
//! double-ownership rejection, and unknown plugin diagnostics.

use crate::config::private_dir::verify_private_dir_0700;
use crate::config::trust_walk::{
    PosixConfigTrustWalker, TrustError, device_policy_trust_policy_with_owners, user_trust_policy,
};
use roam_core::config::{
    ConfigDiagnostic, ConfigDisplay, ConfigFormat, ConfigLayer, ConfigSnapshot, ConfigSource, DiagnosticSeverity,
    LayerApplied, LayerRead, LayerSourceValue, LayeredState, TrustStatus, merge_layer_sources, merge_layers,
    parse_config_text,
};
use roam_core::ports::security::ConfigTrustPolicy;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const PRIMARY_CONFIG_FILE: &str = "ultron-roam.json";
pub const COMPAT_CONFIG_FILE: &str = "pi.json";
pub const POLICY_DROPIN_DIR: &str = "policy.d";
pub const DEFAULT_LINUX_DEVICE_POLICY_DIR: &str = "/etc/pi";
pub const DEFAULT_MACOS_DEVICE_POLICY_DIR: &str = "/Library/Application Support/Pi";
pub const SETTLE_WINDOW: Duration = Duration::from_millis(500);
pub const SETTLE_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Injectable environment for reading layered user and device-policy configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigEnv {
    pub config_dir: PathBuf,
    pub device_policy_root: PathBuf,
    pub uid: u32,
    pub gid: u32,
    pub private_group: Option<u32>,
    pub device_trusted_owners: Vec<u32>,
    pub device_trusted_groups: Vec<u32>,
    pub settle_window: Duration,
    pub known_plugins: Option<BTreeSet<String>>,
    pub private_dirs_to_verify: Vec<PathBuf>,
}

impl ConfigEnv {
    /// Production defaults: `/etc/pi` (or macOS Application Support) with root-only ownership.
    pub fn production(config_dir: PathBuf, uid: u32, gid: u32, private_group: Option<u32>) -> Self {
        let device_policy_root = if cfg!(target_os = "macos") {
            PathBuf::from(DEFAULT_MACOS_DEVICE_POLICY_DIR)
        } else {
            PathBuf::from(DEFAULT_LINUX_DEVICE_POLICY_DIR)
        };
        Self::with_device_policy(config_dir, device_policy_root, uid, gid, private_group, vec![0])
    }

    /// Hermetic configuration with an injected device policy root and explicit trusted owners.
    pub fn with_device_policy(
        config_dir: PathBuf,
        device_policy_root: PathBuf,
        uid: u32,
        gid: u32,
        private_group: Option<u32>,
        trusted_owners: Vec<u32>,
    ) -> Self {
        let owners = if trusted_owners.is_empty() {
            vec![0]
        } else {
            trusted_owners
        };
        let device_trusted_groups = if cfg!(target_os = "macos") {
            vec![0, 80]
        } else {
            vec![0]
        };
        Self {
            config_dir,
            device_policy_root,
            uid,
            gid,
            private_group,
            device_trusted_owners: owners,
            device_trusted_groups,
            settle_window: SETTLE_WINDOW,
            known_plugins: None,
            private_dirs_to_verify: Vec::new(),
        }
    }

    pub fn device_policy_walker(&self) -> PosixConfigTrustWalker {
        PosixConfigTrustWalker::new(self.device_trusted_groups.clone())
    }

    pub fn device_policy_trust(&self) -> ConfigTrustPolicy {
        device_policy_trust_policy_with_owners(self.device_trusted_owners.clone())
    }

    pub fn user_walker(&self) -> PosixConfigTrustWalker {
        PosixConfigTrustWalker::for_user(self.private_group)
    }

    pub fn user_trust(&self) -> ConfigTrustPolicy {
        user_trust_policy(self.uid)
    }

    /// Parent directories that should be watched for config edits, drop-ins, and atomic symlink swaps.
    pub fn watched_directories(&self) -> Vec<PathBuf> {
        vec![
            self.config_dir.clone(),
            self.device_policy_root.clone(),
            self.device_policy_root.join(POLICY_DROPIN_DIR),
        ]
    }
}

/// Declaration of a single config file owned by one base or plugin owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigFileSpec {
    pub name: String,
    pub owner: String,
    pub format: ConfigFormat,
    pub display: ConfigDisplay,
    pub allow_compat_pi: bool,
    pub server_only_owners: Vec<String>,
}

impl ConfigFileSpec {
    /// Canonical primary config file (`ultron-roam.json` with `pi.json` compatibility).
    pub fn primary_roam() -> Self {
        Self {
            name: PRIMARY_CONFIG_FILE.to_owned(),
            owner: "base".to_owned(),
            format: ConfigFormat::Jsonc,
            display: ConfigDisplay::default_roam(),
            allow_compat_pi: true,
            server_only_owners: Vec::new(),
        }
    }

    pub fn plugin(name: impl Into<String>, owner: impl Into<String>, display: ConfigDisplay) -> Self {
        Self {
            name: name.into(),
            owner: owner.into(),
            format: ConfigFormat::Jsonc,
            display,
            allow_compat_pi: false,
            server_only_owners: Vec::new(),
        }
    }
}

/// Errors returned when registering or looking up declared config files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    DoubleOwnership {
        file: String,
        existing_owner: String,
        attempted_owner: String,
    },
    UnknownFile(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DoubleOwnership {
                file,
                existing_owner,
                attempted_owner,
            } => write!(
                f,
                "config file `{file}` is already owned by `{existing_owner}`; `{attempted_owner}` cannot also claim it"
            ),
            Self::UnknownFile(name) => write!(f, "undeclared config file `{name}`"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Single-pass observation outcome for one config layer prior to settling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayerAttempt {
    Absent,
    TransientAbsent,
    Valid(LayerApplied),
    Untrusted { path: Option<String>, reason: String },
    TransientUnreadable { path: Option<String>, message: String },
    Unreadable { path: Option<String>, message: String },
}

impl LayerAttempt {
    pub const fn should_settle(&self) -> bool {
        matches!(self, Self::TransientAbsent | Self::TransientUnreadable { .. })
    }

    pub fn into_final(self) -> Self {
        match self {
            Self::TransientAbsent => Self::Absent,
            Self::TransientUnreadable { path, message } => Self::Unreadable { path, message },
            other => other,
        }
    }
}

/// Result of resolving one declared config file across all layers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedFile {
    pub snapshot: ConfigSnapshot,
    pub effective: Value,
    pub layers: LayeredState,
    pub digest: [u8; 32],
}

/// Stateful reader that validates trust, settles half-writes/symlink swaps, and holds prior good
/// layer values when an unreadable edit outlives the settle window.
#[derive(Clone, Debug)]
pub struct ConfigReader {
    env: ConfigEnv,
    specs: BTreeMap<String, ConfigFileSpec>,
    owners_by_file: BTreeMap<String, String>,
    held_layers: BTreeMap<(String, ConfigLayer), LayerApplied>,
}

impl ConfigReader {
    pub fn new(env: ConfigEnv) -> Self {
        Self {
            env,
            specs: BTreeMap::new(),
            owners_by_file: BTreeMap::new(),
            held_layers: BTreeMap::new(),
        }
    }

    pub fn with_primary(env: ConfigEnv) -> Self {
        let mut reader = Self::new(env);
        let _ = reader.register_file(ConfigFileSpec::primary_roam());
        reader
    }

    pub fn env(&self) -> &ConfigEnv {
        &self.env
    }

    pub fn env_mut(&mut self) -> &mut ConfigEnv {
        &mut self.env
    }

    pub fn specs(&self) -> impl Iterator<Item = &ConfigFileSpec> {
        self.specs.values()
    }

    /// Registers a config file declaration, rejecting any second owner claiming the same file name.
    pub fn register_file(&mut self, spec: ConfigFileSpec) -> Result<(), ConfigError> {
        let key = spec.name.clone();
        if let Some(existing_owner) = self.owners_by_file.get(&key) {
            return Err(ConfigError::DoubleOwnership {
                file: key,
                existing_owner: existing_owner.clone(),
                attempted_owner: spec.owner,
            });
        }
        self.owners_by_file.insert(key.clone(), spec.owner.clone());
        self.specs.insert(key, spec);
        Ok(())
    }

    /// Reads and merges all layers for a single declared file `name`.
    pub fn read_file(&mut self, name: &str, revision: u64) -> Result<ResolvedFile, ConfigError> {
        let spec = self
            .specs
            .get(name)
            .cloned()
            .ok_or_else(|| ConfigError::UnknownFile(name.to_owned()))?;

        let mut diagnostics = Vec::new();
        let mut trust = TrustStatus::Trusted;
        self.check_private_dirs(&mut trust, &mut diagnostics);

        let layers = self.read_all_layers(&spec, &mut trust, &mut diagnostics);
        let merged = merge_layers(&layers, &spec.display);
        if spec.name == PRIMARY_CONFIG_FILE {
            check_unknown_plugins(&self.env, &merged.effective, &mut diagnostics);
        }

        let digest = compute_digest(&layers, &trust, &diagnostics);
        let snapshot = ConfigSnapshot {
            name: spec.name,
            origin: merged.primary_origin,
            trust,
            entries: merged.entries,
            owner: spec.owner,
            revision,
            diagnostics,
            policy_locks: merged.policy_locks,
            acks: Vec::new(),
        };
        Ok(ResolvedFile {
            snapshot,
            effective: merged.effective,
            layers,
            digest,
        })
    }

    /// Reads all registered config files in deterministic name order.
    pub fn read_all(&mut self, revision: u64) -> Vec<ResolvedFile> {
        let names: Vec<String> = self.specs.keys().cloned().collect();
        names
            .into_iter()
            .filter_map(|name| self.read_file(&name, revision).ok())
            .collect()
    }

    fn read_all_layers(
        &mut self,
        spec: &ConfigFileSpec,
        trust: &mut TrustStatus,
        diagnostics: &mut Vec<ConfigDiagnostic>,
    ) -> LayeredState {
        let device_policy = self.read_layer_settled(spec, ConfigLayer::DevicePolicy, trust);
        if let Some(diag) = device_policy.diagnostic() {
            diagnostics.push(diag.clone());
        }
        let user = self.read_layer_settled(spec, ConfigLayer::User, trust);
        if let Some(diag) = user.diagnostic() {
            diagnostics.push(diag.clone());
        }
        LayeredState {
            organization: LayerRead::Absent,
            device_policy,
            user,
        }
    }

    fn check_private_dirs(&self, trust: &mut TrustStatus, diagnostics: &mut Vec<ConfigDiagnostic>) {
        for dir in &self.env.private_dirs_to_verify {
            match verify_private_dir_0700(dir, self.env.uid, self.env.private_group) {
                Ok(_) | Err(TrustError::Missing(_)) => {}
                Err(err) => {
                    let msg = err.to_string();
                    if trust.is_trusted() {
                        *trust = TrustStatus::Untrusted { reason: msg.clone() };
                    }
                    diagnostics.push(ConfigDiagnostic::error(Some(dir.display().to_string()), None, msg));
                }
            }
        }
    }

    fn read_layer_settled(&mut self, spec: &ConfigFileSpec, layer: ConfigLayer, trust: &mut TrustStatus) -> LayerRead {
        let key = (spec.name.clone(), layer);
        let prior_held = self.held_layers.get(&key).cloned();
        let outcome = observe_layer_settled(&self.env, spec, layer, prior_held.is_some());
        match outcome {
            LayerAttempt::Absent => {
                self.held_layers.remove(&key);
                LayerRead::Absent
            }
            LayerAttempt::Valid(applied) => {
                self.held_layers.insert(key, applied.clone());
                LayerRead::Read(applied)
            }
            LayerAttempt::Untrusted { path, reason } => {
                if trust.is_trusted() {
                    *trust = TrustStatus::Untrusted { reason: reason.clone() };
                }
                LayerRead::Unreadable {
                    held: prior_held,
                    diagnostic: ConfigDiagnostic::error(path, None, reason),
                }
            }
            LayerAttempt::Unreadable { path, message } | LayerAttempt::TransientUnreadable { path, message } => {
                LayerRead::Unreadable {
                    held: prior_held,
                    diagnostic: ConfigDiagnostic::error(path, None, message),
                }
            }
            LayerAttempt::TransientAbsent => {
                self.held_layers.remove(&key);
                LayerRead::Absent
            }
        }
    }
}

/// Observes a layer with a bounded settle loop up to `env.settle_window` (default `500 ms`) for
/// transient half-writes, truncations, or atomic symlink swaps.
pub fn observe_layer_settled(
    env: &ConfigEnv,
    spec: &ConfigFileSpec,
    layer: ConfigLayer,
    had_prior: bool,
) -> LayerAttempt {
    let first = observe_layer_once(env, spec, layer, had_prior);
    if !first.should_settle() || env.settle_window.is_zero() {
        return first.into_final();
    }
    let deadline = Instant::now() + env.settle_window;
    let mut last = first;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(SETTLE_POLL_INTERVAL.min(remaining));
        let next = observe_layer_once(env, spec, layer, had_prior);
        if matches!(next, LayerAttempt::Valid(_) | LayerAttempt::Untrusted { .. }) {
            return next;
        }
        last = next;
    }
    last.into_final()
}

/// Performs one trust-verified read pass over all sources belonging to `layer`.
pub fn observe_layer_once(env: &ConfigEnv, spec: &ConfigFileSpec, layer: ConfigLayer, had_prior: bool) -> LayerAttempt {
    let (walker, policy) = match layer {
        ConfigLayer::DevicePolicy => (env.device_policy_walker(), env.device_policy_trust()),
        ConfigLayer::User => (env.user_walker(), env.user_trust()),
        ConfigLayer::Organization => return LayerAttempt::Absent,
    };
    let candidates = match discover_layer_sources(env, spec, layer, &walker, &policy) {
        Ok(list) => list,
        Err(attempt) => return attempt,
    };
    if candidates.is_empty() {
        return absence_attempt(had_prior);
    }
    read_candidate_sources(&candidates, spec.format, layer, &walker, &policy, had_prior)
}

/// Discovers ordered candidate source paths for `layer` after verifying directory listing trust.
pub fn discover_layer_sources(
    env: &ConfigEnv,
    spec: &ConfigFileSpec,
    layer: ConfigLayer,
    walker: &PosixConfigTrustWalker,
    policy: &ConfigTrustPolicy,
) -> Result<Vec<(String, PathBuf)>, LayerAttempt> {
    let root = match layer {
        ConfigLayer::DevicePolicy => &env.device_policy_root,
        ConfigLayer::User => &env.config_dir,
        ConfigLayer::Organization => return Ok(Vec::new()),
    };
    let entries = match walker.list_trusted_dir(root, policy) {
        Ok(Some(names)) => names,
        Ok(None) => return Ok(Vec::new()),
        Err(err) => return Err(classify_trust_error(root, err)),
    };
    let mut files = Vec::new();
    if spec.allow_compat_pi && entries.iter().any(|n| n == COMPAT_CONFIG_FILE) {
        files.push((COMPAT_CONFIG_FILE.to_owned(), root.join(COMPAT_CONFIG_FILE)));
    }
    if entries.iter().any(|n| n == &spec.name) {
        files.push((spec.name.clone(), root.join(&spec.name)));
    }
    if layer == ConfigLayer::DevicePolicy && spec.name == PRIMARY_CONFIG_FILE {
        collect_policy_dropins(root, walker, policy, &mut files)?;
    }
    Ok(files)
}

fn collect_policy_dropins(
    root: &Path,
    walker: &PosixConfigTrustWalker,
    policy: &ConfigTrustPolicy,
    files: &mut Vec<(String, PathBuf)>,
) -> Result<(), LayerAttempt> {
    let dropin_dir = root.join(POLICY_DROPIN_DIR);
    let dropin_names = match walker.list_trusted_dir(&dropin_dir, policy) {
        Ok(Some(names)) => names,
        Ok(None) => return Ok(()),
        Err(err) => return Err(classify_trust_error(&dropin_dir, err)),
    };
    for name in dropin_names {
        if name.ends_with(".json") {
            files.push((format!("{POLICY_DROPIN_DIR}/{name}"), dropin_dir.join(&name)));
        }
    }
    Ok(())
}

fn read_candidate_sources(
    candidates: &[(String, PathBuf)],
    format: ConfigFormat,
    layer: ConfigLayer,
    walker: &PosixConfigTrustWalker,
    policy: &ConfigTrustPolicy,
    had_prior: bool,
) -> LayerAttempt {
    let mut sources = Vec::with_capacity(candidates.len());
    for (label, path) in candidates {
        match read_one_source(label, path, format, layer, walker, policy, had_prior) {
            Ok(Some(src)) => sources.push(src),
            Ok(None) => {}
            Err(attempt) => return attempt,
        }
    }
    if sources.is_empty() {
        return absence_attempt(had_prior);
    }
    LayerAttempt::Valid(merge_layer_sources(sources))
}

fn read_one_source(
    label: &str,
    path: &Path,
    format: ConfigFormat,
    layer: ConfigLayer,
    walker: &PosixConfigTrustWalker,
    policy: &ConfigTrustPolicy,
    had_prior: bool,
) -> Result<Option<LayerSourceValue>, LayerAttempt> {
    let verified = match walker.read_trusted_file_checked(path, policy) {
        Ok(read) => read,
        Err(TrustError::Missing(_)) => return Ok(None),
        Err(err) => return Err(classify_trust_error(path, err)),
    };
    let parsed = parse_config_text(format, &verified.bytes).map_err(|diag| LayerAttempt::TransientUnreadable {
        path: Some(path.display().to_string()),
        message: diag.to_string(),
    })?;
    if parsed.empty && had_prior && verified.bytes.is_empty() {
        return Err(LayerAttempt::TransientUnreadable {
            path: Some(path.display().to_string()),
            message: "file is empty during write".to_owned(),
        });
    }
    if !parsed.value.is_object() {
        return Err(LayerAttempt::Unreadable {
            path: Some(path.display().to_string()),
            message: "top-level config value must be a JSON object".to_owned(),
        });
    }
    Ok(Some(LayerSourceValue {
        source: ConfigSource {
            layer,
            label: label.to_owned(),
            path: Some(path.display().to_string()),
        },
        value: parsed.value,
    }))
}

fn absence_attempt(had_prior: bool) -> LayerAttempt {
    if had_prior {
        LayerAttempt::TransientAbsent
    } else {
        LayerAttempt::Absent
    }
}

fn classify_trust_error(path: &Path, err: TrustError) -> LayerAttempt {
    let path_str = Some(path.display().to_string());
    match err {
        TrustError::Untrusted { .. } | TrustError::ForbiddenOwnPlace(_) | TrustError::SymlinkLoop { .. } => {
            LayerAttempt::Untrusted {
                path: path_str,
                reason: err.to_string(),
            }
        }
        TrustError::UnstableRead(_) | TrustError::DanglingSymlink(_) => LayerAttempt::TransientUnreadable {
            path: path_str,
            message: err.to_string(),
        },
        other => LayerAttempt::Unreadable {
            path: path_str,
            message: other.to_string(),
        },
    }
}

fn check_unknown_plugins(env: &ConfigEnv, effective: &Value, diagnostics: &mut Vec<ConfigDiagnostic>) {
    let Some(known) = &env.known_plugins else {
        return;
    };
    let Some(plugins_obj) = effective.get("plugins").and_then(Value::as_object) else {
        return;
    };
    for field in ["on", "off", "allow", "deny"] {
        check_plugin_list(plugins_obj, field, known, diagnostics);
    }
}

fn check_plugin_list(
    plugins_obj: &Map<String, Value>,
    field: &str,
    known: &BTreeSet<String>,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    let Some(items) = plugins_obj.get(field).and_then(Value::as_array) else {
        return;
    };
    for item in items {
        if let Some(plugin_name) = item.as_str()
            && !known.contains(plugin_name)
        {
            diagnostics.push(ConfigDiagnostic {
                path: None,
                pointer: Some(format!("/plugins/{field}")),
                message: format!("unknown plugin `{plugin_name}`"),
                severity: DiagnosticSeverity::Error,
            });
        }
    }
}

fn compute_digest(layers: &LayeredState, trust: &TrustStatus, diagnostics: &[ConfigDiagnostic]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    if let Ok(bytes) = serde_json::to_vec(&(layers, trust, diagnostics)) {
        hasher.update(bytes);
    }
    hasher.finalize().into()
}

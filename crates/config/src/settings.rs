//! Global and project settings (`settings-manager.ts`): load, migrate,
//! deep-merge, typed reads with defaults, and writes that merge only the keys
//! this process changed into the file's current object.

use std::fs;
use std::path::{Path, PathBuf};

use ultron_json::{JsonMap, JsonValue};

use crate::json::parse;
use crate::lock::{SYNC, acquire, lock_path_for};
use crate::paths::{CONFIG_DIR_NAME, expand_tilde, resolve};

pub type Settings = JsonMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    Project,
}

impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Project => "project",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// A load or write failure, kept for `drain_errors` (the TypeScript `SettingsError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError {
    pub scope: Scope,
    pub path: PathBuf,
    pub message: String,
}

#[derive(Debug, Default, Clone)]
struct Modified {
    fields: Vec<String>,
    nested: Vec<(String, Vec<String>)>,
}

impl Modified {
    fn mark(&mut self, field: &str, nested_key: Option<&str>) {
        if !self.fields.iter().any(|existing| existing == field) {
            self.fields.push(field.to_string());
        }
        let Some(key) = nested_key else { return };
        let keys = match self.nested.iter().position(|(name, _)| name == field) {
            Some(idx) => &mut self.nested[idx].1,
            None => {
                self.nested.push((field.to_string(), Vec::new()));
                &mut self.nested.last_mut().expect("just pushed").1
            }
        };
        if !keys.iter().any(|existing| existing == key) {
            keys.push(key.to_string());
        }
    }

    fn nested_keys(&self, field: &str) -> Option<&[String]> {
        self.nested
            .iter()
            .find(|(name, _)| name == field)
            .map(|(_, keys)| keys.as_slice())
    }
}

static PROCESS_DEFAULTS: std::sync::OnceLock<Settings> = std::sync::OnceLock::new();

/// Give every settings manager of this process `defaults` under the global and
/// project files. Set once; a later call is ignored.
pub fn set_process_defaults(defaults: Settings) {
    let _ = PROCESS_DEFAULTS.set(defaults);
}

pub fn process_defaults() -> Option<&'static Settings> {
    PROCESS_DEFAULTS.get()
}

/// The durable instance's own default model (`durable.model`) when unset.
pub const DURABLE_MODEL_DEFAULT: &str = crate::providers::CLAUDE_CODE_DEFAULT_REF;
/// Set (to `1`) in the environment of a client of the durable instance.
pub const DURABLE_CLIENT_ENV: &str = "__ULTRON_DURABLE_SESSIONS";

static DURABLE_PROCESS: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// Mark this process as a session worker of the durable instance. Set once.
pub fn set_durable_process() {
    let _ = DURABLE_PROCESS.set(());
}

pub fn is_durable_process() -> bool {
    DURABLE_PROCESS.get().is_some()
}

/// `deepMergeObjects`: overrides win; two objects at the same key merge recursively.
pub fn deep_merge(base: &Settings, overrides: &Settings) -> Settings {
    let mut result = base.clone();
    for (key, value) in overrides {
        let merged = match (base.get(key), value) {
            (Some(JsonValue::Object(base_obj)), JsonValue::Object(over_obj)) => {
                JsonValue::Object(deep_merge(base_obj, over_obj))
            }
            _ => value.clone(),
        };
        result.insert(key.clone(), merged);
    }
    result
}

fn migrate_skills(settings: &mut Settings) {
    let Some(JsonValue::Object(skills)) = settings.get("skills").cloned() else {
        return;
    };
    if let Some(enable) = skills.get("enableSkillCommands")
        && !settings.contains_key("enableSkillCommands")
    {
        settings.insert("enableSkillCommands".into(), enable.clone());
    }
    match skills.get("customDirectories") {
        Some(JsonValue::Array(dirs)) if !dirs.is_empty() => {
            settings.insert("skills".into(), JsonValue::Array(dirs.clone()));
        }
        _ => {
            settings.remove("skills");
        }
    }
}

fn retry_provider_map(retry: &JsonMap) -> Option<JsonMap> {
    match retry.get("provider") {
        Some(JsonValue::Object(prov)) => Some(prov.clone()),
        Some(JsonValue::Array(items)) => Some(
            items
                .iter()
                .enumerate()
                .map(|(idx, val)| (idx.to_string(), val.clone()))
                .collect(),
        ),
        _ => None,
    }
}

fn migrate_retry(settings: &mut Settings) {
    let Some(JsonValue::Object(retry)) = settings.get_mut("retry") else {
        return;
    };
    let provider = retry_provider_map(retry);
    let has_cap = provider
        .as_ref()
        .and_then(|prov| prov.get("maxRetryDelayMs"))
        .is_some_and(|val| !val.is_null());
    if let Some(max) = retry.get("maxDelayMs").filter(|val| val.is_number()).cloned()
        && !has_cap
    {
        let mut provider = provider.unwrap_or_default();
        provider.insert("maxRetryDelayMs".into(), max);
        retry.insert("provider".into(), JsonValue::Object(provider));
    }
    retry.remove("maxDelayMs");
}

/// `migrateSettings`: `queueMode`, `websockets`, old `skills` object, and `retry.maxDelayMs`.
pub fn migrate(mut settings: Settings) -> Settings {
    if settings.contains_key("queueMode") && !settings.contains_key("steeringMode") {
        let value = settings.remove("queueMode").unwrap_or(JsonValue::Null);
        settings.insert("steeringMode".into(), value);
    }
    if !settings.contains_key("transport")
        && let Some(JsonValue::Bool(websockets)) = settings.get("websockets")
    {
        let transport = if *websockets { "websocket" } else { "sse" };
        settings.insert("transport".into(), transport.into());
        settings.remove("websockets");
    }
    migrate_skills(&mut settings);
    migrate_retry(&mut settings);
    settings
}

fn read_locked(path: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let _lock = acquire(&lock_path_for(path), SYNC).map_err(|err| err.to_string())?;
    fs::read_to_string(path).map(Some).map_err(|err| err.to_string())
}

fn parse_settings(content: &str) -> Result<Settings, String> {
    match parse(content).map_err(|err| err.to_string())? {
        JsonValue::Object(map) => Ok(migrate(map)),
        other => Err(format!("settings must be a JSON object, found {other}")),
    }
}

fn load(path: &Path) -> Result<Settings, String> {
    match read_locked(path)? {
        Some(content) if !content.is_empty() => parse_settings(&content),
        _ => Ok(Settings::new()),
    }
}

/// `MODEL_REF_PATTERN`: a trimmed `provider/model[/more]` reference.
pub fn model_ref(value: Option<&JsonValue>) -> Option<String> {
    let trimmed = jsrt::string::trim(value?.as_str()?);
    model_scope::is_model_ref(trimmed).then(|| trimmed.to_string())
}

/// A token cap setting (`rlm.mapTokens`): a positive safe integer.
pub fn token_cap(value: Option<&JsonValue>) -> Option<u64> {
    value?
        .as_f64()
        .filter(|val| jsrt::number::is_safe_integer(*val) && *val >= 1.0)
        .map(|val| val as u64)
}

/// A local service's URL: env, else global setting, else `default`; blank is
/// unset, and `"off"`, `"none"`, `"0"`, `"false"` (any case) disable it.
pub fn service_url(env: Option<&str>, setting: Option<&str>, default: &str) -> Option<String> {
    fn given(value: Option<&str>) -> Option<&str> {
        value.map(jsrt::string::trim).filter(|val| !val.is_empty())
    }
    match given(env).or_else(|| given(setting)) {
        None => Some(default.into()),
        Some(value)
            if ["off", "none", "0", "false"]
                .iter()
                .any(|off| value.eq_ignore_ascii_case(off)) =>
        {
            None
        }
        Some(value) => Some(value.into()),
    }
}

pub struct SettingsManager {
    paths: [PathBuf; 2],
    global: Settings,
    project: Settings,
    settings: Settings,
    project_trusted: bool,
    modified: [Modified; 2],
    load_failed: [bool; 2],
    errors: Vec<SettingsError>,
}

impl SettingsManager {
    /// `SettingsManager.create(cwd, agentDir, { projectTrusted })`.
    pub fn create(cwd: &Path, agent_dir: &Path, project_trusted: bool) -> Self {
        let home = std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from);
        let base = std::env::current_dir().unwrap_or_default();
        let cwd = resolve(&cwd.to_string_lossy(), &base, &home);
        let agent_dir = resolve(&agent_dir.to_string_lossy(), &base, &home);
        let paths = [
            crate::paths::AgentPaths::new(agent_dir).settings(),
            cwd.join(CONFIG_DIR_NAME).join("settings.json"),
        ];
        let mut manager = SettingsManager {
            paths,
            global: Settings::new(),
            project: Settings::new(),
            settings: Settings::new(),
            project_trusted,
            modified: Default::default(),
            load_failed: [false; 2],
            errors: Vec::new(),
        };
        manager.load_scope(Scope::Global);
        if project_trusted {
            manager.load_scope(Scope::Project);
        }
        manager.remerge();
        manager
    }

    fn load_scope(&mut self, scope: Scope) {
        let idx = scope.index();
        let loaded = match load(&self.paths[idx]) {
            Ok(settings) => settings,
            Err(err) => {
                self.load_failed[idx] = true;
                self.record(scope, err);
                return;
            }
        };
        match scope {
            Scope::Global => self.global = loaded,
            Scope::Project => self.project = loaded,
        }
    }

    fn record(&mut self, scope: Scope, message: String) {
        self.errors.push(SettingsError {
            scope,
            path: self.paths[scope.index()].clone(),
            message,
        });
    }

    fn remerge(&mut self) {
        self.settings = deep_merge(&self.global, &self.project);
        if let Some(defaults) = PROCESS_DEFAULTS.get() {
            self.settings = deep_merge(defaults, &self.settings);
        }
    }

    /// The session worker's settings: project settings load when trusted.
    pub fn for_worker(cwd: &Path, agent_dir: &Path, home: &Path) -> SettingsManager {
        let trusted = crate::trust::worker_project_trusted(cwd, agent_dir, home);
        SettingsManager::create(cwd, agent_dir, trusted)
    }

    pub fn path(&self, scope: Scope) -> &Path {
        &self.paths[scope.index()]
    }

    /// Effective settings: global, then project, then overrides.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn global_settings(&self) -> &Settings {
        &self.global
    }

    pub fn project_settings(&self) -> &Settings {
        &self.project
    }

    pub fn is_project_trusted(&self) -> bool {
        self.project_trusted
    }

    pub fn drain_errors(&mut self) -> Vec<SettingsError> {
        std::mem::take(&mut self.errors)
    }

    pub fn set_project_trusted(&mut self, trusted: bool) {
        if self.project_trusted == trusted {
            return;
        }
        self.project_trusted = trusted;
        self.modified[1] = Modified::default();
        self.load_failed[1] = false;
        self.project = Settings::new();
        if trusted {
            match load(&self.paths[1]) {
                Ok(settings) => self.project = settings,
                Err(err) => {
                    self.load_failed[1] = true;
                    self.record(Scope::Project, err);
                }
            }
        }
        self.remerge();
    }

    /// Re-read both files; a malformed file keeps the previous settings and
    /// records an error.
    pub fn reload(&mut self) {
        match load(&self.paths[0]) {
            Ok(settings) => {
                self.global = settings;
                self.load_failed[0] = false;
            }
            Err(err) => {
                self.load_failed[0] = true;
                self.record(Scope::Global, err);
            }
        }
        self.modified = Default::default();
        let project = if self.project_trusted {
            load(&self.paths[1])
        } else {
            Ok(Settings::new())
        };
        match project {
            Ok(settings) => {
                self.project = settings;
                self.load_failed[1] = false;
            }
            Err(err) => {
                self.load_failed[1] = true;
                self.record(Scope::Project, err);
            }
        }
        self.remerge();
    }

    fn read_existing_settings(path: &Path, exists: bool) -> Result<Settings, String> {
        if !exists {
            return Ok(Settings::new());
        }
        let content = fs::read_to_string(path).map_err(|err| err.to_string())?;
        if content.is_empty() {
            Ok(Settings::new())
        } else {
            parse_settings(&content)
        }
    }

    fn merge_nested_field(
        base: Option<&JsonValue>,
        keys: &[String],
        in_memory: &JsonMap,
    ) -> JsonValue {
        let mut nested = match base {
            Some(JsonValue::Object(base_map)) => base_map.clone(),
            _ => JsonMap::new(),
        };
        for key in keys {
            match in_memory.get(key) {
                Some(val) => nested.insert(key.clone(), val.clone()),
                None => nested.remove(key),
            };
        }
        JsonValue::Object(nested)
    }

    fn apply_modified_field(
        merged: &mut Settings,
        current: &Settings,
        snapshot: &Settings,
        modified: &Modified,
        field: &str,
    ) {
        match (modified.nested_keys(field), snapshot.get(field)) {
            (Some(keys), Some(JsonValue::Object(in_memory))) => {
                let value = Self::merge_nested_field(current.get(field), keys, in_memory);
                merged.insert(field.to_string(), value);
            }
            (_, Some(val)) => {
                merged.insert(field.to_string(), val.clone());
            }
            (_, None) => {
                merged.remove(field);
            }
        }
    }

    fn merge_modified(current: &Settings, snapshot: &Settings, modified: &Modified) -> Settings {
        let mut merged = current.clone();
        for field in &modified.fields {
            Self::apply_modified_field(&mut merged, current, snapshot, modified, field);
        }
        merged
    }

    fn persist(&self, scope: Scope) -> Result<(), String> {
        let path = &self.paths[scope.index()];
        let snapshot = if scope == Scope::Global {
            &self.global
        } else {
            &self.project
        };
        let modified = &self.modified[scope.index()];
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|err| err.to_string())?;
        }
        let _lock = acquire(&lock_path_for(path), SYNC).map_err(|err| err.to_string())?;
        let current = Self::read_existing_settings(path, path.exists())?;
        let merged = Self::merge_modified(&current, snapshot, modified);
        let text = jsrt::json::stringify_pretty(&JsonValue::Object(merged));
        crate::paths::write_private(path, &text).map_err(|err| err.to_string())
    }

    fn save(&mut self, scope: Scope) {
        self.remerge();
        if self.load_failed[scope.index()] {
            return;
        }
        match self.persist(scope) {
            Ok(()) => self.modified[scope.index()] = Modified::default(),
            Err(err) => self.record(scope, err),
        }
    }

    /// Set (or with `None` remove) one top-level global setting and write it.
    pub fn set_global(&mut self, field: &str, value: Option<JsonValue>) {
        match value {
            Some(val) => self.global.insert(field.to_string(), val),
            None => self.global.remove(field),
        };
        self.modified[0].mark(field, None);
        self.save(Scope::Global);
    }

    /// Set (or remove) `field.key` in global settings, merging only that key.
    pub fn set_global_nested(&mut self, field: &str, key: &str, value: Option<JsonValue>) {
        self.patch_global_object(field, &[(key, value)]);
    }

    /// Merge each patched key into the file's current `field` object and write it.
    pub fn patch_global_object(&mut self, field: &str, patch: &[(&str, Option<JsonValue>)]) {
        let mut current = match self.global.get(field) {
            Some(JsonValue::Object(map)) => map.clone(),
            _ => JsonMap::new(),
        };
        for (key, value) in patch {
            match value {
                Some(val) => current.insert((*key).to_string(), val.clone()),
                None => current.remove(key),
            };
            self.modified[0].mark(field, Some(key));
        }
        self.global.insert(field.to_string(), JsonValue::Object(current));
        self.save(Scope::Global);
    }

    pub fn set_model_thinking_level(&mut self, provider: &str, model_id: &str, level: &str) {
        let mut levels = match self.global.get("modelThinkingLevels") {
            Some(JsonValue::Object(map)) => map.clone(),
            _ => JsonMap::new(),
        };
        levels.insert(format!("{provider}/{model_id}"), level.into());
        self.set_global("modelThinkingLevels", Some(JsonValue::Object(levels)));
    }

    pub fn remove_model_thinking_level(&mut self, provider: &str, model_id: &str) {
        let Some(JsonValue::Object(levels)) = self.global.get("modelThinkingLevels") else {
            return;
        };
        let mut levels = levels.clone();
        levels.remove(&format!("{provider}/{model_id}"));
        let value = (!levels.is_empty()).then_some(JsonValue::Object(levels));
        self.set_global("modelThinkingLevels", value);
    }

    /// Set (or remove) one project setting; refused when not trusted.
    pub fn set_project(&mut self, field: &str, value: Option<JsonValue>) -> Result<(), String> {
        if !self.project_trusted {
            return Err("Project is not trusted; refusing to write project settings".into());
        }
        match value {
            Some(val) => self.project.insert(field.to_string(), val),
            None => self.project.remove(field),
        };
        self.modified[1].mark(field, None);
        self.save(Scope::Project);
        Ok(())
    }

    fn get(&self, field: &str) -> Option<&JsonValue> {
        self.settings.get(field).filter(|val| !val.is_null())
    }

    fn nested(&self, field: &str, key: &str) -> Option<&JsonValue> {
        self.get(field)?
            .as_object()?
            .get(key)
            .filter(|val| !val.is_null())
    }

    fn truthy(value: Option<&JsonValue>) -> Option<&JsonValue> {
        value.filter(|val| jsrt::value::truthy(Some(val)))
    }

    pub fn steering_mode(&self) -> JsonValue {
        Self::truthy(self.get("steeringMode"))
            .cloned()
            .unwrap_or_else(|| crate::keys::QUEUE_ONE_AT_A_TIME.into())
    }

    pub fn follow_up_mode(&self) -> JsonValue {
        Self::truthy(self.get("followUpMode"))
            .cloned()
            .unwrap_or_else(|| crate::keys::QUEUE_ONE_AT_A_TIME.into())
    }

    pub fn theme_setting(&self) -> Option<String> {
        self.get("theme")?.as_str().map(str::to_string)
    }

    /// A fixed theme name; slash-separated automatic theme settings are not one.
    pub fn theme(&self) -> Option<String> {
        self.theme_setting().filter(|name| !name.contains('/'))
    }

    pub fn transport(&self) -> JsonValue {
        self.get("transport").cloned().unwrap_or_else(|| "auto".into())
    }

    pub fn default_provider(&self) -> Option<JsonValue> {
        self.settings.get("defaultProvider").cloned()
    }

    pub fn default_model(&self) -> Option<JsonValue> {
        self.settings.get("defaultModel").cloned()
    }

    pub fn compaction_enabled(&self) -> JsonValue {
        self.nested("compaction", "enabled")
            .cloned()
            .unwrap_or(JsonValue::Bool(true))
    }

    pub fn retry_settings(&self) -> JsonValue {
        let or = |key: &str, default: JsonValue| {
            self.nested("retry", key).cloned().unwrap_or(default)
        };
        let mut out = JsonMap::new();
        out.insert("enabled".into(), or("enabled", JsonValue::Bool(true)));
        out.insert("maxRetries".into(), or("maxRetries", JsonValue::from(3)));
        out.insert("baseDelayMs".into(), or("baseDelayMs", JsonValue::from(2000)));
        out.insert(
            "maxAgentDelayMs".into(),
            or("maxAgentDelayMs", JsonValue::from(60_000)),
        );
        JsonValue::Object(out)
    }

    pub fn branch_summary_settings(&self) -> JsonValue {
        let or = |key: &str, default: JsonValue| {
            self.nested("branchSummary", key).cloned().unwrap_or(default)
        };
        let mut out = JsonMap::new();
        out.insert(
            "reserveTokens".into(),
            or("reserveTokens", JsonValue::from(16_384)),
        );
        out.insert("skipPrompt".into(), or("skipPrompt", JsonValue::Bool(false)));
        JsonValue::Object(out)
    }

    /// `sessionDir` with `~` expanded.
    pub fn session_dir(&self, home: &Path) -> Option<PathBuf> {
        let dir = Self::truthy(self.settings.get("sessionDir"))?.as_str()?;
        Some(expand_tilde(dir, home))
    }

    /// `getLastChangelogVersion` (merged: a project value is seen too).
    pub fn last_changelog_version(&self) -> Option<String> {
        self.settings
            .get("lastChangelogVersion")
            .and_then(JsonValue::as_str)
            .map(str::to_string)
    }

    /// `setLastChangelogVersion`: written to the global settings.
    pub fn set_last_changelog_version(&mut self, version: &str) {
        self.set_global("lastChangelogVersion", Some(version.into()));
    }

    /// Global only: a repository cannot pick its own trust default.
    pub fn default_project_trust(&self) -> &'static str {
        match self.global.get("defaultProjectTrust").and_then(JsonValue::as_str) {
            Some("always") => "always",
            Some("never") => "never",
            _ => "ask",
        }
    }

    /// Global only `claude.apiFallback` (default `true`).
    pub fn claude_api_fallback(&self) -> bool {
        !matches!(
            self.global.get("claude").and_then(|cfg| cfg.get("apiFallback")),
            Some(JsonValue::Bool(false))
        )
    }

    /// Global only `durable.model`: else [`DURABLE_MODEL_DEFAULT`].
    pub fn durable_model(&self) -> String {
        model_ref(self.global.get("durable").and_then(|cfg| cfg.get("model")))
            .unwrap_or_else(|| DURABLE_MODEL_DEFAULT.to_string())
    }

    /// Save `provider/id` as `durable.model`, leaving the other `durable` keys.
    pub fn set_durable_model(&mut self, provider: &str, id: &str) {
        self.set_global_nested(
            "durable",
            "model",
            Some(JsonValue::String(format!("{provider}/{id}"))),
        );
    }
}

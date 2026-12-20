//! Project trust (`trust-manager.ts`, `project-trust.ts`): `<agent>/trust.json`
//! maps canonical directories to `true`/`false`; a decision applies to every
//! directory below it.

use std::fs;
use std::path::{Path, PathBuf};

use ultron_json::{JsonMap, JsonValue};

use crate::json::parse;
use crate::lock::{SYNC, acquire};
use crate::paths::{CONFIG_DIR_NAME, normalize};

const PROJECT_CONFIG_RESOURCES: [&str; 8] = [
    "settings.json",
    "mcp.json",
    "extensions",
    "skills",
    "prompts",
    "themes",
    "SYSTEM.md",
    "APPEND_SYSTEM.md",
];

/// `canonicalizePath(resolvePath(cwd))`.
pub fn normalize_cwd(cwd: &Path) -> PathBuf {
    let absolute = if cwd.is_absolute() {
        cwd.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(cwd)
    };
    let resolved = normalize(&absolute);
    fs::canonicalize(&resolved).unwrap_or(resolved)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustUpdate {
    pub path: PathBuf,
    /// `None` removes the stored decision.
    pub decision: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustOption {
    pub label: String,
    pub trusted: bool,
    pub updates: Vec<TrustUpdate>,
    pub saved_path: Option<PathBuf>,
}

pub fn parent_path(cwd: &Path) -> Option<PathBuf> {
    normalize_cwd(cwd).parent().map(Path::to_path_buf)
}

/// The choices of the trust prompt, in display order.
pub fn trust_options(cwd: &Path, include_session_only: bool) -> Vec<TrustOption> {
    let path = normalize_cwd(cwd);
    let update = |target: &Path, decision| TrustUpdate {
        path: target.to_path_buf(),
        decision,
    };
    let mut options = vec![TrustOption {
        label: "Trust".into(),
        trusted: true,
        updates: vec![update(&path, Some(true))],
        saved_path: Some(path.clone()),
    }];
    if let Some(parent) = parent_path(cwd) {
        options.push(TrustOption {
            label: format!("Trust parent folder ({})", parent.display()),
            trusted: true,
            updates: vec![update(&parent, Some(true)), update(&path, None)],
            saved_path: Some(parent),
        });
    }
    if include_session_only {
        options.push(TrustOption {
            label: "Trust (this session only)".into(),
            trusted: true,
            updates: vec![],
            saved_path: None,
        });
    }
    options.push(TrustOption {
        label: "Do not trust".into(),
        trusted: false,
        updates: vec![update(&path, Some(false))],
        saved_path: Some(path),
    });
    if include_session_only {
        options.push(TrustOption {
            label: "Do not trust (this session only)".into(),
            trusted: false,
            updates: vec![],
            saved_path: None,
        });
    }
    options
}

/// Whether `cwd` has project resources that need trust: a `.pi` entry, or any
/// `.agents/skills` from `cwd` up to the root other than `~/.agents/skills`.
pub fn has_trust_requiring_project_resources(cwd: &Path, home: &Path) -> bool {
    let user_skills = normalize_cwd(home).join(".agents").join("skills");
    let mut dir = normalize_cwd(cwd);
    let config_dir = dir.join(CONFIG_DIR_NAME);
    if PROJECT_CONFIG_RESOURCES
        .iter()
        .any(|entry| config_dir.join(entry).exists())
    {
        return true;
    }
    loop {
        let skills = dir.join(".agents").join("skills");
        if skills != user_skills && skills.exists() {
            return true;
        }
        match dir.parent() {
            Some(parent) => dir = parent.to_path_buf(),
            None => return false,
        }
    }
}

fn nearest_decision(data: &JsonMap, mut dir: PathBuf) -> Option<(PathBuf, bool)> {
    loop {
        if let Some(JsonValue::Bool(decision)) = data.get(&dir.to_string_lossy()) {
            return Some((dir, *decision));
        }
        dir = dir.parent()?.to_path_buf();
    }
}

pub struct ProjectTrustStore {
    path: PathBuf,
}

impl ProjectTrustStore {
    pub fn new(agent_dir: &Path) -> Self {
        let agent_dir = if agent_dir.is_absolute() {
            normalize(agent_dir)
        } else {
            normalize(&std::env::current_dir().unwrap_or_default().join(agent_dir))
        };
        ProjectTrustStore {
            path: crate::paths::AgentPaths::new(agent_dir).trust(),
        }
    }

    fn with_lock<T>(&self, func: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let dir = self.path.parent().expect("trust.json has a parent");
        fs::create_dir_all(dir).map_err(|err| err.to_string())?;
        let mut lock = self.path.as_os_str().to_os_string();
        lock.push(".lock");
        let _lock = acquire(Path::new(&lock), SYNC).map_err(|err| err.to_string())?;
        func()
    }

    fn read(&self) -> Result<JsonMap, String> {
        let display = self.path.display();
        let content = match fs::read_to_string(&self.path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(JsonMap::new()),
            Err(err) => return Err(format!("Failed to read trust store {display}: {err}")),
        };
        let parsed = parse(&content)
            .map_err(|err| format!("Failed to read trust store {display}: {err}"))?;
        let JsonValue::Object(data) = parsed else {
            return Err(format!("Invalid trust store {display}: expected an object"));
        };
        for (key, value) in &data {
            if !(value.is_boolean() || value.is_null()) {
                let shown_key = JsonValue::String(key.clone());
                return Err(format!(
                    "Invalid trust store {display}: value for {shown_key} \
                     must be true, false, or null"
                ));
            }
        }
        Ok(data)
    }

    /// The nearest stored decision at or above `cwd`, with the directory it was
    /// stored for.
    pub fn get_entry(&self, cwd: &Path) -> Result<Option<(PathBuf, bool)>, String> {
        self.with_lock(|| {
            let data = self.read()?;
            Ok(nearest_decision(&data, normalize_cwd(cwd)))
        })
    }

    pub fn get(&self, cwd: &Path) -> Result<Option<bool>, String> {
        Ok(self.get_entry(cwd)?.map(|(_, decision)| decision))
    }

    pub fn set(&self, cwd: &Path, decision: Option<bool>) -> Result<(), String> {
        self.set_many(&[TrustUpdate {
            path: cwd.to_path_buf(),
            decision,
        }])
    }

    /// Apply updates and rewrite the file with sorted keys and trailing newline.
    pub fn set_many(&self, updates: &[TrustUpdate]) -> Result<(), String> {
        self.with_lock(|| {
            let mut data = self.read()?;
            for update in updates {
                let key = normalize_cwd(&update.path).to_string_lossy().into_owned();
                match update.decision {
                    Some(decision) => data.insert(key, decision.into()),
                    None => data.remove(&key),
                };
            }
            let mut keys: Vec<&String> = data.keys().collect();
            jsrt::utf16::sort(&mut keys);
            let sorted: JsonMap = keys
                .into_iter()
                .filter_map(|key| data.get(key).cloned().map(|val| (key.clone(), val)))
                .collect();
            let text = format!("{}\n", jsrt::json::stringify_pretty(&JsonValue::Object(sorted)));
            crate::paths::write_private(&self.path, &text).map_err(|err| err.to_string())
        })
    }
}

/// Outcome of `resolveProjectTrusted` before extensions and the interactive
/// prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustResolution {
    Trusted(bool),
    /// No stored decision and `defaultProjectTrust` is `ask`.
    Ask,
}

/// `resolveProjectTrusted` without project-trust extensions: override, then
/// "nothing to trust", then the stored decision, then `defaultProjectTrust`.
pub fn resolve_project_trusted(
    cwd: &Path,
    home: &Path,
    store: &ProjectTrustStore,
    trust_override: Option<bool>,
    default_project_trust: &str,
) -> Result<TrustResolution, String> {
    if let Some(trusted) = trust_override {
        return Ok(TrustResolution::Trusted(trusted));
    }
    if !has_trust_requiring_project_resources(cwd, home) {
        return Ok(TrustResolution::Trusted(true));
    }
    if let Some(decision) = store.get(cwd)? {
        return Ok(TrustResolution::Trusted(decision));
    }
    Ok(match default_project_trust {
        "always" => TrustResolution::Trusted(true),
        "never" => TrustResolution::Trusted(false),
        _ => TrustResolution::Ask,
    })
}

/// Set (`1` or `0`) in a session worker's environment by `--approve` /
/// `--no-approve` (`-a` / `-na`).
pub const TRUST_OVERRIDE_ENV: &str = "__ULTRON_PROJECT_TRUST";

/// `workerProjectTrusted`: whether a session worker loads the project's
/// settings and resources. Fails closed if the trust store cannot be read.
pub fn worker_project_trusted(cwd: &Path, agent_dir: &Path, home: &Path) -> bool {
    match std::env::var(TRUST_OVERRIDE_ENV).as_deref() {
        Ok("1") => return true,
        Ok("0") => return false,
        _ => {}
    }
    if !has_trust_requiring_project_resources(cwd, home) {
        return true;
    }
    match ProjectTrustStore::new(agent_dir).get(cwd) {
        Ok(Some(decision)) => return decision,
        Ok(None) => {}
        Err(error) => {
            eprintln!("Warning: project not trusted, the trust store could not be read: {error}");
            return false;
        }
    }
    crate::settings::SettingsManager::create(cwd, agent_dir, false).default_project_trust()
        != "never"
}

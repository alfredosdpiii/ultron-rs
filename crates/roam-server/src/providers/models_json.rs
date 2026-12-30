//! Atomic `models.json` ownership, ETag/mtime/generation invalidation, and schema parsing.

use super::types::{ModelCapabilities, ModelCatalogEntry, ModelCostInfo, ModelSource, ProviderError, ProviderKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

pub const MODELS_JSON_FILENAME: &str = "models.json";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsJsonProviderOverride {
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsJsonModelEntry {
    pub id: String,
    pub provider_kind: ProviderKind,
    pub display_name: String,
    #[serde(default = "default_context_window")]
    pub context_window: u32,
    #[serde(default = "default_max_output")]
    pub max_output_tokens: u32,
    #[serde(default)]
    pub cost: ModelCostInfo,
    #[serde(default)]
    pub capabilities: ModelCapabilities,
    #[serde(default)]
    pub endpoint_override: Option<String>,
}

fn default_context_window() -> u32 {
    128_000
}

fn default_max_output() -> u32 {
    8_192
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsJsonFile {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default)]
    pub providers: BTreeMap<String, ModelsJsonProviderOverride>,
    #[serde(default)]
    pub models: Vec<ModelsJsonModelEntry>,
}

fn default_schema_version() -> u32 {
    1
}

impl Default for ModelsJsonFile {
    fn default() -> Self {
        Self {
            version: default_schema_version(),
            providers: BTreeMap::new(),
            models: Vec::new(),
        }
    }
}

impl ModelsJsonFile {
    pub fn to_catalog_entries(&self) -> Vec<ModelCatalogEntry> {
        self.models
            .iter()
            .map(|entry| {
                let provider_override = self.providers.get(entry.provider_kind.slug());
                let endpoint = entry
                    .endpoint_override
                    .clone()
                    .or_else(|| provider_override.and_then(|p| p.base_url.clone()));
                ModelCatalogEntry {
                    id: entry.id.clone(),
                    provider_kind: entry.provider_kind,
                    display_name: entry.display_name.clone(),
                    context_window: entry.context_window,
                    max_output_tokens: entry.max_output_tokens,
                    cost: entry.cost.clone(),
                    capabilities: entry.capabilities.clone(),
                    endpoint_override: endpoint,
                    source: ModelSource::ModelsJson,
                }
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsJsonSnapshot {
    pub generation: u64,
    pub etag: String,
    pub mtime_ms: u64,
    pub file: ModelsJsonFile,
}

#[derive(Debug)]
struct StoreState {
    generation: u64,
    etag: String,
    mtime_ms: u64,
    file: ModelsJsonFile,
}

/// Owns `<data_dir>/models.json` with atomic `rustix::fs::rename` writes and ETag/mtime invalidation.
pub struct ModelsJsonStore {
    path: PathBuf,
    state: Mutex<StoreState>,
}

impl ModelsJsonStore {
    pub fn open(data_dir: &Path) -> Result<Self, ProviderError> {
        fs::create_dir_all(data_dir).map_err(|e| ProviderError::ModelsJson(format!("create data dir failed: {e}")))?;
        let path = data_dir.join(MODELS_JSON_FILENAME);
        let (file, etag, mtime_ms) = if path.exists() {
            read_models_file(&path)?
        } else {
            let empty = ModelsJsonFile::default();
            let etag = compute_etag(&empty)?;
            (empty, etag, 0)
        };
        Ok(Self {
            path,
            state: Mutex::new(StoreState {
                generation: 1,
                etag,
                mtime_ms,
                file,
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn snapshot(&self) -> Result<ModelsJsonSnapshot, ProviderError> {
        let guard = self
            .state
            .lock()
            .map_err(|_| ProviderError::ModelsJson("models.json lock poisoned".to_owned()))?;
        Ok(ModelsJsonSnapshot {
            generation: guard.generation,
            etag: guard.etag.clone(),
            mtime_ms: guard.mtime_ms,
            file: guard.file.clone(),
        })
    }

    /// Atomically writes `file` to `<data_dir>/models.json` via same-dir temp file + `rustix::fs::rename`
    /// and bumps `generation` whenever content changes.
    pub fn write(&self, file: ModelsJsonFile) -> Result<ModelsJsonSnapshot, ProviderError> {
        let bytes = serde_json::to_vec_pretty(&file)
            .map_err(|e| ProviderError::ModelsJson(format!("serialize models.json failed: {e}")))?;
        let new_etag = hash_bytes(&bytes);
        atomic_write_bytes(&self.path, &bytes)?;
        let mtime_ms = file_mtime_ms(&self.path);

        let mut guard = self
            .state
            .lock()
            .map_err(|_| ProviderError::ModelsJson("models.json lock poisoned".to_owned()))?;
        if guard.etag != new_etag {
            guard.generation = guard.generation.saturating_add(1);
        }
        guard.etag = new_etag;
        guard.mtime_ms = mtime_ms;
        guard.file = file;
        Ok(ModelsJsonSnapshot {
            generation: guard.generation,
            etag: guard.etag.clone(),
            mtime_ms: guard.mtime_ms,
            file: guard.file.clone(),
        })
    }

    /// Reloads from disk if ETag or mtime changed; returns `(snapshot, changed)`.
    pub fn reload_if_changed(&self) -> Result<(ModelsJsonSnapshot, bool), ProviderError> {
        let (file, etag, mtime_ms) = if self.path.exists() {
            read_models_file(&self.path)?
        } else {
            let empty = ModelsJsonFile::default();
            let etag = compute_etag(&empty)?;
            (empty, etag, 0)
        };

        let mut guard = self
            .state
            .lock()
            .map_err(|_| ProviderError::ModelsJson("models.json lock poisoned".to_owned()))?;
        let changed = guard.etag != etag || guard.mtime_ms != mtime_ms;
        if changed {
            guard.generation = guard.generation.saturating_add(1);
            guard.etag = etag;
            guard.mtime_ms = mtime_ms;
            guard.file = file;
        }
        Ok((
            ModelsJsonSnapshot {
                generation: guard.generation,
                etag: guard.etag.clone(),
                mtime_ms: guard.mtime_ms,
                file: guard.file.clone(),
            },
            changed,
        ))
    }
}

fn read_models_file(path: &Path) -> Result<(ModelsJsonFile, String, u64), ProviderError> {
    let bytes = fs::read(path).map_err(|e| ProviderError::ModelsJson(format!("read models.json failed: {e}")))?;
    let file: ModelsJsonFile = serde_json::from_slice(&bytes)
        .map_err(|e| ProviderError::ModelsJson(format!("parse models.json failed: {e}")))?;
    let etag = hash_bytes(&bytes);
    let mtime_ms = file_mtime_ms(path);
    Ok((file, etag, mtime_ms))
}

fn compute_etag(file: &ModelsJsonFile) -> Result<String, ProviderError> {
    let bytes = serde_json::to_vec_pretty(file)
        .map_err(|e| ProviderError::ModelsJson(format!("serialize models.json failed: {e}")))?;
    Ok(hash_bytes(&bytes))
}

fn hash_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn file_mtime_ms(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn atomic_write_bytes(target: &Path, bytes: &[u8]) -> Result<(), ProviderError> {
    let parent = target
        .parent()
        .ok_or_else(|| ProviderError::ModelsJson("models.json path has no parent directory".to_owned()))?;
    let mut rand_bytes = [0u8; 8];
    getrandom::fill(&mut rand_bytes)
        .map_err(|e| ProviderError::ModelsJson(format!("random temp suffix failed: {e}")))?;
    let suffix = u64::from_le_bytes(rand_bytes);
    let tmp_path = parent.join(format!(".models.json.tmp.{suffix:016x}"));
    let mut file = File::create(&tmp_path)
        .map_err(|e| ProviderError::ModelsJson(format!("create temp models.json failed: {e}")))?;
    file.write_all(bytes)
        .map_err(|e| ProviderError::ModelsJson(format!("write temp models.json failed: {e}")))?;
    file.sync_all()
        .map_err(|e| ProviderError::ModelsJson(format!("sync temp models.json failed: {e}")))?;
    drop(file);
    rustix::fs::rename(&tmp_path, target).map_err(|e| match fs::remove_file(&tmp_path) {
        Ok(()) => ProviderError::ModelsJson(format!("atomic rename models.json failed: {e}")),
        Err(rm_err) => ProviderError::ModelsJson(format!(
            "atomic rename models.json failed: {e}; cleanup failed: {rm_err}"
        )),
    })
}

use super::types::{ImageBlobRef, ModelCallError, ModelCallRecord, ModelCallStatus, ModelEndpointSpec};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredBlob {
    pub sha256: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BlobMeta {
    sha256: String,
    mime_type: String,
    byte_len: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordsFile {
    records: BTreeMap<String, ModelCallRecord>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelsFile {
    models: BTreeMap<String, ModelEndpointSpec>,
}

#[derive(Debug)]
pub struct ModelCallStore {
    root_dir: PathBuf,
    blobs_dir: PathBuf,
    records_path: PathBuf,
    models_path: PathBuf,
    records: BTreeMap<String, ModelCallRecord>,
    models: BTreeMap<String, ModelEndpointSpec>,
}

fn load_records(path: &Path) -> Result<BTreeMap<String, ModelCallRecord>, ModelCallError> {
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let raw = fs::read_to_string(path).map_err(|e| ModelCallError::StorageIo(e.to_string()))?;
    let parsed: RecordsFile =
        serde_json::from_str(&raw).map_err(|e| ModelCallError::StorageIo(format!("corrupt records.json: {e}")))?;
    Ok(parsed.records)
}

fn load_models(path: &Path) -> Result<BTreeMap<String, ModelEndpointSpec>, ModelCallError> {
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let raw = fs::read_to_string(path).map_err(|e| ModelCallError::StorageIo(e.to_string()))?;
    let parsed: ModelsFile =
        serde_json::from_str(&raw).map_err(|e| ModelCallError::StorageIo(format!("corrupt models.json: {e}")))?;
    Ok(parsed.models)
}

fn recover_interrupted_records(records: &mut BTreeMap<String, ModelCallRecord>) -> bool {
    let mut recovered = false;
    for rec in records.values_mut() {
        if matches!(rec.status, ModelCallStatus::Pending | ModelCallStatus::Running) {
            rec.status = ModelCallStatus::Failed;
            rec.error_code = Some("interrupted_by_restart".to_owned());
            rec.error_message = Some("server restarted while model call was in flight".to_owned());
            recovered = true;
        }
    }
    recovered
}

impl ModelCallStore {
    pub fn open(base_dir: &Path) -> Result<Self, ModelCallError> {
        let root_dir = base_dir.join("model_calls");
        let blobs_dir = root_dir.join("blobs");
        fs::create_dir_all(&blobs_dir).map_err(|e| ModelCallError::StorageIo(e.to_string()))?;

        let records_path = root_dir.join("records.json");
        let models_path = root_dir.join("models.json");
        let mut records = load_records(&records_path)?;
        let recovered = recover_interrupted_records(&mut records);
        let models = load_models(&models_path)?;

        let store = Self {
            root_dir,
            blobs_dir,
            records_path,
            models_path,
            records,
            models,
        };
        if recovered {
            store.persist_records()?;
        }
        Ok(store)
    }

    pub fn upsert_model(&mut self, spec: ModelEndpointSpec) -> Result<ModelEndpointSpec, ModelCallError> {
        self.models.insert(spec.model_id.clone(), spec.clone());
        self.persist_models()?;
        Ok(spec)
    }

    pub fn set_model_enabled(&mut self, model_id: &str, enabled: bool) -> Result<ModelEndpointSpec, ModelCallError> {
        let updated = {
            let Some(model) = self.models.get_mut(model_id) else {
                return Err(ModelCallError::ModelNotFound(model_id.to_owned()));
            };
            model.enabled = enabled;
            model.clone()
        };
        self.persist_models()?;
        Ok(updated)
    }

    pub fn get_model(&self, model_id: &str) -> Option<&ModelEndpointSpec> {
        self.models.get(model_id)
    }

    pub fn list_models(&self) -> Vec<ModelEndpointSpec> {
        self.models.values().cloned().collect()
    }

    pub fn get_record(&self, call_id: &str) -> Option<&ModelCallRecord> {
        self.records.get(call_id)
    }

    pub fn list_records(&self, account_id: Option<&str>) -> Vec<ModelCallRecord> {
        self.records
            .values()
            .filter(|rec| account_id.is_none_or(|acc| rec.account_id == acc))
            .cloned()
            .collect()
    }

    pub fn put_record(&mut self, record: ModelCallRecord) -> Result<(), ModelCallError> {
        self.records.insert(record.call_id.clone(), record);
        self.persist_records()
    }

    pub fn put_blob(&self, mime_type: &str, bytes: &[u8]) -> Result<ImageBlobRef, ModelCallError> {
        let sha256 = hex_lower(&Sha256::digest(bytes));
        let data_path = self.blobs_dir.join(format!("{sha256}.bin"));
        let meta_path = self.blobs_dir.join(format!("{sha256}.meta.json"));

        if !data_path.is_file() {
            atomic_write(&self.blobs_dir, &data_path, bytes)?;
        }
        if !meta_path.is_file() {
            let meta = BlobMeta {
                sha256: sha256.clone(),
                mime_type: mime_type.to_owned(),
                byte_len: bytes.len(),
            };
            let meta_bytes = serde_json::to_vec(&meta).map_err(|e| ModelCallError::StorageIo(e.to_string()))?;
            atomic_write(&self.blobs_dir, &meta_path, &meta_bytes)?;
        }

        Ok(ImageBlobRef {
            url_path: format!("/_ultron-roam/model-calls/blobs?sha256={sha256}"),
            sha256,
            mime_type: mime_type.to_owned(),
            byte_len: bytes.len(),
        })
    }

    pub fn get_blob(&self, sha256: &str) -> Result<Option<StoredBlob>, ModelCallError> {
        if !is_valid_sha256_hex(sha256) {
            return Err(ModelCallError::InvalidRequest(
                "sha256 must be 64 lowercase hex characters".to_owned(),
            ));
        }
        let data_path = self.blobs_dir.join(format!("{sha256}.bin"));
        let meta_path = self.blobs_dir.join(format!("{sha256}.meta.json"));
        if !data_path.is_file() || !meta_path.is_file() {
            return Ok(None);
        }
        let meta_raw = fs::read_to_string(&meta_path).map_err(|e| ModelCallError::StorageIo(e.to_string()))?;
        let meta: BlobMeta = serde_json::from_str(&meta_raw)
            .map_err(|e| ModelCallError::StorageIo(format!("corrupt blob metadata: {e}")))?;
        let bytes = fs::read(&data_path).map_err(|e| ModelCallError::StorageIo(e.to_string()))?;
        Ok(Some(StoredBlob {
            sha256: meta.sha256,
            mime_type: meta.mime_type,
            bytes,
        }))
    }

    fn persist_records(&self) -> Result<(), ModelCallError> {
        let payload = serde_json::to_vec_pretty(&RecordsFile {
            records: self.records.clone(),
        })
        .map_err(|e| ModelCallError::StorageIo(e.to_string()))?;
        atomic_write(&self.root_dir, &self.records_path, &payload)
    }

    fn persist_models(&self) -> Result<(), ModelCallError> {
        let payload = serde_json::to_vec_pretty(&ModelsFile {
            models: self.models.clone(),
        })
        .map_err(|e| ModelCallError::StorageIo(e.to_string()))?;
        atomic_write(&self.root_dir, &self.models_path, &payload)
    }
}

fn atomic_write(dir: &Path, target: &Path, bytes: &[u8]) -> Result<(), ModelCallError> {
    let mut tmp = NamedTempFile::new_in(dir).map_err(|e| ModelCallError::StorageIo(e.to_string()))?;
    tmp.write_all(bytes)
        .map_err(|e| ModelCallError::StorageIo(e.to_string()))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| ModelCallError::StorageIo(e.to_string()))?;
    let temp_path = tmp.into_temp_path();
    rustix::fs::rename(temp_path.to_path_buf(), target)
        .map_err(|e| ModelCallError::StorageIo(format!("atomic rename failed: {e}")))?;
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

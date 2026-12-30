//! Atomic durable persistence for child-agent lineage and result references.

use super::types::{ChildDelegationError, ChildrenStoreSnapshot};
use rustix::fs::rename as atomic_rename;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const STORE_SCHEMA_VERSION: u32 = 1;
const STORE_FILENAME: &str = "children-delegation.json";
static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub struct ChildDelegationStore {
    path: PathBuf,
}

impl ChildDelegationStore {
    pub fn open(data_dir: &Path) -> Result<Self, ChildDelegationError> {
        let server_dir = data_dir.join("server");
        fs::create_dir_all(&server_dir)
            .map_err(|err| ChildDelegationError::StorageIo(format!("create server dir: {err}")))?;
        Ok(Self {
            path: server_dir.join(STORE_FILENAME),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<ChildrenStoreSnapshot, ChildDelegationError> {
        if !self.path.exists() {
            return Ok(ChildrenStoreSnapshot {
                version: STORE_SCHEMA_VERSION,
                ..ChildrenStoreSnapshot::default()
            });
        }
        let raw =
            fs::read(&self.path).map_err(|err| ChildDelegationError::StorageIo(format!("read snapshot: {err}")))?;
        let mut snap: ChildrenStoreSnapshot = serde_json::from_slice(&raw)
            .map_err(|err| ChildDelegationError::StorageIo(format!("parse snapshot: {err}")))?;
        if snap.version == 0 {
            snap.version = STORE_SCHEMA_VERSION;
        }
        Ok(snap)
    }

    pub fn save(&self, snapshot: &ChildrenStoreSnapshot) -> Result<(), ChildDelegationError> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| ChildDelegationError::StorageIo("snapshot path has no parent".to_owned()))?;
        fs::create_dir_all(parent)
            .map_err(|err| ChildDelegationError::StorageIo(format!("ensure parent dir: {err}")))?;

        let mut payload = snapshot.clone();
        payload.version = STORE_SCHEMA_VERSION;
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|err| ChildDelegationError::StorageIo(format!("serialize snapshot: {err}")))?;

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".{STORE_FILENAME}.tmp.{}.{seq}", std::process::id());
        let tmp_path = parent.join(tmp_name);

        let write_result = (|| -> Result<(), std::io::Error> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let detail = match fs::remove_file(&tmp_path) {
                Ok(()) => format!("write temp snapshot: {err}"),
                Err(rm_err) => format!("write temp snapshot: {err} (cleanup failed: {rm_err})"),
            };
            return Err(ChildDelegationError::StorageIo(detail));
        }

        if let Err(err) = atomic_rename(&tmp_path, &self.path) {
            let detail = match fs::remove_file(&tmp_path) {
                Ok(()) => format!("atomic rename snapshot: {err}"),
                Err(rm_err) => format!("atomic rename snapshot: {err} (cleanup failed: {rm_err})"),
            };
            return Err(ChildDelegationError::StorageIo(detail));
        }
        Ok(())
    }
}

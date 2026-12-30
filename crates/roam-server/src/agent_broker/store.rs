//! Atomic durable persistence for agent network memberships, inbox settings, and messages.

use super::types::{AgentBrokerError, BrokerStoreSnapshot};
use rustix::fs::rename as atomic_rename;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const STORE_SCHEMA_VERSION: u32 = 1;
const STORE_FILENAME: &str = "agent-broker.json";
static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub struct AgentBrokerStore {
    path: PathBuf,
}

impl AgentBrokerStore {
    pub fn open(data_dir: &Path) -> Result<Self, AgentBrokerError> {
        let server_dir = data_dir.join("server");
        fs::create_dir_all(&server_dir)
            .map_err(|err| AgentBrokerError::StorageIo(format!("create server dir: {err}")))?;
        Ok(Self {
            path: server_dir.join(STORE_FILENAME),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<BrokerStoreSnapshot, AgentBrokerError> {
        if !self.path.exists() {
            return Ok(BrokerStoreSnapshot {
                version: STORE_SCHEMA_VERSION,
                ..BrokerStoreSnapshot::default()
            });
        }
        let raw =
            fs::read(&self.path).map_err(|err| AgentBrokerError::StorageIo(format!("read broker snapshot: {err}")))?;
        let mut snap: BrokerStoreSnapshot = serde_json::from_slice(&raw)
            .map_err(|err| AgentBrokerError::StorageIo(format!("parse broker snapshot: {err}")))?;
        if snap.version == 0 {
            snap.version = STORE_SCHEMA_VERSION;
        }
        Ok(snap)
    }

    pub fn save(&self, snapshot: &BrokerStoreSnapshot) -> Result<(), AgentBrokerError> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| AgentBrokerError::StorageIo("broker snapshot path has no parent".to_owned()))?;
        fs::create_dir_all(parent).map_err(|err| AgentBrokerError::StorageIo(format!("ensure broker dir: {err}")))?;

        let mut payload = snapshot.clone();
        payload.version = STORE_SCHEMA_VERSION;
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|err| AgentBrokerError::StorageIo(format!("serialize broker snapshot: {err}")))?;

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
            // Best-effort cleanup of the unlinked temp file on write failure.
            let _ = fs::remove_file(&tmp_path);
            return Err(AgentBrokerError::StorageIo(format!("write tmp broker snapshot: {err}")));
        }

        atomic_rename(&tmp_path, &self.path).map_err(|err| {
            // Best-effort cleanup of the temp file if atomic rename fails.
            let _ = fs::remove_file(&tmp_path);
            AgentBrokerError::StorageIo(format!("atomic rename broker snapshot: {err}"))
        })?;
        Ok(())
    }
}

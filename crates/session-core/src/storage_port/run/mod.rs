//! Harness operation journal on lane `main` over `&dyn SessionStoragePort`.

use super::ns::{BRANCH_TIP, LANE_CONFIG, LANE_STATE};
use super::{MAIN_LANE, SessionStoragePort, StorageWriteOp};
use serde_json::{Value, json};

mod journal;
pub mod summary;

pub use super::journal_adapter::{FrameEncoder, OpAt, default_settings, lane_config, stream_options};
pub use journal::{PortOpenCompaction, PortRun};

pub(super) fn retry_policy() -> Value {
    json!({"maxAttempts": 4, "baseDelayMs": 2000, "maxAgentDelayMs": 60000})
}

fn idle_lane() -> Value {
    json!({"currentOperationId": null, "lastOperationId": null, "inbox": []})
}

/// Prepare lane `main` for a run and return the configuration it runs with.
pub fn ensure_main_lane(storage: &dyn SessionStoragePort, wanted: &Value) -> Result<Value, String> {
    let stored = storage.value(LANE_CONFIG, MAIN_LANE).map_err(|e| e.to_string())?;
    let has_tip = storage.branch_tip(MAIN_LANE).map_err(|e| e.to_string())?.is_some();
    match stored {
        None => {
            let mut writes = Vec::new();
            if !has_tip {
                writes.push(StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, Value::Null));
            }
            writes.push(StorageWriteOp::set_value(LANE_CONFIG, MAIN_LANE, wanted.clone()));
            writes.push(StorageWriteOp::set_value(LANE_STATE, MAIN_LANE, idle_lane()));
            storage.commit(&writes).map_err(|e| e.to_string())?;
            Ok(wanted.clone())
        }
        Some(stored) => {
            let mut config = stored.clone();
            config["activeToolNames"] = wanted["activeToolNames"].clone();
            if config != stored {
                storage
                    .commit(&[StorageWriteOp::set_value(LANE_CONFIG, MAIN_LANE, config.clone())])
                    .map_err(|e| e.to_string())?;
            }
            Ok(config)
        }
    }
}

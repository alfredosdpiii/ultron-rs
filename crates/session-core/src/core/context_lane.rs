//! Model-owned context on the root lane (`ctx.*` and collapse on return, `kernel_apis::context_control`): the
//! branch it reads and appends to is the session's `main` branch.
//!
//! An entry appended while a run is in progress waits for the run's next boundary, as TypeScript's
//! `lane.appendCustomEntry` does (a pending entry with a `write` inbox item): a note placed between a tool call and
//! its result would break the pair the provider needs. It waits durably, as a session value keyed by its entry id (a
//! UUIDv7, so keys sort in append order), and is placed with the next generation's `assistant.ready` transaction or
//! at the run's end; a worker that died with entries waiting places them when the session opens again. Outside a
//! run an entry joins the branch at once.

use super::*;
use crate::storage_port::context::EntryProjector;
use kernel_apis::context_control::{CONTEXT_NOTE_CUSTOM_TYPE, ContextBranches, project_note};

/// Custom entries waiting for the running turn's next boundary: `{customType, data}` by entry id.
pub const CONTEXT_PENDING: &str = "ultron.context.pending";

/// The custom-entry projectors of the root lane's context (`CONTEXT_ENTRY_PROJECTORS`): notes.
pub(super) const PROJECTORS: &[(&str, EntryProjector)] = &[(CONTEXT_NOTE_CUSTOM_TYPE, project_note)];

pub(super) struct RootBranches {
    session: SharedSessionStorage,
    /// A run is in progress: appends wait for its next boundary. Held while an append or a placement commits, so
    /// an append never lands between the placed entries.
    running: Mutex<bool>,
}

fn root_only(lane: &str) -> Result<(), String> {
    if lane == MAIN_LANE {
        Ok(())
    } else {
        Err(format!("ctx edits the root lane's context only (lane {lane})"))
    }
}

/// The waiting entries as writes that place them on the branch after `tip` (and drop them from the waiting
/// values), and the tip after them.
pub(super) fn placement(
    session: &dyn SessionStoragePort,
    tip: Option<String>,
) -> (Vec<StorageWriteOp>, Option<String>) {
    let mut writes = Vec::new();
    let mut tip = tip;
    for waiting in session.scan_values(CONTEXT_PENDING, "").unwrap_or_default() {
        let value = &waiting.value;
        let custom_type = value["customType"].as_str().unwrap_or_default();
        writes.push(StorageWriteOp::custom_entry(
            &waiting.key,
            tip.as_deref(),
            custom_type,
            value.get("data").cloned(),
        ));
        writes.push(StorageWriteOp::delete_value(CONTEXT_PENDING, &waiting.key));
        tip = Some(waiting.key.clone());
    }
    (writes, tip)
}

pub(super) fn pending_count(session: &dyn SessionStoragePort) -> usize {
    session.scan_values(CONTEXT_PENDING, "").unwrap_or_default().len()
}

impl RootBranches {
    pub(super) fn new(session: SharedSessionStorage) -> Self {
        RootBranches {
            session,
            running: Mutex::new(false),
        }
    }

    /// A run starts: appends wait for its boundaries.
    pub(super) fn run_started(&self) {
        *sync::lock(&self.running) = true;
    }

    /// Place every waiting entry at the branch's tip now. `ended`: the run is over, later appends join at once.
    pub(super) fn place(&self, ended: bool) -> Result<(), String> {
        let mut running = sync::lock(&self.running);
        if ended {
            *running = false;
        }
        let tip = self.session.branch_tip(MAIN_LANE).ok().flatten().flatten();
        let (mut writes, placed) = placement(self.session.as_ref(), tip.clone());
        if writes.is_empty() {
            return Ok(());
        }
        if let Some(placed) = placed.filter(|placed| Some(placed) != tip.as_ref()) {
            writes.push(StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, placed.into()));
        }
        self.session.commit(&writes).map(drop).map_err(|err| err.to_string())
    }
}

impl ContextBranches for RootBranches {
    fn entries(&self, lane: &str) -> Result<Vec<Value>, String> {
        root_only(lane)?;
        self.session.branch_entries(MAIN_LANE).map_err(|err| err.to_string())
    }

    fn append_custom(&self, lane: &str, custom_type: &str, data: &Value) -> Result<String, String> {
        root_only(lane)?;
        let running = sync::lock(&self.running);
        let id = self.session.next_id();
        let waiting = json!({"customType": custom_type, "data": data});
        if *running {
            self.session
                .commit(&[StorageWriteOp::set_value(CONTEXT_PENDING, &id, waiting)])
                .map_err(|err| err.to_string())?;
        } else {
            let tip = self.session.branch_tip(MAIN_LANE).ok().flatten().flatten();
            self.session
                .commit(&[
                    StorageWriteOp::custom_entry(&id, tip.as_deref(), custom_type, Some(data.clone())),
                    StorageWriteOp::set_value(BRANCH_TIP, MAIN_LANE, id.clone().into()),
                ])
                .map_err(|err| err.to_string())?;
        }
        Ok(id)
    }

    fn tip_id(&self, lane: &str) -> Result<Option<String>, String> {
        root_only(lane)?;
        Ok(self.session.branch_tip(MAIN_LANE).ok().flatten().flatten())
    }
}

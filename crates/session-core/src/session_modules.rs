//! The session's host-module documents as values of the session itself, as the TypeScript worker keeps them
//! (`createSessionModuleStore(session, name)` at `ultron.module/<name>`: hints, stats, goal, jobs, tool-calls, family,
//! progress, schedules, instances, grants, release-gates, skills; the local services at `ultron.local/<key>`; the
//! memory journal at `ultron.memory.state/root`). Resuming the session restores them, a tree fork copies them, a
//! branch fork starts without them (session-journal's fork projection), and refinements follow the main lane's
//! branch (`mainBranch`).

use crate::json_ext::JsonExt;
use crate::durable_store::SharedSession;
use crate::services::{Branch, BranchSource, SessionDocument, SessionValues};
use std::collections::HashSet;
use std::sync::Arc;

/// A module's document as a session value; a write that changes nothing is not journaled (opening a session
/// re-persists its shell jobs, and the session's place in the resume list follows its last write).
pub struct ModuleDocument(pub SessionDocument);

impl kernel::store::DocumentStore for ModuleDocument {
    fn read(&self) -> Result<Option<ultron_json::JsonValue>, String> {
        kernel::store::DocumentStore::read(&self.0)
    }

    fn write(&self, document: &ultron_json::JsonValue) -> Result<(), String> {
        if kernel::store::DocumentStore::read(&self.0)?.as_ref() == Some(document) {
            return Ok(());
        }
        kernel::store::DocumentStore::write(&self.0, document)
    }
}

/// The shell jobs' journal as the session value `ultron.module/jobs`.
pub struct ModuleJobJournal(pub ModuleDocument);

impl kernel::store::DocumentStore for ModuleJobJournal {
    fn read(&self) -> Result<Option<ultron_json::JsonValue>, String> {
        kernel::store::DocumentStore::read(&self.0)
    }

    fn write(&self, document: &ultron_json::JsonValue) -> Result<(), String> {
        let empty = document.at("jobs").as_array().is_some_and(Vec::is_empty);
        if empty && kernel::store::DocumentStore::read(&self.0)?.is_none() {
            return Ok(());
        }
        kernel::store::DocumentStore::write(&self.0, document)
    }
}

/// The session's values (the actor's open session; writes stop once it is handed to a successor).
pub fn session_values(session: &SharedSession) -> SessionValues {
    SessionValues::shared(session.clone())
}

/// `mainBranch`: the main lane's tip is the anchor of a change, and an anchor applies while it is on the main
/// lane's path.
pub fn main_branch(values: &SessionValues) -> BranchSource {
    let session = values.session().clone();
    Arc::new(move || {
        let session = crate::durable_store::lock(&session);
        let anchor = session.branch_tip(session_journal::run::MAIN_LANE).flatten();
        let on_path: HashSet<String> = session
            .branch_entries(session_journal::run::MAIN_LANE)
            .unwrap_or_default()
            .iter()
            .filter_map(|entry| entry.at("id").as_str().map(str::to_string))
            .collect();
        Branch {
            anchor,
            on_branch: Some(Arc::new(move |anchor: &str| on_path.contains(anchor))),
        }
    })
}

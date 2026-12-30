//! [`Op::ContinueFrom`]: a new session continues an old one by searching its log (crate::continuation).

use super::*;

impl Core {
    pub(super) fn continue_from(&mut self, id: &str) -> Result<Value, String> {
        if self.session.session_id() == id {
            return Err("A session cannot continue itself".into());
        }
        if self
            .session
            .branch_entries(MAIN_LANE)
            .map_err(|err| err.to_string())?
            .iter()
            .any(|entry| entry["type"] == "message")
        {
            return Err("Only a new session can continue another: this one already has messages".into());
        }
        let roots = crate::compose::session_roots(&self.runtime.config, &self.runtime.sessions_dir);
        let (old, name) = crate::storage_port::journal_adapter::find_session_for_continue(&roots, id)?;
        let note = crate::continuation::message(&old, name.as_deref(), jsrt::date::now_ms());
        self.session
            .append_message(MAIN_LANE, note)
            .map_err(|err| err.to_string())?;
        Ok(json!({"session": old.id, "name": name}))
    }
}

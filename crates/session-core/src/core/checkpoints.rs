//! The root lane's working-tree checkpoints (crate::turn_checkpoints) and the file-restoring rewind:
//! [`Op::RestoreFiles`](super::Op::RestoreFiles) writes a checkpoint's files back after saving the current ones as
//! another checkpoint.

use crate::json_ext::JsonExt;
use super::Core;
use crate::durable_store::lock as lock_session;
use crate::turn_checkpoints::TurnCheckpoints;
use delegation::checkpoints::{self as vcs, Checkpoint};
use jsrt::date::now_ms;
use ultron_json::{JsonValue as Value};
use session_journal::checkpoints::{self as stored, RESTORE_PREFIX};

/// A restore while a run streams.
pub const RESTORE_WHILE_STREAMING: &str = "Wait for the current response to finish before restoring files.";
/// A restore inside the shell sandbox.
pub const RESTORE_IN_SANDBOX: &str =
    "Checkpoints are off while the shell sandbox is on (sandbox.mode): their Git would run outside the sandbox.";

impl Core {
    fn checkpoints(&self) -> TurnCheckpoints {
        TurnCheckpoints::of_lane(
            self.session.clone(),
            self.env.cwd.clone(),
            &self.runtime.config.settings,
            &self.lane,
            (self.env.var)("PATH").as_deref(),
        )
    }

    /// Record the working tree for the root turn whose prompt is `prompt_entry` (before the turn runs).
    pub(super) fn checkpoint_turn(&mut self, prompt_entry: &str) {
        self.checkpoints().record("entryId", prompt_entry);
    }

    /// [`Op::Checkpoints`](super::Op::Checkpoints): `{checkpoints: [{key, kind, entryId, commit, createdAt,
    /// skipped?, unchanged?}]}`, oldest first, and whether new ones are recorded.
    pub(super) fn list_checkpoints(&self) -> Value {
        let listed: Vec<Value> = stored::list(&lock_session(&self.session))
            .into_iter()
            .map(|(key, value)| {
                let mut item = json!({
                    "key": key, "kind": value.at("kind"), "entryId": value.at("entryId"), "commit": value.at("commit"),
                    "createdAt": value.at("createdAt"),
                });
                for extra in ["skipped", "unchanged", "restoredTo"] {
                    if !value.at(extra).is_null() {
                        item.set(extra, value.at(extra).clone());
                    }
                }
                item
            })
            .collect();
        json!({"checkpoints": listed, "enabled": self.checkpoints().enabled()})
    }

    /// [`Op::RestoreFiles`](super::Op::RestoreFiles): write the files of checkpoint `key`, else of the checkpoint
    /// that describes entry `entry_id` (its turn's start), back into the working tree. The current files are saved
    /// first as a `restore:` checkpoint on the branch tip, so the restore can be undone the same way.
    pub(super) fn restore_files(&mut self, entry_id: Option<String>, key: Option<String>) -> Result<Value, String> {
        if self.run.is_some() {
            return Err(RESTORE_WHILE_STREAMING.into());
        }
        let checkpoints = self.checkpoints();
        if checkpoints.sandboxed {
            return Err(RESTORE_IN_SANDBOX.into());
        }
        let (key, target) = self.resolve_checkpoint_target(entry_id.as_deref(), key.as_deref())?;
        let restored = vcs::restore(&self.env.cwd, &target, &checkpoints.limits(), checkpoints.jj.as_deref())?;
        if target.vcs == "git" && restored.safety.tree == target.tree {
            return Ok(json!({
                "checkpoint": key, "commit": target.commit, "written": 0, "deleted": 0, "safety": null,
                "message": format!("Files already match checkpoint {}", short_commit(&target.commit)),
            }));
        }
        self.record_and_format_restore(&key, &target, &restored)
    }

    fn resolve_checkpoint_target(
        &self,
        entry_id: Option<&str>,
        key: Option<&str>,
    ) -> Result<(String, Checkpoint), String> {
        let found = {
            let session = lock_session(&self.session);
            match (key, entry_id) {
                (Some(key), _) => session
                    .value(session_journal::ns::CHECKPOINTS, key)
                    .cloned()
                    .map(|value| (key.to_string(), value)),
                (None, Some(entry)) => stored::for_entry(&session, entry),
                (None, None) => return Err("Name a checkpoint or an entry to restore files to".into()),
            }
        };
        let Some((key, value)) = found else {
            return Err(
                "No checkpoint of the files at this point (checkpoints start with the first turn in a Git repository)"
                    .into(),
            );
        };
        if let Some(note) = value.at("skipped").as_str() {
            return Err(format!("The files at this point were not recorded: {note}"));
        }
        let target = Checkpoint::from_json(&value).ok_or("The checkpoint record is incomplete")?;
        Ok((key, target))
    }

    fn record_and_format_restore(
        &self,
        key: &str,
        target: &Checkpoint,
        restored: &vcs::Restored,
    ) -> Result<Value, String> {
        let tip = self.tip();
        let safety_key = format!(
            "{RESTORE_PREFIX}{}",
            session_journal::lock_clock(&lock_session(&self.session).clock()).next_id()
        );
        let mut safety = restored.safety.to_json();
        safety.set("kind", json!("restore"));
        safety.set("entryId", tip.map_or(Value::Null, Value::from));
        safety.set("restoredTo", json!(key));
        safety.set("createdAt", json!(now_ms()));
        stored::put(&mut lock_session(&self.session), &safety_key, safety)?;
        let counts = if target.vcs == "git" {
            format!(
                " ({} written, {} deleted)",
                restored.written.len(),
                restored.deleted.len()
            )
        } else {
            String::new()
        };
        Ok(json!({
            "checkpoint": key, "commit": target.commit, "written": restored.written.len(),
            "deleted": restored.deleted.len(), "safety": {"key": safety_key, "commit": restored.safety.commit},
            "message": format!(
                "Restored files to checkpoint {}{counts}. The files from before are checkpoint {}: restore the current entry in /tree to undo.",
                short_commit(&target.commit),
                short_commit(&restored.safety.commit)
            ),
        }))
    }
}

fn short_commit(commit: &str) -> &str {
    &commit[..commit.len().min(12)]
}

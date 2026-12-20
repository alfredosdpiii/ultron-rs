//! `rlm-child@1` workflow nodes with `worktree=True` / `"auto"` (native-host.ts `workflowTask` with `newWorktree`):
//! each runs as a subagent of the workflow's caller in the subagent host ([`Delegation`]), which creates its
//! worktree when the node starts, runs its setup, commits what it changed when it ends (the result's `worktree`),
//! and lets the caller merge it with `rlm.merge` like any other worktree child.

use crate::host::Delegation;
use crate::json_ext::JsonExt;
use kernel::Signal;
use ultron_json::{JsonMap as Map, JsonValue as Value};

impl Delegation {
    /// Admit a worktree node's child for `lane` (`rlm.spawn(prompt, name=, model=, timeout_ms=, worktree=, **extra)`,
    /// `extra` holding the node's `role`, `contract`, `hop`); its id.
    #[expect(
        clippy::too_many_arguments,
        reason = "internal wiring helper; parameters match distinct caller inputs"
    )]
    pub(crate) fn spawn_worktree_node(
        &self,
        lane: &str,
        name: &str,
        prompt: &str,
        model: Option<&str>,
        timeout_ms: u64,
        worktree: &Value,
        extra: &Map,
    ) -> Result<String, String> {
        let mut kwargs = json!({ "name": name, "timeout_ms": timeout_ms, "worktree": worktree });
        for (key, value) in extra {
            kwargs.set(key, value.clone());
        }
        if let Some(model) = model {
            kwargs.set("model", json!(model));
        }
        let reply = self.handle(
            "rlm.spawn",
            json!({ "prompt": prompt, "kwargs": kwargs }),
            lane,
        )?;
        reply
            .at("rlm_child_id")
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "rlm.spawn returned no child id".to_string())
    }

    /// Wait for the node's child's terminal result (`{status, value?, error?, verdict?, worktree?}`); once `cell` is
    /// aborted the child is cancelled and its cancelled result returned.
    pub(crate) fn worktree_node_result(&self, id: &str, cell: Option<&Signal>) -> Value {
        let ids = [id.to_string()];
        if let Some((_, outcome)) = self.wait_until(&ids, None, cell).pop() {
            return outcome.unwrap_or_else(
                |error| json!({ "status": "failed", "error": error, "verification": "unverified" }),
            );
        }
        let reason = cell
            .and_then(Signal::reason)
            .unwrap_or_else(|| "the calling cell was aborted".into());
        match self.cancel(id, &reason) {
            Ok(result) => result,
            Err(error) => {
                json!({ "status": "cancelled", "error": error, "verification": "unverified" })
            }
        }
    }
}

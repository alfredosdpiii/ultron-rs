//! The agent hub's operations on the session actor (crate::agent_hub): steer, revive and read a subagent.

use crate::json_ext::JsonExt;
use super::*;
use crate::agent_hub::{child_task, child_transcript};

impl Core {
    /// [`Op::SteerAgent`]: the root lane's `agent_message.send` to its child `id`, delivered by steering.
    pub(super) fn steer_agent(&mut self, id: &str, message: &str) -> Result<Value, String> {
        let mut payload = Map::new();
        payload.insert("message".into(), message.into());
        payload.insert("receiver_role".into(), "child".into());
        payload.insert("receiver_id".into(), id.into());
        payload.insert("steer".into(), true.into());
        self.lane
            .stack
            .cell_handler(MAIN_LANE, None)
            .handle("agent_message.send", payload, &kernel::Signal::new())
    }

    /// [`Op::ReviveAgent`]: a subagent its worker's death left `interrupted` runs again from its brief, as a new
    /// subagent of the root (`rlm.spawn` with the same prompt, model, thinking level and timeout).
    pub(super) fn revive_agent(&mut self, id: &str) -> Result<Value, String> {
        let delegation = self.lane.stack.delegation.clone();
        let record = delegation
            .tasks()?
            .into_iter()
            .find(|task| task.at("id").as_str() == Some(id))
            .ok_or_else(|| format!("Unknown subagent {id}"))?;
        let state = record.at("state").as_str().unwrap_or_default();
        if state != "interrupted" {
            return Err(format!(
                "Subagent {id} is {state}: only a subagent its worker left interrupted can be revived"
            ));
        }
        let (_, input, _) = child_task(&self.durable.chat, &lanes::lane_names::child_lane(id))
            .ok_or_else(|| format!("Subagent {id} left no brief to revive it from"))?;
        if input.cwd.is_some() {
            return Err(format!(
                "Subagent {id} worked in its own worktree: start a new one instead"
            ));
        }
        let name = crate::subagents::subagent_name(&self.session, id).unwrap_or_else(|| format!("revived-{id}"));
        let kwargs = revive_spawn_kwargs(name, &input);
        let spawned = delegation.handle(
            "rlm.spawn",
            json!({"prompt": input.prompt, "kwargs": kwargs}),
            MAIN_LANE,
        )?;
        Ok(json!({"id": spawned.at("rlm_child_id"), "revived": id, "name": spawned.at("name")}))
    }

    /// [`Op::AgentTranscript`]: the messages of subagent `id`'s child conversation, and whether it runs.
    pub(super) fn agent_transcript(&mut self, id: &str) -> Result<Value, String> {
        let (messages, busy) = child_transcript(&self.durable.chat, &lanes::lane_names::child_lane(id))
            .ok_or_else(|| format!("No transcript for agent {id}"))?;
        Ok(json!({"id": id, "busy": busy, "messages": messages}))
    }
}

fn revive_spawn_kwargs(name: String, input: &harness::chat::children::ChildInput) -> Map {
    let mut kwargs = Map::new();
    kwargs.insert("name".into(), name.into());
    if let Some(model) = &input.model {
        kwargs.insert("model".into(), format!("{}/{}", model.provider, model.model_id).into());
    }
    if let Some(thinking) = &input.thinking {
        kwargs.insert("thinking".into(), thinking.clone().into());
    }
    if let Some(timeout) = input.timeout_ms {
        kwargs.insert("timeout_ms".into(), timeout.into());
    }
    kwargs
}

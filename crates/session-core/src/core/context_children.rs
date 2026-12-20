//! Model-owned context (`ctx.*`) on every lane, as the TypeScript worker serves it: one `ContextControl` whose
//! host module answers `ctx.*` from any lane's kernel, each lane editing its own conversation branch
//! (`#lane(caller.lane)` in ultron/context-control.ts). The root lane's branch is the session's `main` branch
//! (core::context_lane); a subagent's lane (`ultron.rlm-child.*`, a typed agent's lane, another root
//! conversation's `ultron.conversation.<id>`) is its child conversation in the durable runtime.
//!
//! On a child conversation the branch is the conversation's active entries as Pi entries: each message an entry
//! whose id is the durable entry id (`<id>.<n>` when an entry holds several), a compaction or reset head marker a
//! `compaction` entry, and the context entries `ctx` appends (custom entries) under their own ids. An appended
//! custom entry is a durable write (`ultron.custom`): placed at once when the conversation is idle, else at its
//! running turn's next boundary (TypeScript's `appendCustomEntry` with a `write` inbox item). A note carries its
//! projected message as the entry's model message (`CONTEXT_ENTRY_PROJECTORS`, then `convertToLlm`), and a context
//! edit carries the durable edits (`omit` / `replace` of the targeted entries) that make the conversation's
//! derived context equal `applyContextEdits` of the branch, so the lane's next request, and nothing else, sees it.
//! Collapse on return stays on the root lane, as in TypeScript.

use crate::json_ext::JsonExt;
use super::context_lane::RootBranches;
use crate::durable_store::{SharedSession, lock as lock_session};
use crate::subagents::{CONVERSATION_LANE_PREFIX, DurableChildren};
use durable::{ConversationId, EntryRecord, SubmissionId};
use harness::chat::SubmissionDraft;
use jsrt::sync;
use kernel_apis::ContextControl;
use kernel_apis::context_control::{CONTEXT_NOTE_CUSTOM_TYPE, ContextBranches, project_note};
use ultron_json::{JsonValue as Value};
use session_journal::context::{CONTEXT_EDIT_CUSTOM_TYPE, CONTEXT_OMITTED_CUSTOM_TYPE};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock, Weak};

/// The durable entry kind of a custom entry `ctx` appended to a child conversation.
pub const CUSTOM_KIND: &str = "ultron.custom";

/// The custom entry an `ultron.custom` durable entry stores (as JSON text: a write drops null fields, and an
/// omission is `replacement: null`), with the lane it was appended on.
fn stored_custom(entry: &EntryRecord) -> Option<(String, Value)> {
    if entry.kind != CUSTOM_KIND {
        return None;
    }
    let data = entry.data.as_ref()?;
    let custom: Value = ultron_json::from_json_str(data.at("entry").as_str()?).ok()?;
    Some((data.at("lane").as_str()?.to_string(), custom))
}

/// A child conversation's visible entries as the Pi branch `ContextControl` reads, in append order:
/// `(entry, durable entry id)`. A compaction (or reset) is a `compaction` entry where it was appended, so the window
/// `ctx` edits starts after it and the notes and pins before it are what a compaction cut off.
pub(crate) fn pi_entries(entries: &[EntryRecord]) -> Vec<(Value, u64)> {
    let mut out = Vec::new();
    for entry in entries {
        let id = entry.id.0;
        if let Some((_, custom)) = stored_custom(entry) {
            out.push((custom, id));
            continue;
        }
        if entry.head.is_some() {
            out.push((json!({"id": id.to_string(), "type": "compaction"}), id));
            continue;
        }
        if entry.kind == harness::chat::entries::SYSTEM {
            continue;
        }
        let messages = entry.model.clone().unwrap_or_default();
        let several = messages.len() > 1;
        for (index, message) in messages.into_iter().enumerate() {
            let pi_id = if several {
                format!("{id}.{index}")
            } else {
                id.to_string()
            };
            let timestamp = message.at("timestamp").clone();
            out.push((
                json!({"id": pi_id, "parentId": null, "type": "message", "timestamp": timestamp, "message": message}),
                id,
            ));
        }
    }
    out
}

/// What a new context edit changes, as durable edits: for every placed entry it changes (`durable[i]` the durable
/// entry of `path[i]`), `omit` when nothing of it stays visible, else `replace` with what does, as the model sees it;
/// and for each note still waiting for its turn's boundary (`durable[i]` `None`) that it changes, the index in `path`
/// and the messages the note must carry instead (none: hidden).
pub(crate) struct Translated {
    pub edits: Vec<Value>,
    pub waiting: Vec<(usize, Vec<Value>)>,
}

/// [`Translated`] of `path` (the branch with the new edit appended): `applyContextEdits` over the window after the
/// newest compaction.
pub(crate) fn durable_edits(path: &[Value], durable: &[Option<u64>]) -> Translated {
    let start = path
        .iter()
        .rposition(|entry| entry.at("type").as_str() == Some("compaction"))
        .map_or(0, |i| i + 1);
    let applied = session_journal::context::apply_context_edits_marked(&path[start..]);
    let mut groups: Vec<(u64, bool, Vec<Value>)> = Vec::new();
    let mut waiting = Vec::new();
    for (offset, item) in applied.iter().enumerate() {
        let visible = visible_entry_messages(&item.entry);
        match durable[start + offset] {
            None => {
                if path[start + offset].at("customType").as_str() == Some(CONTEXT_NOTE_CUSTOM_TYPE) && item.changed {
                    waiting.push((start + offset, session_journal::context::convert_to_llm(&visible)));
                }
            }
            Some(target) => push_durable_group(&mut groups, target, item.changed, visible),
        }
    }
    let edits = groups
        .into_iter()
        .filter(|(_, changed, _)| *changed)
        .map(|(target, _, messages)| durable_edit_action(target, &messages))
        .collect();
    Translated { edits, waiting }
}

fn visible_entry_messages(entry: &Value) -> Vec<Value> {
    if entry.at("customType").as_str() == Some(CONTEXT_OMITTED_CUSTOM_TYPE) {
        return Vec::new();
    }
    match entry.at("type").as_str() {
        Some("message") => vec![entry.at("message").clone()],
        Some("custom") if entry.at("customType").as_str() == Some(CONTEXT_NOTE_CUSTOM_TYPE) => project_note(entry),
        _ => Vec::new(),
    }
}

fn push_durable_group(groups: &mut Vec<(u64, bool, Vec<Value>)>, target: u64, changed: bool, visible: Vec<Value>) {
    match groups.last_mut() {
        Some((id, prev_changed, messages)) if *id == target => {
            *prev_changed |= changed;
            messages.extend(visible);
        }
        _ => groups.push((target, changed, visible)),
    }
}

fn durable_edit_action(target: u64, messages: &[Value]) -> Value {
    if messages.is_empty() {
        json!({"target": target, "action": "omit"})
    } else {
        json!({"target": target, "action": "replace",
            "messages": session_journal::context::convert_to_llm(messages)})
    }
}

/// A custom entry appended while its lane's turn ran: its lane, Pi entry and write submission.
struct Queued {
    lane: String,
    entry: Value,
    /// `None`: placed by the harness itself (a trim declining a compaction).
    submission: Option<SubmissionId>,
}

/// The durable write of the custom entry `custom` appended on `lane`, carrying `model` (a note's message).
fn custom_write(lane: &str, custom: &Value, model: Option<Vec<Value>>) -> Value {
    let mut stored = json!({
        "kind": CUSTOM_KIND,
        "data": {"lane": lane, "entry": custom.to_string()},
    });
    if let Some(model) = model.filter(|m| !m.is_empty()) {
        stored.set("model", model.into());
    }
    stored
}

fn initial_custom_write(lane: &str, custom_type: &str, custom: &Value) -> Value {
    if custom_type == CONTEXT_NOTE_CUSTOM_TYPE {
        return custom_write(
            lane,
            custom,
            Some(session_journal::context::convert_to_llm(&project_note(custom))),
        );
    }
    custom_write(lane, custom, None)
}

/// `ctx` on child conversations.
pub(crate) struct ChildContext {
    /// Weak: the runtime's commit observer holds this, and the children hold the runtime.
    children: Weak<DurableChildren>,
    session: SharedSession,
    /// Custom entries appended while their lane's turn ran, until its branch shows them.
    queued: Mutex<Vec<Queued>>,
    /// Where a landed context entry is reported: the module.
    observers: OnceLock<Weak<ContextControl>>,
    /// While `before_compaction` runs for a lane: the writes its entries become, for the harness to place.
    capture: Mutex<Option<(String, Vec<Value>)>>,
}

impl ChildContext {
    pub(crate) fn new(children: Arc<DurableChildren>, session: SharedSession) -> ChildContext {
        ChildContext {
            children: Arc::downgrade(&children),
            session,
            queued: Mutex::new(Vec::new()),
            observers: OnceLock::new(),
            capture: Mutex::new(None),
        }
    }

    pub(crate) fn observe(&self, context: &Arc<ContextControl>) {
        let _ = self.observers.set(Arc::downgrade(context));
    }

    /// A durable entry committed: a context entry of a child lane landed on its branch (`entry_added`).
    pub(crate) fn committed(&self, entry: &EntryRecord) {
        let Some((lane, custom)) = stored_custom(entry) else {
            return;
        };
        let Some(context) = self.context() else {
            return;
        };
        let _ = context.entry_added(&lane, &custom);
    }

    fn context(&self) -> Option<Arc<ContextControl>> {
        self.observers.get()?.upgrade()
    }

    fn lane_of(&self, conversation: ConversationId) -> Option<String> {
        self.children.upgrade()?.lane_of(conversation)
    }

    /// Harness `before_compaction` of a child conversation's blocking threshold compaction (TS `before_compaction`
    /// with reason `threshold`): the writes of the trim that declines it, or none to compact.
    pub(crate) fn before_compaction(&self, conversation: ConversationId, tokens: u64, threshold: u64) -> Vec<Value> {
        let (Some(context), Some(lane)) = (self.context(), self.lane_of(conversation)) else {
            return Vec::new();
        };
        *sync::lock(&self.capture) = Some((lane.clone(), Vec::new()));
        let tokens = i64::try_from(tokens).unwrap_or(i64::MAX);
        let threshold = i64::try_from(threshold).unwrap_or(i64::MAX);
        let declined = context.before_compaction(&lane, "threshold", tokens, Some(threshold), 0);
        let captured = sync::lock(&self.capture).take().map_or_else(Vec::new, |(_, writes)| writes);
        if declined == Ok(true) { captured } else { Vec::new() }
    }

    /// Harness `transform_context` of a child conversation's request: after a compaction summary, the notes and
    /// pinned items it cut off (lanes that used ctx only), as the user message `convertToLlm` makes of the custom one.
    pub(crate) fn transform_request(&self, conversation: ConversationId, messages: &mut Vec<ai::Message>) {
        let (Some(context), Some(lane)) = (self.context(), self.lane_of(conversation)) else {
            return;
        };
        let Some(summary) = self.summary_of(conversation) else {
            return;
        };
        let Some(index) = messages.iter().position(|m| *m == summary) else {
            return;
        };
        let marker = [json!({"role": "compactionSummary"})];
        let Ok(Some(with)) = context.transform_context(&lane, &marker) else {
            return;
        };
        let Some(kept) = with.get(1) else {
            return;
        };
        let converted = session_journal::context::convert_to_llm(std::slice::from_ref(kept));
        if let Some(message) = converted
            .into_iter()
            .find_map(|m| <ai::Message as ultron_json::JsonDecode>::from_json(&m).ok())
        {
            messages.insert(index + 1, message);
        }
    }

    /// The summary message of a conversation's newest compaction, when its context starts at one.
    fn summary_of(&self, conversation: ConversationId) -> Option<ai::Message> {
        let chat = self.children.upgrade()?.chat()?;
        let view = chat.conversation(conversation).ok()??.context(None).ok()?;
        let head = view.head?;
        if head.kind != harness::chat::entries::COMPACTION {
            return None;
        }
        let message = head.model?.into_iter().next()?;
        ultron_json::JsonDecode::from_json(&message).ok()
    }

    fn conversation(&self, lane: &str) -> Result<harness::chat::Conversation, String> {
        let children = self.children.upgrade().ok_or("ctx: the session is closed")?;
        let chat = children.chat().ok_or("ctx: the durable runtime is not open")?;
        let id = match lane.strip_prefix(CONVERSATION_LANE_PREFIX) {
            Some(id) => id.parse().ok().map(ConversationId),
            None => children.conversation_of_lane(lane),
        }
        .ok_or_else(|| format!("ctx: lane {lane} has no conversation"))?;
        chat.conversation(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("ctx: lane {lane} has no conversation"))
    }

    /// The lane's branch with the durable entry of each, dropping queued entries that landed.
    fn branch(&self, lane: &str) -> Result<(harness::chat::Conversation, Vec<(Value, u64)>), String> {
        let conversation = self.conversation(lane)?;
        let entries = pi_entries(&conversation.entries().map_err(|e| e.to_string())?);
        let landed: HashSet<&str> = entries.iter().filter_map(|(entry, _)| entry.at("id").as_str()).collect();
        sync::lock(&self.queued).retain(|q| !q.entry.at("id").as_str().is_some_and(|id| landed.contains(id)));
        Ok((conversation, entries))
    }

    fn entries(&self, lane: &str) -> Result<Vec<Value>, String> {
        Ok(self.branch(lane)?.1.into_iter().map(|(entry, _)| entry).collect())
    }

    fn append_custom(&self, lane: &str, custom_type: &str, data: &Value) -> Result<String, String> {
        let (id, timestamp) = {
            let session = lock_session(&self.session);
            let id = session_journal::lock_clock(&session.clock()).next_id();
            (id, jsrt::date::now_ms())
        };
        let custom = json!({"id": id, "parentId": null, "type": "custom", "customType": custom_type, "data": data,
            "timestamp": timestamp});
        let (conversation, stored) = self.prepare_custom_write(lane, custom_type, &custom)?;
        let mut queued = sync::lock(&self.queued);
        let submission = match sync::lock(&self.capture).as_mut() {
            Some((capturing, captured)) if capturing == lane => {
                captured.push(stored);
                None
            }
            _ => Some(
                conversation
                    .submit(SubmissionDraft::write(stored))
                    .map_err(|e| e.to_string())?
                    .id,
            ),
        };
        queued.push(Queued {
            lane: lane.to_string(),
            entry: custom,
            submission,
        });
        Ok(id)
    }

    fn prepare_custom_write(
        &self,
        lane: &str,
        custom_type: &str,
        custom: &Value,
    ) -> Result<(harness::chat::Conversation, Value), String> {
        for attempt in 1..=3 {
            let (conversation, entries) = self.branch(lane)?;
            let mut stored = initial_custom_write(lane, custom_type, custom);
            if custom_type != CONTEXT_EDIT_CUSTOM_TYPE {
                return Ok((conversation, stored));
            }
            let (path, durable, submissions) = self.collect_edit_path(lane, entries, custom);
            let translated = durable_edits(&path, &durable);
            if !translated.edits.is_empty() {
                stored.set("edits", translated.edits.into());
            }
            let withdrawn = self.requeue_edited_notes(lane, &conversation, &path, &submissions, translated.waiting)?;
            if withdrawn || attempt == 3 {
                return Ok((conversation, stored));
            }
        }
        unreachable!("loop returns by attempt 3")
    }

    fn collect_edit_path(
        &self,
        lane: &str,
        entries: Vec<(Value, u64)>,
        custom: &Value,
    ) -> (Vec<Value>, Vec<Option<u64>>, Vec<Option<SubmissionId>>) {
        let mut path = Vec::new();
        let mut durable = Vec::new();
        let mut submissions = Vec::new();
        for (entry, target) in entries {
            path.push(entry);
            durable.push(Some(target));
            submissions.push(None);
        }
        for queued in sync::lock(&self.queued).iter().filter(|q| q.lane == lane) {
            path.push(queued.entry.clone());
            durable.push(None);
            submissions.push(queued.submission);
        }
        path.push(custom.clone());
        durable.push(None);
        submissions.push(None);
        (path, durable, submissions)
    }

    fn requeue_edited_notes(
        &self,
        lane: &str,
        conversation: &harness::chat::Conversation,
        path: &[Value],
        submissions: &[Option<SubmissionId>],
        waiting: Vec<(usize, Vec<Value>)>,
    ) -> Result<bool, String> {
        let mut withdrawn = true;
        for (index, model) in waiting {
            let Some(submission) = submissions[index] else {
                continue;
            };
            if !self.abort_submission(conversation, submission)? {
                withdrawn = false;
                continue;
            }
            let again = conversation
                .submit(SubmissionDraft::write(custom_write(lane, &path[index], Some(model))))
                .map_err(|e| e.to_string())?;
            if let Some(queued) = sync::lock(&self.queued)
                .iter_mut()
                .find(|q| q.submission == Some(submission))
            {
                queued.submission = Some(again.id);
            }
        }
        Ok(withdrawn)
    }

    fn abort_submission(
        &self,
        conversation: &harness::chat::Conversation,
        submission: SubmissionId,
    ) -> Result<bool, String> {
        let chat = conversation.chat();
        let aborted = match chat.submission(submission).map_err(|e| e.to_string())? {
            Some(handle) => handle.abort().map_err(|e| e.to_string())?,
            None => harness::chat::SubmissionAbort::NotFound,
        };
        Ok(aborted == harness::chat::SubmissionAbort::Aborted)
    }

    fn tip_id(&self, lane: &str) -> Result<Option<String>, String> {
        Ok(self
            .branch(lane)?
            .1
            .last()
            .and_then(|(entry, _)| entry.at("id").as_str().map(str::to_string)))
    }
}

/// The branches `ctx` edits: the root lane's session branch, every other lane's child conversation.
pub(crate) struct LaneBranches {
    pub root: Arc<RootBranches>,
    pub children: Arc<ChildContext>,
}

impl ContextBranches for LaneBranches {
    fn entries(&self, lane: &str) -> Result<Vec<Value>, String> {
        if lane == session_journal::run::MAIN_LANE {
            self.root.entries(lane)
        } else {
            self.children.entries(lane)
        }
    }

    fn append_custom(&self, lane: &str, custom_type: &str, data: &Value) -> Result<String, String> {
        if lane == session_journal::run::MAIN_LANE {
            self.root.append_custom(lane, custom_type, data)
        } else {
            self.children.append_custom(lane, custom_type, data)
        }
    }

    fn tip_id(&self, lane: &str) -> Result<Option<String>, String> {
        if lane == session_journal::run::MAIN_LANE {
            self.root.tip_id(lane)
        } else {
            self.children.tip_id(lane)
        }
    }
}

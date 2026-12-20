//! The session actor's side of durable turns (crate::turns): starting a turn in the durable runtime, answering a
//! generation's start with the request the TypeScript agent loop would send, noticing the end of a turn, aborting
//! one, and resuming one a dead worker left (projecting onto the transcript what the runtime committed and the
//! transcript had not, then letting the runtime continue).

use crate::json_ext::JsonExt;
use super::*;
use crate::turns::{Answer, Bridge, GenerationStart, Request, StartError, TurnCells, TurnModels};
use agent::AgentToolResult;
use durable::{ROOT_CONVERSATION_ID, SubmissionId, SubmissionStatus};
use harness::chat::{
    AgentChange, ChatHarness, ChatOptions, CompactionPolicy, ModelRef, QueueMode, Settings, SubmissionAbort,
    SubmissionDraft, ToolExecution, WhenBusy,
};
use harness::scheduler::{Cancel, Ctx, Registry};
use session_journal::ns::{OP_META, OP_STATE};
use std::sync::atomic::{AtomicBool, Ordering};

/// A round whose answer the transcript holds: its calls `(id, name)`, and the results reported before a restart.
type HeldRound = (Vec<(String, String)>, Vec<(String, AgentToolResult, bool)>);

/// Generation partials are not committed: the transcript has the progress frames, and a resent request replaces
/// whatever a dead worker was streaming.
const NO_PARTIALS_MS: u64 = 365 * 24 * 3600 * 1000;

/// The durable runtime of one session and what the actor keeps of it.
pub(super) struct Durable {
    pub chat: ChatHarness,
    pub root: harness::chat::Conversation,
    pub bridge: Arc<Bridge>,
    pub auto_retry: Arc<AtomicBool>,
    /// Cancelled when the session closes: idle waiters stop.
    pub stop: Cancel,
    /// The subagents running as child conversations (their usage root follows the root turn).
    pub children: Arc<crate::subagents::DurableChildren>,
}

fn harness_error(error: harness::scheduler::HarnessError) -> String {
    error.to_string()
}

/// Open the durable runtime over the session journal; its turns report to the actor through `tx`.
#[expect(
    clippy::too_many_arguments,
    reason = "internal wiring helper; parameters match distinct caller inputs"
)]
pub(super) fn open_durable(
    session: &SharedSession,
    tx: &Sender<Input>,
    lane: &Lane,
    provider: Arc<Provider>,
    env: &RunEnv,
    keys: &crate::request_keys::Keys,
    queues: Arc<Mutex<Queues>>,
    children: Arc<crate::subagents::DurableChildren>,
    child_context: Arc<super::context_children::ChildContext>,
    image_budget: usize,
) -> Result<Durable, String> {
    let to_actor = Mutex::new(tx.clone());
    let bridge = Bridge::new(Arc::new(move |request| {
        let _ = sync::lock(&to_actor).send(Input::Turn(request));
    }));
    let observed = child_context.clone();
    let committed: crate::turns::Committed = Arc::new(move |entry| observed.committed(entry));
    let storage = crate::durable_store::open(session.clone(), Some(crate::turns::observer(bridge.clone(), committed)))
        .map_err(|e| e.message().to_string())?;
    let auto_retry = Arc::new(AtomicBool::new(true));
    let live = build_live_settings(env, queues, auto_retry.clone());
    let root_session = Arc::new(std::sync::OnceLock::new());
    let child_costs: ChildCosts = Arc::default();
    wire_delegation_hooks(lane, &children, &child_costs);
    let transform = build_child_transform(session, lane, env, children.clone(), child_context.clone());
    let mut options = child_chat_options(
        session,
        lane,
        &children,
        env,
        ChildTurns {
            bridge: bridge.clone(),
            provider,
            keys: keys.clone(),
            root_session: root_session.clone(),
            live,
            charged: Some(child_cost(children.clone(), child_costs)),
            transform: Some(transform),
            image_budget,
            fallback_system: crate::compose::Stack::system,
        },
    );
    options.hooks.before_compaction = Some(Arc::new(move |conversation, tokens, threshold| {
        child_context.before_compaction(conversation, tokens, threshold)
    }));
    let chat = ChatHarness::open(storage, options).map_err(harness_error)?;
    let root = chat.root(None).map_err(harness_error)?;
    let provider_session = chat
        .snapshot(
            &harness::chat::docs::PROVIDER,
            durable::Owner::Conversation(ROOT_CONVERSATION_ID),
        )
        .map_err(harness_error)?
        .and_then(|state| state.at("sessionId").as_str().map(str::to_string))
        .unwrap_or_default();
    let _ = root_session.set(provider_session);
    Ok(Durable {
        chat,
        root,
        bridge,
        auto_retry,
        stop: Cancel::new(),
        children,
    })
}

fn build_live_settings(env: &RunEnv, queues: Arc<Mutex<Queues>>, retry: Arc<AtomicBool>) -> LiveSettings {
    let retry_settings = config::settings::SettingsManager::for_worker(&env.cwd, &env.agent_dir(), &env.home)
        .settings()
        .get("retry")
        .cloned()
        .unwrap_or(Value::Null);
    Arc::new(move |settings: &mut Settings| {
        let (steering, follow_up) = {
            let queues = sync::lock(&queues);
            (queues.steering_all, queues.follow_up_all)
        };
        let mode = |all: bool| if all { QueueMode::All } else { QueueMode::OneAtATime };
        settings.retry = ai::retry::RetryPolicy::from_settings(&retry_settings, retry.load(Ordering::SeqCst));
        settings.steering_mode = mode(steering);
        settings.follow_up_mode = mode(follow_up);
    })
}

fn wire_delegation_hooks(lane: &Lane, children: &Arc<crate::subagents::DurableChildren>, child_costs: &ChildCosts) {
    let (ended_costs, ended_stack) = (child_costs.clone(), Arc::downgrade(&lane.stack));
    lane.stack.delegation.on_task_end(Arc::new(move |task: &Value| {
        let cost = task.at("id").as_str().and_then(|id| sync::lock(&ended_costs).remove(id));
        if let Some(stack) = ended_stack.upgrade()
            && let Some(context) = stack.context.get()
        {
            context.task_ended(task, cost);
        }
    }));
    let (limit_children, limit_stack) = (children.clone(), Arc::downgrade(&lane.stack));
    lane.stack.delegation.set_limit_reason(Arc::new(move |task: &str| {
        let stack = limit_stack.upgrade()?;
        let root = limit_children.usage_root_of_lane(&lanes::lane_names::child_lane(task), &stack.agents);
        stack.usage.turn_budget_exhausted(root.as_deref()).ok().flatten()
    }));
}

fn build_child_transform(
    session: &SharedSession,
    lane: &Lane,
    env: &RunEnv,
    subagents: Arc<crate::subagents::DurableChildren>,
    context: Arc<super::context_children::ChildContext>,
) -> crate::turns::TransformChild {
    let clock = lane::clock_enabled(env).then(|| lane::clock_zone(env));
    let started = lock_session(session).metadata().created_at;
    let footers = (lane.stack.config().result_footer && started > 0).then_some(started);
    Arc::new(move |conversation, messages: &mut Vec<ai::Message>| {
        context.transform_request(conversation, messages);
        let subagent = subagents.lane_of(conversation).is_some_and(|lane| {
            matches!(
                lanes::lane_names::parse_lane(&lane),
                Some(lanes::lane_names::LaneOwner::Child(_))
            )
        });
        if !subagent {
            return;
        }
        if let Some(zone) = &clock {
            add_clock_lines(messages, zone);
        }
        if let Some(started) = footers {
            lane::add_result_footers(messages, started);
        }
    })
}

/// `withClockLines` over a request's messages: a clock line before each user message that opens the conversation or
/// follows a gap (derived from the messages' own timestamps, never stored).
fn add_clock_lines(messages: &mut Vec<ai::Message>, zone: &jsrt::localtime::Zone) {
    let values: Vec<Value> = messages
        .iter()
        .map(|message| match message {
            ai::Message::System(_) => Value::Null,
            message => ultron_json::JsonEncode::to_json(&message),
        })
        .collect();
    for (index, line) in lane::clock_lines_in(&values, zone).into_iter().rev() {
        messages.insert(index, line);
    }
}

/// Model cost reported by each subagent's responses so far, by task id.
type ChildCosts = Arc<Mutex<std::collections::HashMap<String, f64>>>;

/// Adds each subagent response's cost to its task's.
fn child_cost(children: Arc<crate::subagents::DurableChildren>, costs: ChildCosts) -> crate::turns::ChargeTurn {
    Arc::new(move |conversation, message| {
        if conversation != ROOT_CONVERSATION_ID
            && let Some(lane) = children.lane_of(conversation)
            && let Some(lanes::lane_names::LaneOwner::Child(task)) = lanes::lane_names::parse_lane(&lane)
        {
            *sync::lock(&costs).entry(task.to_string()).or_insert(0.0) += message.usage.cost.total;
        }
    })
}

/// Changes the [`Settings`] a durable runtime reads before each generation to what the session sets now.
pub type LiveSettings = Arc<dyn Fn(&mut Settings) + Send + Sync>;

/// What one durable runtime's turns differ in: the native session's (which also runs the root's turns) and an
/// `ultron claude` server's (children only: claude-root's `durable_apis`).
pub struct ChildTurns {
    pub bridge: Arc<Bridge>,
    pub provider: Arc<Provider>,
    pub keys: crate::request_keys::Keys,
    /// The root conversation's provider session ID ([`TurnModels::root_session`]).
    pub root_session: Arc<std::sync::OnceLock<String>>,
    /// Retry and queue modes as the session sets them now.
    pub live: LiveSettings,
    /// Told of every response after the usage ledger charged it.
    pub charged: Option<crate::turns::ChargeTurn>,
    /// Changes a child conversation's request before its image budget applies.
    pub transform: Option<crate::turns::TransformChild>,
    pub image_budget: usize,
    /// A child conversation's system prompt when its lane has none of its own.
    pub fallback_system: fn(&crate::compose::Stack) -> String,
}

/// The chat options of a durable runtime over `session` for `lane`'s stack: the settings (stream options per request,
/// no partials, the root's compactions left to its owner), the models and cells, a child conversation's system
/// prompt, the per-root budget gate and a child conversation's compaction at its threshold. Every model response of
/// any conversation is charged to the usage ledger when it arrives, before the next request is prepared
/// (`recordTurn(usageRootForLane(lane, runId))` in session-worker.ts's `after_response` hook), so per-root turn,
/// token and cost limits count the whole tree and the budget gate sees every response.
pub fn child_chat_options(
    session: &SharedSession,
    lane: &Lane,
    children: &Arc<crate::subagents::DurableChildren>,
    env: &RunEnv,
    turns: ChildTurns,
) -> ChatOptions {
    let ChildTurns {
        bridge,
        provider,
        keys,
        root_session,
        live,
        charged,
        transform,
        image_budget,
        fallback_system,
    } = turns;
    let stream_provider = provider.clone();
    let settings: harness::chat::SettingsSource = Arc::new(move || {
        let mut settings = Settings {
            stream: stream_provider
                .stream_options()
                .and_then(|options| options.as_object().cloned())
                .unwrap_or_default(),
            compaction: CompactionPolicy {
                enabled: false,
                ..CompactionPolicy::default()
            },
            partial_interval_ms: NO_PARTIALS_MS,
            tool_execution: ToolExecution::Parallel,
            follow_up_after_steer: true,
            ..Settings::default()
        };
        live(&mut settings);
        settings
    });
    let catalog_env = env.clone();
    let root_of = usage_root_of(children.clone(), lane.stack.clone());
    let (charge_root, charge_stack) = (root_of.clone(), lane.stack.clone());
    let models = TurnModels {
        bridge: bridge.clone(),
        provider: provider as Arc<dyn agent::StreamFn>,
        resolve: Arc::new(move |provider, id| lane::catalog_model(provider, id, &catalog_env).ok()),
        api_key: keys.request_keys(),
        root_session,
        charge: Some(Arc::new(move |conversation, message| {
            let root = charge_root(conversation);
            let _ = charge_stack.usage.record_turn(
                root.as_deref(),
                Some(message.usage.total_tokens as f64),
                Some(message.usage.cost.total),
            );
            if let Some(charged) = &charged {
                charged(conversation, message);
            }
        })),
        transform_child: Some(Arc::new(move |conversation, messages: &mut Vec<ai::Message>| {
            if let Some(transform) = &transform {
                transform(conversation, messages);
            }
            crate::view_images::apply_image_budget(messages, image_budget);
        })),
        trace: crate::request_trace::RequestTrace::from_env(&*env.var)
            .map(|trace| (trace, lock_session(session).id().to_string())),
    };
    let cells = TurnCells {
        bridge,
        tool: lane.tool.clone(),
        progress: lane.stack.cell_progress.clone(),
        stack: lane.stack.clone(),
        children: children.clone(),
    };
    let (section_children, section_stack) = (children.clone(), lane.stack.clone());
    let sections: harness::chat::SectionSource = Arc::new(move |conversation, _| {
        let mut sections = ai::OrderedMap::new();
        if conversation != ROOT_CONVERSATION_ID {
            let system = section_children
                .lane_of(conversation)
                .and_then(|lane| section_children.system_of(&lane))
                .unwrap_or_else(|| fallback_system(&section_stack));
            sections.insert("system".to_string(), system);
        }
        Ok(sections)
    });
    let mut options = ChatOptions::new(Registry::new(), Arc::new(models), Arc::new(cells));
    options.settings = Some(settings);
    options.sections = Some(sections);
    let gate = super::budget_gate::BudgetGate::new(lane.stack.usage.clone(), lane.stack.stats.clone(), root_of);
    let request_gate = gate.clone();
    options.hooks.gate_request = Some(Arc::new(move |run| request_gate.before_request(run)));
    options.hooks.gate_tool = Some(Arc::new(move |run, call| gate.before_tool(run, call)));
    options.hooks.compaction = Some(Arc::new(|conversation| {
        Some(CompactionPolicy {
            enabled: conversation != ROOT_CONVERSATION_ID,
            background_tokens: 0,
            ..CompactionPolicy::default()
        })
    }));
    options
}

/// The usage root a conversation's model turns are charged to (`usageRootForLane`): the root turn running now for the
/// root conversation, else the child's (crate::subagents::DurableChildren::usage_root).
fn usage_root_of(
    children: Arc<crate::subagents::DurableChildren>,
    stack: Arc<crate::compose::Stack>,
) -> super::budget_gate::RootOf {
    Arc::new(move |conversation| {
        if conversation == ROOT_CONVERSATION_ID {
            children.current_root()
        } else {
            children.usage_root(conversation, &stack.agents)
        }
    })
}

/// The text of a transcript message, for matching a placed user message to its queued item.
fn text_of(message: &Message) -> String {
    message_text(&ultron_json::JsonEncode::to_json(&message))
}

impl Core {
    /// The operation of the run in progress.
    pub(super) fn operation_id(&self) -> Option<String> {
        self.run
            .as_ref()
            .and_then(|run| run.journal.run())
            .map(|run| run.operation_id().to_string())
    }

    /// The submission a queued message is waiting as (request ID `<entry>#<attempt>`): the newest one, and the
    /// attempt a new submission would use.
    fn queued_submission(&self, entry_id: &str) -> (Option<durable::SubmissionRecord>, u64) {
        let mut found = None;
        let mut attempt = 0;
        loop {
            let request = format!("{entry_id}#{attempt}");
            let record = self
                .durable
                .chat
                .commit(|tx| Ok(tx.submission_by_request(ROOT_CONVERSATION_ID, &request)?))
                .ok()
                .flatten();
            match record {
                Some(record) => {
                    found = Some(record);
                    attempt += 1;
                }
                None => return (found, attempt),
            }
        }
    }

    /// Queue every queued message that is not waiting in the runtime's inbox yet (a run is in progress).
    pub(super) fn submit_queued(&mut self) -> Result<(), String> {
        let pending: Vec<Queued> = sync::lock(&self.queues)
            .items
            .iter()
            .filter(|q| q.submission.is_none() && q.kind != QueueKind::NextRun)
            .cloned()
            .collect();
        for queued in pending {
            let id = match self.queued_draft(&queued) {
                Ok(id) => id,
                Err(draft) => self.durable.root.submit(draft).map_err(harness_error)?.id,
            };
            self.mark_submitted(&queued.entry_id, id);
        }
        Ok(())
    }

    /// A queued message's live submission in the runtime (`Ok`), or the draft that submits it (`Err`).
    fn queued_draft(&self, queued: &Queued) -> Result<SubmissionId, SubmissionDraft> {
        let (existing, attempt) = self.queued_submission(&queued.entry_id);
        match existing {
            Some(record) if matches!(record.status, SubmissionStatus::Queued | SubmissionStatus::Placed) => {
                Ok(record.id)
            }
            _ => {
                let when = match queued.kind {
                    QueueKind::Steer => WhenBusy::Steer,
                    QueueKind::FollowUp | QueueKind::NextRun => WhenBusy::FollowUp,
                };
                Err(SubmissionDraft::Input {
                    content: queued.message.at("content").clone(),
                    when_busy: when,
                    request_id: Some(format!("{}#{attempt}", queued.entry_id)),
                })
            }
        }
    }

    fn mark_submitted(&self, entry_id: &str, id: SubmissionId) {
        if let Some(item) = sync::lock(&self.queues)
            .items
            .iter_mut()
            .find(|q| q.entry_id == entry_id)
        {
            item.submission = Some(id);
        }
    }

    /// Move the queued messages the runtime has placed (their submissions are `placed` or `done`) from the queue to
    /// `delivered` for `turn`, and return their entry ids in placement order. Matched by submission, never by text:
    /// two queued messages can say the same thing.
    fn take_placed(&self, turn: u64) -> Vec<String> {
        let waiting: Vec<(String, SubmissionId)> = sync::lock(&self.queues)
            .items
            .iter()
            .filter_map(|q| Some((q.entry_id.clone(), q.submission?)))
            .collect();
        let mut placed: Vec<(Option<durable::EntryId>, String)> = waiting
            .into_iter()
            .filter_map(|(entry_id, submission)| {
                let record = self
                    .durable
                    .chat
                    .commit(|tx| Ok(tx.submission(submission)?))
                    .ok()
                    .flatten()?;
                matches!(record.status, SubmissionStatus::Placed | SubmissionStatus::Done)
                    .then_some((record.entry, entry_id))
            })
            .collect();
        placed.sort();
        let mut queues = sync::lock(&self.queues);
        placed
            .into_iter()
            .filter_map(|(_, entry_id)| {
                let index = queues.items.iter().position(|q| q.entry_id == entry_id)?;
                let mut queued = queues.items.remove(index);
                queued.turn = turn;
                queues.delivered.push(queued);
                Some(entry_id)
            })
            .collect()
    }

    /// Take queued messages back out of the runtime's inbox (an aborted run: they wait for the user again).
    pub(super) fn withdraw_queued(&mut self, ids: &[String]) {
        let withdrawn: Vec<SubmissionId> = {
            let mut queues = sync::lock(&self.queues);
            queues
                .items
                .iter_mut()
                .filter(|q| ids.is_empty() || ids.contains(&q.entry_id))
                .filter_map(|q| q.submission.take())
                .collect()
        };
        for id in withdrawn {
            if let Ok(SubmissionAbort::NotFound) = self.durable.chat.abort_submission(id, Some(ROOT_CONVERSATION_ID)) {
                continue;
            }
        }
    }

    /// Start the durable turn of the admitted `prompt` (its transcript entry `prompt_entry`): the conversation's
    /// model, a fresh context, the prompt as input, then the queued messages behind it.
    pub(super) fn start_turn(&mut self, prompt: &Value, prompt_entry: &str) -> Result<SubmissionId, String> {
        self.durable.bridge.clear();
        self.durable.bridge.set_user_abort(false);
        let change = AgentChange {
            model: Some(Some(ModelRef::new(&self.model.provider, &self.model.id))),
            thinking_level: Some(Some(self.thinking.clone())),
        };
        self.durable.root.configure(&change).map_err(harness_error)?;
        self.durable.root.reset(None).map_err(harness_error)?;
        let draft = SubmissionDraft::Input {
            content: prompt.at("content").clone(),
            when_busy: WhenBusy::FollowUp,
            request_id: Some(prompt_entry.to_string()),
        };
        let steering: Vec<(String, SubmissionDraft)> = {
            let queues = sync::lock(&self.queues);
            let steers = queues
                .items
                .iter()
                .filter(|q| q.submission.is_none() && q.kind == QueueKind::Steer)
                .take(if queues.steering_all { usize::MAX } else { 1 })
                .cloned()
                .collect::<Vec<_>>();
            drop(queues);
            steers
                .iter()
                .filter_map(|q| self.queued_draft(q).err().map(|draft| (q.entry_id.clone(), draft)))
                .collect()
        };
        let (entries, drafts): (Vec<String>, Vec<SubmissionDraft>) = steering.into_iter().unzip();
        let submissions = self.durable.root.submit_run(draft, drafts).map_err(harness_error)?;
        let (first, steered) = submissions.split_first().ok_or("The runtime admitted no submission")?;
        for (entry_id, submission) in entries.iter().zip(steered) {
            self.mark_submitted(entry_id, submission.id);
        }
        self.submit_queued()?;
        Ok(first.id)
    }

    /// Notice when the runtime has nothing left to do for the turn.
    pub(super) fn spawn_waiter(&self) {
        let (root, stop, tx) = (self.durable.root.clone(), self.durable.stop.clone(), self.tx.clone());
        std::thread::spawn(move || {
            if root.wait_for_idle(&Ctx::with_signal(&stop)).is_ok() {
                let _ = tx.send(Input::HarnessIdle);
            }
        });
    }

    /// The runtime is idle: unless it has work again, the turn ends. What the turn started that still runs
    /// (subagents, shell jobs, detached cells) reports its end as a completion event (crate::async_events), which
    /// re-invokes the idle root as a run of its own, as the TypeScript dispatcher does.
    pub(super) fn harness_idle(&mut self) {
        if self.run.is_none() {
            return;
        }
        let live = self.durable.chat.live(ROOT_CONVERSATION_ID).unwrap_or(Value::Null);
        let queued = self
            .durable
            .chat
            .inbox(ROOT_CONVERSATION_ID)
            .is_ok_and(|items| !items.is_empty());
        if !live.at("run").is_null() || queued {
            self.spawn_waiter();
            return;
        }
        if self.may_finish() {
            let _ = self.checkpoint_compaction();
        }
        self.run_end();
    }

    /// The run's operation is at a checkpoint that may finish it (its last answer committed without an error).
    fn may_finish(&self) -> bool {
        let Some(run) = self.run.as_ref() else {
            return false;
        };
        if run.cancelled || run.error.is_some() {
            return false;
        }
        let Some(operation) = run.journal.run().map(|r| r.operation_id().to_string()) else {
            return false;
        };
        lock_session(&self.session)
            .value(session_journal::ns::OP_STATE, &operation)
            .is_some_and(|state| {
                use session_journal::run::OpAt;
                let continuation = match OpAt::of(state) {
                    Some(OpAt::Checkpoint) => state.at("continuation"),
                    Some(at) if at.is_summary() => state.at("task").at("boundary").at("resumeAfter").at("continuation"),
                    _ => return false,
                };
                continuation.at("kind").as_str() == Some("may_finish")
            })
    }

    /// The error the turn's prompt ended with when the runtime left it unanswered (faults; model errors and aborts
    /// are reported by their messages).
    pub(super) fn unanswered(&self, submission: Option<SubmissionId>) -> Option<String> {
        let submission = submission?;
        let record = self
            .durable
            .chat
            .commit(|tx| Ok(tx.submission(submission)?))
            .ok()
            .flatten()?;
        if record.status != SubmissionStatus::Unanswered {
            return None;
        }
        let reason = record.reason.clone().unwrap_or_default();
        if matches!(reason.as_str(), "aborted" | "model_error") {
            return None;
        }
        Some(
            record
                .detail
                .as_ref()
                .and_then(Value::as_str)
                .map_or(reason, str::to_string),
        )
    }

    /// The user aborted the turn: the runtime's run is aborted (off the actor thread: an abort joins the run) and
    /// the queued messages wait for the user again.
    pub(super) fn abort_turn(&mut self) {
        self.durable.bridge.set_user_abort(true);
        self.withdraw_queued(&[]);
        let chat = self.durable.chat.clone();
        std::thread::spawn(move || {
            let live = chat.live(ROOT_CONVERSATION_ID).unwrap_or(Value::Null);
            if let Some(task) = live.at("run").at("taskId").as_u64() {
                let _ = chat.abort_task(durable::TaskId(task), &Ctx::background());
            }
        });
    }

    /// The branch's context entries (from the newest compaction), and how many of them come before the run in
    /// progress (`fromTipId`): the run is split by entry, so a context edit that omits or replaces an entry on
    /// either side never moves the boundary.
    fn context_entries(&self, source_tip: Option<&str>) -> Result<(Vec<Value>, usize), String> {
        let session = lock_session(&self.session);
        let before: std::collections::HashSet<&str> = session
            .state()
            .branch_path_refs(source_tip)?
            .into_iter()
            .filter_map(|entry| entry.at("id").as_str())
            .collect();
        let entries = session_journal::context::build_context_entries(&session.branch_entry_refs(MAIN_LANE)?);
        let mut split = entries
            .iter()
            .take_while(|entry| entry.at("id").as_str().is_some_and(|id| before.contains(id)))
            .count();
        if split == 0 && entries.first().is_some_and(|entry| entry.at("type").as_str() == Some("compaction")) {
            split = 1;
        }
        Ok((entries, split))
    }

    /// The transcript messages of the run in progress, from its prompt, as committed: no context edits and no
    /// projected custom entries, so they match the durable runtime's own messages one to one.
    ///
    /// An error answer counts too, though it is never context: the runtime committed it as well (a retried attempt's
    /// answer commits with `assistant.retry_wait`), so a worker reopening during the wait must not take it for an
    /// answer the transcript lacks (it would commit it again and schedule another attempt).
    fn run_messages(&self, source_tip: Option<&str>) -> Result<Vec<Value>, String> {
        let (entries, split) = self.context_entries(source_tip)?;
        Ok(entries[split..]
            .iter()
            .flat_map(|entry| {
                let message = entry.at("message");
                if entry.at("type").as_str() == Some("message") && message.at("role").as_str() == Some("assistant") && message.at("stopReason").as_str() == Some("error") {
                    return vec![message.clone()];
                }
                session_journal::context::entry_context_messages(entry)
            })
            .collect())
    }

    /// The branch's context messages as committed (from the newest compaction, its kept messages included).
    fn context_messages(&self, source_tip: Option<&str>) -> Result<Vec<Value>, String> {
        let (entries, _) = self.context_entries(source_tip)?;
        Ok(entries
            .iter()
            .flat_map(session_journal::context::entry_context_messages)
            .collect())
    }

    /// The request the agent loop would send now: the system message, the history before the run's prompt with
    /// its clock lines, then the run's messages; context edits applied across both, notes projected, and the notes
    /// and pinned items a compaction cut off shown again after its summary.
    fn request_messages(&self, source_tip: Option<&str>) -> Result<Vec<Message>, String> {
        let (entries, split) = self.context_entries(source_tip)?;
        let applied = session_journal::context::apply_context_edits(&entries);
        let project =
            |entries: &[Value]| session_journal::context::project_context_entries(entries, context_lane::PROJECTORS);
        let mut history = project(&applied[..split]);
        let run = project(&applied[split..]);
        if let Ok(Some(kept)) = self.context.transform_context(MAIN_LANE, &history) {
            history = kept;
        }
        let first = run.first().cloned();
        history.extend(first.clone());
        if lane::clock_enabled(&self.env)
            && let Some(lined) = lane::with_clock_lines_in(&history, &lane::clock_zone(&self.env))
        {
            history = lined;
        }
        if first.is_some() {
            history.pop();
        }
        let mut messages: Vec<Message> = self
            .lane
            .system_message(&self.runtime.system.current())
            .into_iter()
            .collect();
        messages.extend(lane::to_llm(&history));
        messages.extend(lane::to_llm(&run));
        let started = lock_session(&self.session).metadata().created_at;
        if self.runtime.config.result_footer && started > 0 {
            lane::add_result_footers(&mut messages, started);
        }
        crate::view_images::apply_image_budget(&mut messages, self.runtime.config.context_images);
        Ok(messages)
    }

    /// Whether the root lane's system message (the system prompt with the runtime guide, and the
    /// `rlm` tool schema) leaves the conversation room under the model's window and compaction settings.
    fn prompt_budget(&self) -> Result<(), String> {
        let Some(system) = self.lane.system_message(&self.runtime.system.current()) else {
            return Ok(());
        };
        let system = ultron_json::JsonEncode::to_json(&system);
        crate::prompt_budget::check_prompt_budget(
            crate::prompt_budget::PromptSize::of(&system),
            self.model.context_window,
            &self.compaction_settings(),
            &format!("{}/{}", self.model.provider, self.model.id),
        )
    }

    /// A generation is about to request the model: the turn's `turn_start`, the user messages it takes (queued ones
    /// commit with its `assistant.ready`), and the request it sends.
    pub(super) fn generation(&mut self, users: Vec<Message>, answer: Answer<Result<GenerationStart, StartError>>) {
        if self.run.is_none() {
            return answer.give(Err(StartError::Request("No run is in progress".into())));
        }
        self.announce_pending_prompt();
        if let Err(error) = self.checkpoint_compaction().and_then(|_| self.prompt_budget()) {
            return answer.give(Err(StartError::Checkpoint(error)));
        }
        let Some(run) = self.run.as_ref() else {
            return answer.give(Err(StartError::Request("No run is in progress".into())));
        };
        let source_tip = run.journal.run().and_then(|r| r.source_tip().map(str::to_string));
        self.emit_fresh_users(users, source_tip.as_deref());
        let settings = self.compaction_settings();
        self.lane.stack.context_reminders.set_limit(
            MAIN_LANE,
            crate::context_reminder::lane_limit(&self.model, settings.enabled, settings.reserve_tokens),
        );
        let start = self
            .request_messages(source_tip.as_deref())
            .map(|messages| GenerationStart { messages })
            .map_err(StartError::Request);
        if let Ok(start) = &start {
            self.observer_generation(&start.messages);
        }
        answer.give(start);
    }

    fn announce_pending_prompt(&mut self) {
        let Some(run) = self.run.as_ref().filter(|run| run.prompt_pending) else {
            return;
        };
        let (captured, run_id, prompt) = (run.captured.clone(), run.id.clone(), run.prompt.clone());
        for message in captured {
            self.emit(WatchEvent::MessageStart {
                run_id: Some(run_id.clone()),
                lane: MAIN_LANE.into(),
                message: message.clone(),
            });
            self.emit(WatchEvent::MessageEnd {
                run_id: Some(run_id.clone()),
                lane: MAIN_LANE.into(),
                message,
            });
        }
        if let Ok(message) = <Message as ultron_json::JsonDecode>::from_json(&prompt) {
            self.on_agent_event(AgentEvent::MessageStart {
                message: message.clone(),
            });
            self.on_agent_event(AgentEvent::MessageEnd { message });
        }
    }

    fn emit_fresh_users(&mut self, users: Vec<Message>, source_tip: Option<&str>) {
        let mut committed = self.trailing_committed_user_texts(source_tip);
        let mut fresh = Vec::new();
        for user in users {
            let text = text_of(&user);
            match committed.iter().position(|t| *t == text) {
                Some(index) => {
                    committed.remove(index);
                }
                None => fresh.push(user),
            }
        }
        let turn = self.run.as_ref().map_or(0, |r| r.turns) + 1;
        let placed = self.take_placed(turn);
        let queued_from = fresh.len().saturating_sub(placed.len());
        let skip = placed.len().saturating_sub(fresh.len());
        let mut placed = placed.into_iter().skip(skip);
        self.on_agent_event(AgentEvent::TurnStart);
        for (index, message) in fresh.into_iter().enumerate() {
            let queued = (index >= queued_from).then(|| placed.next()).flatten();
            let value = super::stored(&message);
            self.on_agent_event(AgentEvent::MessageStart { message });
            self.user_message_end(value, queued);
        }
    }

    fn trailing_committed_user_texts(&self, source_tip: Option<&str>) -> Vec<String> {
        let Ok(messages) = self.context_messages(source_tip) else {
            return Vec::new();
        };
        let start = messages
            .iter()
            .rposition(|m| m.at("role").as_str() == Some("assistant") || m.at("role").as_str() == Some("toolResult"))
            .map_or(0, |i| i + 1);
        messages[start..]
            .iter()
            .filter(|m| m.at("role").as_str() == Some("user"))
            .map(message_text)
            .collect()
    }

    pub(super) fn on_turn(&mut self, request: Request) {
        match request {
            Request::Generation { users, answer } => self.generation(users, answer),
            Request::Event(event) => self.on_agent_event(*event),
            Request::Overflow { message, answer } => self.overflow(*message, answer),
            Request::RoundEnded { calls, failed, answer } => {
                self.turn_ended(calls, failed);
                answer.give(());
            }
        }
    }

    /// Resume the operation a dead worker left open: the run continues in the runtime (a pinned request is resent,
    /// a cell that was running reports `interrupted`), after the transcript catches up with what the runtime had
    /// committed. Returns the resumed run's id.
    pub(super) fn reopen_run(&mut self, operation_id: &str) -> Result<String, String> {
        let model = (self.model.max_tokens, self.model.context_window);
        let (mut journal, meta, state) = {
            let session = lock_session(&self.session);
            (
                RunJournal::reopen(&session, operation_id, model)?,
                session.value(OP_META, operation_id).cloned().unwrap_or(Value::Null),
                session.value(OP_STATE, operation_id).cloned().unwrap_or(Value::Null),
            )
        };
        let prompt_entry = meta.at("intent").at("promptEntryIds").idx(0)
            .as_str()
            .unwrap_or_default()
            .to_string();
        let prompt = lock_session(&self.session)
            .state()
            .entry(&prompt_entry)
            .map_or(Value::Null, |entry| entry.at("message").clone());
        let cancelled = state.at("control").at("status").as_str() == Some("cancel_requested");
        let resume_overflow = session_journal::run::Run::open_compaction(&lock_session(&self.session), operation_id)
            .filter(|open| open.reason == "overflow")
            .map(|open| open.resume_after);
        journal.ledger_counts_turns();
        let id = jsrt::random::uuid_v7(now_ms());
        let source_tip = meta.at("sourceTipId").as_str().map(str::to_string);
        let unreported = journal
            .run()
            .map_or_else(Vec::new, session_journal::run::Run::unreported_calls);
        let submission = self
            .durable
            .chat
            .commit(|tx| Ok(tx.submission_by_request(ROOT_CONVERSATION_ID, &prompt_entry)?))
            .map_err(harness_error)?;
        self.install_reopened_run(
            operation_id,
            &id,
            journal,
            source_tip.as_deref(),
            cancelled,
            prompt.clone(),
            submission.as_ref().map(|s| s.id),
            resume_overflow,
        );
        self.resume_reopened_submission(
            submission.is_some(),
            cancelled,
            &prompt,
            prompt_entry,
            source_tip.as_deref(),
            &unreported,
        )?;
        Ok(id)
    }

    #[expect(clippy::too_many_arguments, reason = "internal reopen helper")]
    fn install_reopened_run(
        &mut self,
        operation_id: &str,
        id: &str,
        journal: RunJournal,
        source_tip: Option<&str>,
        cancelled: bool,
        prompt: Value,
        submission: Option<SubmissionId>,
        resume_overflow: Option<Value>,
    ) {
        self.lane.stack.agents.begin_root_turn(operation_id);
        self.durable
            .children
            .set_root(self.lane.stack.agents.usage_root_for_lane(MAIN_LANE, operation_id));
        self.branches.run_started();
        self.lane.stack.host.begin_turn();
        self.run = Some(Running {
            id: id.to_string(),
            signal: AbortSignal::new(),
            journal,
            prompt_pending: false,
            turns: 0,
            started_tip: source_tip.map_or(Value::Null, Value::from),
            error: None,
            waiter: None,
            cancelled,
            prompt,
            captured: Vec::new(),
            submission,
            compaction_failed: false,
            resume_overflow,
            hiding: false,
            ending: false,
        });
        self.lane.stack.begin_turn();
        self.lane.stack.stats.touch();
        self.emit(WatchEvent::RunStart {
            run_id: id.to_string(),
            started_at: now_ms(),
            lane: MAIN_LANE.into(),
        });
    }

    fn resume_reopened_submission(
        &mut self,
        has_submission: bool,
        cancelled: bool,
        prompt: &Value,
        prompt_entry: String,
        source_tip: Option<&str>,
        unreported: &[String],
    ) -> Result<(), String> {
        if !has_submission && !cancelled {
            self.durable.bridge.clear();
            let draft = SubmissionDraft::Input {
                content: prompt.at("content").clone(),
                when_busy: WhenBusy::FollowUp,
                request_id: Some(prompt_entry),
            };
            let submitted = self.durable.root.submit(draft).map_err(harness_error)?;
            if let Some(run) = self.run.as_mut() {
                run.submission = Some(submitted.id);
            }
        } else {
            self.catch_up(source_tip, unreported)?;
        }
        if !cancelled {
            self.submit_queued()?;
        }
        self.durable.chat.resume().map_err(harness_error)?;
        if cancelled {
            self.abort_turn();
        }
        self.spawn_waiter();
        Ok(())
    }

    /// Project onto the transcript what the runtime committed for the run that the transcript does not hold yet:
    /// answers (with their tool starts), cell results, and the user messages a committed answer took. Everything
    /// goes through the actor's input in commit order, ahead of what the resumed runtime reports.
    fn catch_up(&mut self, source_tip: Option<&str>, unreported: &[String]) -> Result<(), String> {
        let entries = self.durable.root.entries().map_err(harness_error)?;
        let start = entries
            .iter()
            .rposition(|e| e.kind == harness::chat::entries::RESET)
            .map_or(0, |i| i + 1);
        let harness_messages: Vec<(String, Value)> = entries[start..]
            .iter()
            .filter_map(|e| Some((e.kind.clone(), e.model.as_ref()?.first()?.clone())))
            .collect();
        let transcript = self.run_messages(source_tip)?;
        let bridge = self.durable.bridge.clone();
        let mut state = CatchUpState {
            transcript,
            position: 0,
            pending_users: Vec::new(),
            round: None,
        };
        for (kind, message) in harness_messages {
            state.step(&bridge, &kind, message, unreported);
        }
        if let Some((calls, done)) = state.round.take() {
            bridge.resume_round(calls, done);
        }
        Ok(())
    }

    /// A new ownerless root conversation on the session's model, with `message` as its first input.
    pub(super) fn start_conversation(&mut self, message: &str) -> Result<Value, String> {
        let change = AgentChange {
            model: Some(Some(ModelRef::new(&self.model.provider, &self.model.id))),
            thinking_level: Some(Some(self.thinking.clone())),
        };
        let conversation = self
            .durable
            .chat
            .create_conversation(durable::ConversationOwnership::Ownerless, Some(&change))
            .map_err(harness_error)?;
        conversation
            .submit(SubmissionDraft::input(json!([{"type": "text", "text": message}])))
            .map_err(harness_error)?;
        Ok(json!({"conversationId": conversation.id.0}))
    }

    fn other_conversation(&self, id: u64) -> Result<harness::chat::Conversation, String> {
        let id = durable::ConversationId(id);
        if id == ROOT_CONVERSATION_ID {
            return Err("The session's own conversation takes prompts, not conversation inputs".into());
        }
        self.durable
            .chat
            .conversation(id)
            .map_err(harness_error)?
            .ok_or_else(|| format!("Unknown conversation {}", id.0))
    }

    pub(super) fn conversation_input(&mut self, id: u64, message: &str) -> Result<(), String> {
        self.other_conversation(id)?
            .submit(SubmissionDraft::input(json!([{"type": "text", "text": message}])))
            .map(drop)
            .map_err(harness_error)
    }

    /// A conversation as clients read it: whether it runs, and its messages' roles and texts.
    fn conversation_view(&self, conversation: &harness::chat::Conversation) -> Result<Value, String> {
        let messages: Vec<Value> = conversation
            .entries()
            .map_err(harness_error)?
            .iter()
            .filter_map(|entry| entry.model.as_ref()?.first().cloned())
            .filter(|message| matches!(message.at("role").as_str(), Some("user" | "assistant" | "toolResult")))
            .map(|message| json!({"role": message.at("role"), "text": message_text(&message)}))
            .collect();
        let live = self.durable.chat.live(conversation.id).map_err(harness_error)?;
        let queued = !self
            .durable
            .chat
            .inbox(conversation.id)
            .map_err(harness_error)?
            .is_empty();
        Ok(json!({"id": conversation.id.0, "busy": !live.at("run").is_null() || queued, "messages": messages}))
    }

    pub(super) fn conversations(&self, id: Option<u64>) -> Result<Value, String> {
        if let Some(id) = id {
            return self.conversation_view(&self.other_conversation(id)?);
        }
        let ids = self.ownerless_conversation_ids()?;
        let mut views = Vec::new();
        for id in ids {
            if let Some(conversation) = self.durable.chat.conversation(id).map_err(harness_error)? {
                views.push(self.conversation_view(&conversation)?);
            }
        }
        Ok(json!({"conversations": views}))
    }

    fn ownerless_conversation_ids(&self) -> Result<Vec<durable::ConversationId>, String> {
        self.durable
            .chat
            .commit(|tx| {
                let mut ids = Vec::new();
                let mut cursor: Option<durable::Cursor> = None;
                loop {
                    let page = tx.committed(|storage| {
                        storage.scan_conversations(&durable::ConversationQuery::default(), 256, cursor.as_ref())
                    })?;
                    ids.extend(
                        page.items
                            .into_iter()
                            .filter(|c| c.owner.is_none() && c.parent.is_none() && c.id != ROOT_CONVERSATION_ID)
                            .map(|c| c.id),
                    );
                    match page.next {
                        Some(next) => cursor = Some(next),
                        None => return Ok(ids),
                    }
                }
            })
            .map_err(harness_error)
    }
}

struct CatchUpState {
    transcript: Vec<Value>,
    position: usize,
    pending_users: Vec<Message>,
    round: Option<HeldRound>,
}

impl CatchUpState {
    fn step(&mut self, bridge: &Bridge, kind: &str, message: Value, unreported: &[String]) {
        let role = message.at("role").as_str().unwrap_or_default();
        let held = self.transcript.get(self.position).is_some_and(|t| t.at("role").as_str() == Some(role));
        match kind {
            harness::chat::entries::USER => self.step_user(held, message),
            harness::chat::entries::ASSISTANT => self.step_assistant(bridge, held, message),
            harness::chat::entries::TOOL_RESULT => self.step_tool_result(bridge, held, message, unreported),
            _ => {}
        }
    }

    fn step_user(&mut self, held: bool, message: Value) {
        if held {
            self.position += 1;
        } else if let Ok(user) = <Message as ultron_json::JsonDecode>::from_json(&message) {
            self.pending_users.push(user);
        }
    }

    fn step_assistant(&mut self, bridge: &Bridge, held: bool, message: Value) {
        let Ok(answer) = <ai::AssistantMessage as ultron_json::JsonDecode>::from_json(&message) else {
            return;
        };
        if held {
            self.position += 1;
            let calls = answer
                .content
                .iter()
                .filter_map(|c| match c {
                    ai::AssistantContent::ToolCall(call) => Some((call.id.clone(), call.name.clone())),
                    _ => None,
                })
                .collect();
            self.round = Some((calls, Vec::new()));
            return;
        }
        self.round = None;
        bridge.request(Request::Generation {
            users: std::mem::take(&mut self.pending_users),
            answer: Answer::default(),
        });
        bridge.answer_committed(answer);
    }

    fn step_tool_result(&mut self, bridge: &Bridge, held: bool, message: Value, unreported: &[String]) {
        if held {
            self.position += 1;
            return;
        }
        let call_id = message.at("toolCallId").as_str().unwrap_or_default().to_string();
        if let Some((calls, mut done)) = self.round.take() {
            if !unreported.contains(&call_id) {
                done.push((
                    call_id,
                    AgentToolResult {
                        content: ultron_json::JsonDecode::from_json(message.at("content")).unwrap_or_default(),
                        details: message.get("details").cloned().unwrap_or_else(|| json!({})),
                        usage: None,
                        terminate: None,
                    },
                    message.at("isError").as_bool() == Some(true),
                ));
                self.round = Some((calls, done));
                return;
            }
            bridge.resume_round(calls, done);
        }
        bridge.result_committed(&message);
    }
}

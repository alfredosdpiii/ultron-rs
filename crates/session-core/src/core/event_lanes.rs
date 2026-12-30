//! The session's lanes as the completion-event dispatcher sees them (crate::async_events): the root lane is the
//! session actor's (its runs, its queue, its transcript), asked through the actor's input; another lane is a child
//! conversation of the durable runtime (a subagent's), steered through its inbox while it runs.
//!
//! The dispatcher's events come from the host's shell jobs (`job_done`), the typed-agent host (`task_done`), the
//! subagent host (`child_done`) and detached cells (`cell_done`); [`install`] wires them, the root-turn abort that
//! cancels a root's jobs, and the budget check that keeps a spent root from being re-invoked.

use super::*;
use crate::async_events::{
    Accepted, Cancelled, Dispatcher, DispatcherOptions, EventLanes, Execution, RuntimeEvent, max_event_runs_from_env,
};
use crate::subagents::DurableChildren;
use harness::chat::{ChatHarness, SubmissionDraft, WhenBusy};
use std::sync::mpsc::channel;

pub const ASYNC_EVENTS_MAX_RUNS_ENV: &str = "ULTRON_ASYNC_EVENTS_MAX_RUNS";

/// What the dispatcher asks of the root lane (answered by the actor, in order with its other work).
pub enum LaneCall {
    Execution,
    Accept { message: Value, root: String },
    Steer(Value),
    NextRun(Value),
    CancelQueued(String),
}

pub enum LaneAnswer {
    Execution(Execution),
    Accepted(Accepted),
    Queued(Result<String, String>),
    Cancelled(Result<Cancelled, String>),
}

struct SessionLanes {
    actor: Mutex<Sender<Input>>,
    chat: ChatHarness,
    children: Arc<DurableChildren>,
    /// Messages kept for a child lane's next run (child lanes are never re-invoked).
    waiting: Mutex<Vec<(String, Value)>>,
}

impl SessionLanes {
    fn ask(&self, call: LaneCall) -> Option<LaneAnswer> {
        let (reply, answer) = channel();
        sync::lock(&self.actor).send(Input::EventLane(call, reply)).ok()?;
        answer.recv().ok()
    }
}

/// The text of a custom event message (its content string).
fn content(message: &Value) -> String {
    message["content"].as_str().unwrap_or_default().to_string()
}

impl EventLanes for SessionLanes {
    fn execution(&self, lane: &str) -> Execution {
        if lane == MAIN_LANE {
            return match self.ask(LaneCall::Execution) {
                Some(LaneAnswer::Execution(execution)) => execution,
                _ => Execution::Other,
            };
        }
        let running = self
            .children
            .conversation_of_lane(lane)
            .and_then(|conversation| self.chat.live(conversation).ok())
            .is_some_and(|live| !live["run"].is_null());
        if running { Execution::Run } else { Execution::Idle }
    }

    fn accept(&self, lane: &str, message: &Value, root: &str) -> Accepted {
        if lane != MAIN_LANE {
            return Accepted::Refused("child lanes are never re-invoked".into());
        }
        match self.ask(LaneCall::Accept {
            message: message.clone(),
            root: root.to_string(),
        }) {
            Some(LaneAnswer::Accepted(accepted)) => accepted,
            _ => Accepted::Refused("the session is closing".into()),
        }
    }

    fn steer(&self, lane: &str, message: &Value) -> Result<String, String> {
        if lane == MAIN_LANE {
            return match self.ask(LaneCall::Steer(message.clone())) {
                Some(LaneAnswer::Queued(queued)) => queued,
                _ => Err("the session is closing".into()),
            };
        }
        let conversation = self
            .children
            .conversation_of_lane(lane)
            .ok_or_else(|| format!("No conversation runs lane {lane}"))?;
        let handle = self
            .chat
            .conversation(conversation)
            .map_err(|e| e.to_string())?
            .ok_or("The lane's conversation is gone")?;
        let submission = handle
            .submit(SubmissionDraft::Input {
                content: json!(content(message)),
                when_busy: WhenBusy::Steer,
                request_id: None,
            })
            .map_err(|e| e.to_string())?;
        Ok(format!("{lane}#{}", submission.id.0))
    }

    fn next_run(&self, lane: &str, message: &Value) -> Result<String, String> {
        if lane == MAIN_LANE {
            return match self.ask(LaneCall::NextRun(message.clone())) {
                Some(LaneAnswer::Queued(queued)) => queued,
                _ => Err("the session is closing".into()),
            };
        }
        let mut waiting = sync::lock(&self.waiting);
        waiting.push((lane.to_string(), message.clone()));
        Ok(format!("{lane}#waiting-{}", waiting.len()))
    }

    fn cancel_queued(&self, lane: &str, entry: &str) -> Result<Cancelled, String> {
        if lane == MAIN_LANE {
            return match self.ask(LaneCall::CancelQueued(entry.to_string())) {
                Some(LaneAnswer::Cancelled(cancelled)) => cancelled,
                _ => Err("the session is closing".into()),
            };
        }
        Ok(Cancelled::AlreadyConsumed)
    }
}

/// Ask the actor to report its activity every 250 ms until the session closes.
pub(super) fn tick_activity(actor: Sender<Input>, stop: harness::scheduler::Cancel) {
    std::thread::spawn(move || {
        while !stop.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(250));
            if actor.send(Input::ActivityTick).is_err() {
                return;
            }
        }
    });
}

/// The dispatcher of a session, wired to its lanes, its host's shell jobs, its usage ledger and its task hosts.
/// `stop` ends the thread that forwards the task hosts' completions.
pub(super) fn install(
    lane: &Lane,
    env: &RunEnv,
    actor: Sender<Input>,
    chat: ChatHarness,
    children: Arc<DurableChildren>,
    stop: harness::scheduler::Cancel,
    session: SharedSessionStorage,
) -> Arc<Dispatcher> {
    let stack = lane.stack.clone();
    let agents = stack.agents.clone();
    let mut options = DispatcherOptions::new(Arc::new(move |run: &str| {
        agents
            .usage_root_for_lane(MAIN_LANE, run)
            .unwrap_or_else(|| format!("turn:{run}"))
    }));
    options.enabled = stack.events.enabled();
    options.max_runs = max_event_runs_from_env((env.var)(ASYNC_EVENTS_MAX_RUNS_ENV).as_deref());
    stack.wake.set(options.enabled);
    let usage = stack.usage.clone();
    options.refuse = Some(Arc::new(move |root: &str| usage.reinvoke_refusal(root).ok().flatten()));
    let host = stack.host.clone();
    let tools = stack.tool_calls().clone();
    options.on_root_aborted = Some(Arc::new(move |root: &str| {
        host.cancel_root(root);
        tools.cancel_root(root);
    }));
    options.chains = crate::async_events::Chains::from_value(
        session
            .value(crate::storage_port::ns::MODULE, crate::async_events::CHAINS_MODULE)
            .ok()
            .flatten()
            .as_ref(),
    );
    options.save_chains = Some(Arc::new(move |chains: &crate::async_events::Chains| {
        let _ = session.commit(&[StorageWriteOp::set_value(
            crate::storage_port::ns::MODULE,
            crate::async_events::CHAINS_MODULE,
            chains.to_value(),
        )]);
    }));
    options.on_delivery = Some(Arc::new(|delivery: &crate::async_events::Delivery| {
        if delivery.lane == MAIN_LANE
            && delivery.mode == "nextRun"
            && let Some(reason) = delivery.reason.as_deref()
        {
            let ids = delivery
                .events
                .iter()
                .map(|event| format!("{}:{}", event.kind, event.id))
                .collect::<Vec<_>>()
                .join(", ");
            eprintln!("[async-events] main nextRun ({reason}): {ids}");
        }
    }));
    options.mask = Some(stack.mask());
    let reminders = stack.context_reminders.clone();
    options.note = Some(Arc::new(move |lane: &str, text: &str| {
        reminders.reminder(lane, text, 0)
    }));
    let lanes = Arc::new(SessionLanes {
        actor: Mutex::new(actor),
        chat,
        children: children.clone(),
        waiting: Mutex::new(Vec::new()),
    });
    let dispatcher = Dispatcher::new(options, lanes);
    let (roots_children, roots_agents) = (children.clone(), stack.agents.clone());
    stack.host.set_roots(Arc::new(move |lane: &str| {
        if lane == MAIN_LANE {
            roots_children.current_root()
        } else {
            roots_children.usage_root_of_lane(lane, &roots_agents)
        }
    }));
    stack
        .host
        .set_stall_after(host::job_stall_from_env((env.var)(host::JOB_STALL_ENV).as_deref()));
    let jobs = Arc::downgrade(&dispatcher);
    stack.host.on_job_end(Arc::new(move |end: host::JobEnd| {
        let (Some(dispatcher), Some(event)) = (jobs.upgrade(), end.event()) else {
            return;
        };
        dispatcher.publish(RuntimeEvent {
            kind: event["kind"].as_str().unwrap_or("job_done").into(),
            id: end.record.id.clone(),
            status: end.record.status.as_str().into(),
            summary: event["summary"].as_str().unwrap_or_default().into(),
            fetch: event["fetch"].as_str().unwrap_or_default().into(),
            lane: end.record.lane.clone(),
            root_id: end.record.root_id,
        });
    }));
    let stalled_jobs = Arc::downgrade(&dispatcher);
    stack.host.on_job_stalled(Arc::new(move |stalled: host::JobStalled| {
        let (Some(dispatcher), Some(event)) = (stalled_jobs.upgrade(), stalled.event()) else {
            return;
        };
        dispatcher.publish(RuntimeEvent {
            kind: event["kind"].as_str().unwrap_or("job_stalled").into(),
            id: stalled.record.id.clone(),
            status: event["status"].as_str().unwrap_or("running").into(),
            summary: event["summary"].as_str().unwrap_or_default().into(),
            fetch: event["fetch"].as_str().unwrap_or_default().into(),
            lane: stalled.record.lane.clone(),
            root_id: stalled.record.root_id,
        });
    }));
    let (tool_roots_children, tool_roots_agents) = (children.clone(), stack.agents.clone());
    stack.tool_calls().set_roots(Arc::new(move |lane: &str| {
        if lane == MAIN_LANE {
            tool_roots_children.current_root()
        } else {
            tool_roots_children.usage_root_of_lane(lane, &tool_roots_agents)
        }
    }));
    let tool_ends = Arc::downgrade(&dispatcher);
    stack
        .tool_calls()
        .on_end(Arc::new(move |end: kernel_apis::ToolCallEnd| {
            let (Some(dispatcher), Some((id, status, summary, fetch))) =
                (tool_ends.upgrade(), kernel_apis::tool_calls::tool_event(&end))
            else {
                return;
            };
            dispatcher.publish(RuntimeEvent {
                kind: "tool_done".into(),
                id,
                status,
                summary,
                fetch,
                lane: end.call["lane"].as_str().unwrap_or(MAIN_LANE).into(),
                root_id: end.call["rootId"].as_str().map(str::to_string),
            });
        }));
    let (forward, events, agents) = (Arc::downgrade(&dispatcher), stack.events.clone(), stack.agents.clone());
    std::thread::spawn(move || {
        while !stop.is_cancelled() {
            let ends = events.recv(std::time::Duration::from_secs(1));
            let Some(dispatcher) = forward.upgrade() else { return };
            publish_ends(ends, &children, &agents, &dispatcher);
        }
    });
    dispatcher
}

/// Publish the task hosts' completions that have arrived, each with the usage root of the work.
fn forward_ends(
    events: &crate::compose::RuntimeEvents,
    children: &DurableChildren,
    agents: &delegation::agents::Agents,
    dispatcher: &Dispatcher,
) {
    publish_ends(events.recv(std::time::Duration::ZERO), children, agents, dispatcher);
}

fn publish_ends(
    ends: Vec<RuntimeEvent>,
    children: &DurableChildren,
    agents: &delegation::agents::Agents,
    dispatcher: &Dispatcher,
) {
    for mut event in ends {
        if event.root_id.is_none() {
            event.root_id = if event.kind == "child_done" {
                children.usage_root_of_lane(&lanes::lane_names::child_lane(&event.id), agents)
            } else {
                None
            }
            .or_else(|| children.current_root());
        }
        dispatcher.publish(event);
    }
}

impl Core {
    /// The dispatcher's question about the root lane.
    pub(super) fn event_lane(&mut self, call: LaneCall, reply: Sender<LaneAnswer>) {
        let answer = match call {
            LaneCall::Execution => LaneAnswer::Execution(if self.run.is_some() {
                Execution::Run
            } else if self.compacting.is_some() || self.turn_guard_checking() {
                Execution::Other
            } else {
                Execution::Idle
            }),
            LaneCall::Accept { message, root } => LaneAnswer::Accepted(self.accept_event(message, &root)),
            LaneCall::Steer(message) => LaneAnswer::Queued(if self.run.is_none() {
                Err("no run is in progress".into())
            } else {
                self.enqueue(QueueKind::Steer, content(&message), Vec::new(), None)
            }),
            LaneCall::NextRun(message) => LaneAnswer::Queued(self.keep_for_next_run(message)),
            LaneCall::CancelQueued(entry) => LaneAnswer::Cancelled({
                let queued = sync::lock(&self.queues).items.iter().any(|q| q.entry_id == entry);
                if queued {
                    self.remove_queued(&[entry]).map(|_| Cancelled::Cancelled)
                } else {
                    Ok(Cancelled::AlreadyConsumed)
                }
            }),
        };
        let _ = reply.send(answer);
    }

    /// Re-invoke the idle root with the event message, the run charged to `root` (`continueRootTurn`).
    fn accept_event(&mut self, message: Value, root: &str) -> Accepted {
        if self.run.is_some() {
            return Accepted::Busy;
        }
        if let Err((error, _)) = self.prompt_with(message, None, true) {
            return Accepted::Refused(error);
        }
        let Some(operation) = self.operation_id() else {
            return Accepted::Refused("the run did not start".into());
        };
        let agents = &self.lane.stack.agents;
        agents.continue_root_turn(&operation, root);
        agents.begin_root_turn(&operation);
        self.durable.children.set_root(Some(root.to_string()));
        Accepted::Run(operation)
    }

    /// An event the root may not run now waits in the transcript, seen with the root's next run.
    fn keep_for_next_run(&mut self, message: Value) -> Result<String, String> {
        self.announce_message(&message);
        self.append(message)?;
        Ok(self.tip().unwrap_or_default())
    }

    /// Whether detached work of the session is active: a run, a compaction, a running shell job or subagent, an
    /// event waiting for delivery (TypeScript's `holdActivity`). Reported as an `activity` event (the worker does not retire while it
    /// is active), on every tick and before a run's end.
    pub(super) fn report_activity(&mut self) {
        let running = self.run.is_some()
            || self.compacting.is_some()
            || self.turn_guard_checking()
            || self.lane.stack.host.running_jobs() > 0
            || self.lane.stack.tool_calls().running(MAIN_LANE, &|_| false) > 0
            || !self.lane.stack.delegation.running(MAIN_LANE).is_empty()
            || self.lane.stack.agents.running_announced(MAIN_LANE) > 0
            || self.lane.stack.lanes.detached_running(MAIN_LANE) > 0;
        let stack = self.lane.stack.clone();
        forward_ends(&stack.events, &self.durable.children, &stack.agents, &self.events);
        let active = running || self.events.pending_for(MAIN_LANE) > 0;
        self.emit(WatchEvent::Activity {
            lane: MAIN_LANE.into(),
            active,
        });
        if self.auto_memory.idle_due(active, std::time::Instant::now()) {
            self.retain_tail(true);
        }
    }

    /// Root-owned work whose completion may still re-invoke the root (`async.pending`).
    pub(super) fn async_pending(&mut self) -> Value {
        let stack = self.lane.stack.clone();
        forward_ends(&stack.events, &self.durable.children, &stack.agents, &self.events);
        let checking = usize::from(self.turn_guard_checking());
        let events = &self.events;
        if !events.enabled() {
            return json!({"pending": checking > 0, "jobs": 0, "tools": 0, "tasks": 0, "events": 0, "running": checking});
        }
        let aborted = |root: Option<&str>| events.root_aborted(root);
        let jobs = self.lane.stack.host.running(MAIN_LANE, &aborted);
        let tools = self.lane.stack.tool_calls().running(MAIN_LANE, &aborted);
        let tasks = self.lane.stack.delegation.running(MAIN_LANE).len()
            + self.lane.stack.agents.running_announced(MAIN_LANE)
            + self.lane.stack.lanes.detached_running(MAIN_LANE);
        let pending = events.pending_for(MAIN_LANE);
        let running = usize::from(self.run.is_some()) + checking;
        json!({
            "pending": jobs + tools + tasks + pending + running > 0,
            "jobs": jobs,
            "tools": tools,
            "tasks": tasks,
            "events": pending,
            "running": running,
        })
    }
}

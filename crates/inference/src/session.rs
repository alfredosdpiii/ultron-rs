//! A session's frames: admission into the shared budget ledger, live frames, traces,
//! and execution (code-free conversations or agent-backed code frames).

use super::{
    Engine, Kind, LAST_OUTPUTS, Ledger, MAX_DEPTH, MIN_TRANCHE, OUTPUT_PREVIEW_CHARS, Options,
    Outcome, REQUEST_OVERHEAD_TOKENS, View, bounded, charged_tokens, frame_prompt, frame_system,
    json_obj, lock, parse_reply, repair_prompt, trace,
};
use crate::trace::{Budget, Frame, Spec, TraceStore, Traces};
use agent::{Agent, AgentOptions, AgentTool, StreamFn};
use ai::{AssistantContent, AssistantMessage, Message, StopReason};
use kernel::Signal;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use ultron_json::{JsonEncode, JsonMap, JsonValue};

const FOLLOW_UP_EXHAUSTED: &str =
    "budget exhausted before a follow-up request (a retry or tool round)";

/// Task host frames are admitted through: `rlm-frame@1` tasks, usage ledger reservations,
/// and lanes for frames with depth > 1.
pub trait FrameTasks: Send + Sync {
    fn caller_task(&self, lane: &str) -> Option<String>;
    fn spawn(
        &self,
        lane: &str,
        input: JsonValue,
        model: Option<&str>,
        timeout_ms: u64,
    ) -> Result<String, String>;
    fn result(&self, lane: &str, task_id: &str, signal: &Signal) -> JsonValue;
    fn reserve(&self, request: &JsonValue) -> Result<Option<JsonValue>, String>;
    fn settle(&self, reservation: &JsonValue, status: &str, usage: Option<&JsonValue>);
    fn code_tool(&self, lane: &str) -> Result<Arc<dyn AgentTool>, String>;
    fn close_lane(&self, lane: &str);

    fn frame_context(&self, lane: &str, model: &ai::Model, meter: FrameMeter) {
        let _ = (lane, model, meter);
    }

    fn charge_turn(&self, root: Option<&str>, reply: &AssistantMessage) {
        let _ = (root, reply);
    }

    fn gate_request(&self, lane: &str, root: Option<&str>) -> FrameGate {
        let _ = (lane, root);
        FrameGate::Allow
    }

    fn gate_tool(&self, lane: &str, root: Option<&str>) -> Option<(String, bool)> {
        let _ = (lane, root);
        None
    }
}

/// Tree-limit gate decision for a frame's request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameGate {
    Allow,
    Final(String),
    Block(String),
}

/// Frame conversation context-use meter.
pub type FrameMeter = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

/// One `rlm-frame@1` task run handed over by the task host.
pub struct FrameExecution {
    pub task_id: String,
    pub input: JsonValue,
    pub lane: String,
    pub usage_root: Option<String>,
    pub deadline_at: Option<f64>,
    pub timeout_ms: u64,
    pub signal: Signal,
}

pub(crate) struct Admission {
    pub depth: u64,
    parent: Option<Arc<Live>>,
    caller_task: Option<String>,
    calls: Option<u64>,
    tokens: Option<u64>,
    default_tokens: bool,
}

pub(crate) struct Live {
    id: String,
    node: usize,
    frame: Mutex<Frame>,
    budget: Arc<Budget>,
    options: Arc<Options>,
    engine: Mutex<Engine>,
    outcome: Mutex<Option<Outcome>>,
    finalized: AtomicBool,
}

impl Live {
    fn engine(&self) -> Engine {
        lock(&self.engine).clone()
    }

    fn outcome(&self) -> Option<Outcome> {
        lock(&self.outcome).clone()
    }

    fn set_outcome(&self, outcome: Outcome) {
        *lock(&self.outcome) = Some(outcome);
    }

    fn spec(&self) -> Spec<'_> {
        Spec {
            contract: self.options.contract.as_ref(),
            max_repairs: self.options.max_repairs,
            depth: self.options.depth,
            model: self.options.model.as_deref(),
        }
    }
}

/// Shared frames state for one session.
pub struct FrameSession {
    ledger: Mutex<Ledger>,
    labels: Mutex<HashMap<String, String>>,
    traces: Mutex<Traces>,
    live: Mutex<Vec<Arc<Live>>>,
    lanes: Mutex<HashMap<String, Arc<Live>>>,
    tasks: OnceLock<Arc<dyn FrameTasks>>,
}

enum TurnResult {
    Done(Outcome),
    Retry(String),
}

struct ConverseState<'a> {
    live: &'a Live,
    signal: &'a Signal,
    run: Option<&'a FrameExecution>,
    engine: Engine,
    system: String,
    deadline: Instant,
    conversation_chars: u64,
    history: Vec<Message>,
}

type PendingHold = Arc<Mutex<Option<(u64, u64)>>>;

struct CodeConverseState<'a> {
    live: &'a Live,
    run: &'a FrameExecution,
    engine: Engine,
    deadline: Instant,
    pending: PendingHold,
    agent: Agent,
    conversation_chars: u64,
}

fn estimate_tokens(conversation_chars: u64, message: &str) -> u64 {
    (conversation_chars + jsrt::utf16::len(message) as u64).div_ceil(3) + REQUEST_OVERHEAD_TOKENS
}

fn request_settlement(
    response: &Result<Option<AssistantMessage>, String>,
    signal: &Signal,
) -> (&'static str, Option<JsonValue>) {
    match response {
        Ok(Some(reply)) => ("succeeded", measured(std::slice::from_ref(reply))),
        Ok(None) => ("cancelled", None),
        Err(_) if signal.is_aborted() => ("cancelled", None),
        Err(_) => ("failed", None),
    }
}

fn assistant_replies(messages: &[Message]) -> Vec<AssistantMessage> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::Assistant(reply) => Some(reply.clone()),
            _ => None,
        })
        .collect()
}

fn loop_code_attempts(
    session: &FrameSession,
    state: &mut CodeConverseState<'_>,
    message: &mut String,
) -> Outcome {
    for attempt in 0u64.. {
        match session.converse_with_code_turn(state, attempt, message) {
            TurnResult::Done(outcome) => return outcome,
            TurnResult::Retry(next) => *message = next,
        }
    }
    unreachable!("the attempt counter is unbounded")
}

fn run_threaded<T: Sync>(items: &[T], concurrency: usize, work: impl Fn(&T) + Sync) {
    let next = AtomicUsize::new(0);
    let worker = || {
        while let Some(item) = items.get(next.fetch_add(1, Ordering::SeqCst)) {
            work(item);
        }
    };
    let workers = concurrency.min(items.len());
    std::thread::scope(|scope| {
        for _ in 1..workers {
            scope.spawn(worker);
        }
        worker();
    });
}

impl FrameSession {
    pub fn new(store: Arc<dyn TraceStore>) -> Arc<Self> {
        Arc::new(FrameSession {
            ledger: Mutex::new(Ledger::default()),
            labels: Mutex::new(HashMap::new()),
            traces: Mutex::new(Traces::new(store)),
            live: Mutex::new(Vec::new()),
            lanes: Mutex::new(HashMap::new()),
            tasks: OnceLock::new(),
        })
    }

    pub fn set_tasks(&self, tasks: Arc<dyn FrameTasks>) {
        let _ = self.tasks.set(tasks);
    }

    pub(crate) fn has_tasks(&self) -> bool {
        self.tasks.get().is_some()
    }

    pub(crate) fn label(&self, digest: &str) -> Option<String> {
        lock(&self.labels).get(digest).cloned()
    }

    pub(crate) fn set_label(&self, digest: &str, label: String) {
        lock(&self.labels).insert(digest.to_string(), label);
    }

    pub(crate) fn admission(
        &self,
        lane: &str,
        requested_depth: Option<u64>,
        calls: Option<u64>,
        tokens: Option<u64>,
        default_tokens: Option<u64>,
    ) -> Admission {
        let parent = lock(&self.lanes).get(lane).cloned();
        let ceiling = parent
            .as_ref()
            .map_or(MAX_DEPTH, |frame| frame.options.depth.saturating_sub(1));
        let depth = requested_depth
            .unwrap_or(if parent.is_some() { ceiling } else { 1 })
            .min(ceiling);
        let caller_task = match &parent {
            Some(frame) => lock(&frame.frame).task_id.clone(),
            None => self.tasks.get().and_then(|tasks| tasks.caller_task(lane)),
        };
        let use_default = tokens.is_none() && parent.is_none() && default_tokens.is_some();

        Admission {
            depth,
            calls,
            tokens: if use_default { default_tokens } else { tokens },
            default_tokens: use_default,
            parent,
            caller_task,
        }
    }

    pub(crate) fn budget(&self, admission: &Admission) -> Budget {
        let parent_node = admission.parent.as_ref().map(|frame| frame.node);
        let node = lock(&self.ledger).add(parent_node, admission.calls, admission.tokens);
        Budget {
            id: format!("budget-{}", jsrt::random::uuid_v4()),
            node,
            depth: admission.depth,
            parent: admission.parent.as_ref().map(|frame| frame.id.clone()),
            default_tokens: admission.default_tokens,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal wiring helper; parameters match distinct caller inputs"
    )]
    pub(crate) fn admit(
        &self,
        budget: &Arc<Budget>,
        options: &Arc<Options>,
        engine: &Engine,
        admission: &Admission,
        task: &str,
        views: Vec<View>,
        kind: &'static str,
        batch: usize,
    ) -> Arc<Live> {
        let mut ledger = lock(&self.ledger);
        let mut frame = Frame::new(&mut ledger, budget, task, views);
        frame.kind = kind;
        frame.batch = batch;
        frame.caller_task = admission.caller_task.clone();
        frame.parent_frame = admission.parent.as_ref().map(|frame| frame.id.clone());

        let mut outcome = None;
        if options.depth < 1 {
            outcome = Some(Outcome::Incomplete(
                "depth_exhausted",
                "this frame's budget allows no nested frames".into(),
            ));
        } else if ledger.hold(budget.node, Kind::Calls, 1) {
            frame.call_held = true;
        } else {
            outcome = Some(Outcome::Incomplete(
                "budget_exhausted",
                "no call left in the budget for this frame".into(),
            ));
        }
        drop(ledger);

        let live = Arc::new(Live {
            id: frame.id.clone(),
            node: frame.node,
            frame: Mutex::new(frame),
            budget: budget.clone(),
            options: options.clone(),
            engine: Mutex::new(engine.clone()),
            outcome: Mutex::new(outcome),
            finalized: AtomicBool::new(false),
        });
        lock(&self.live).push(live.clone());
        live
    }

    fn release_call(&self, live: &Live) {
        let mut ledger = lock(&self.ledger);
        let mut frame = lock(&live.frame);
        if frame.call_held {
            frame.call_held = false;
            ledger.release(live.node, Kind::Calls, 1);
        }
    }

    pub(crate) fn run_frame(&self, live: &Arc<Live>, lane: &str, cell: &Signal) {
        if live.outcome().is_none() {
            let outcome = self.start(live, lane, cell);
            if let Some(outcome) = outcome
                && live.outcome().is_none()
            {
                live.set_outcome(outcome);
            }
        }
        self.release_call(live);
        self.finalize(live);
    }

    /// Runs a batch of frames up to `concurrency` at once. Without a task host, frames share
    /// one `ultron_async` executor via `join_all` so concurrent requests overlap instead of
    /// serializing on the global executor lock.
    pub(crate) fn run_frames_concurrent(
        self: &Arc<Self>,
        frames: &[Arc<Live>],
        lane: &str,
        cell: &Signal,
        concurrency: usize,
    ) {
        if frames.is_empty() {
            return;
        }
        if self.has_tasks() || concurrency <= 1 || frames.len() <= 1 {
            run_threaded(frames, concurrency, |frame| {
                self.run_frame(frame, lane, cell);
            });
            return;
        }

        let shared_frames = Arc::new(frames.to_vec());
        let next = Arc::new(AtomicUsize::new(0));
        let worker_count = concurrency.min(frames.len());
        let workers = (0..worker_count).map(|_| {
            let session = self.clone();
            let shared_frames = shared_frames.clone();
            let next = next.clone();
            let cell = cell.clone();
            async move {
                loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    let Some(live) = shared_frames.get(index) else {
                        break;
                    };
                    session.run_frame_direct_async(live, &cell).await;
                }
            }
        });

        ultron_async::block_on(ultron_async::join_all(workers));
    }

    async fn run_frame_direct_async(&self, live: &Arc<Live>, cell: &Signal) {
        if live.outcome().is_none() {
            let outcome = self.start_direct_async(live, cell).await;
            if live.outcome().is_none() {
                live.set_outcome(outcome);
            }
        }
        self.release_call(live);
        self.finalize(live);
    }

    async fn start_direct_async(&self, live: &Arc<Live>, cell: &Signal) -> Outcome {
        if cell.is_aborted() {
            return Outcome::Error("cancelled: the calling cell was aborted".into());
        }
        match live.engine().for_model(live.options.model.as_deref()) {
            Ok(engine) => *lock(&live.engine) = engine,
            Err(refused) => return Outcome::Error(refused),
        }
        self.converse_async(live, cell, None).await
    }

    fn start(&self, live: &Arc<Live>, lane: &str, cell: &Signal) -> Option<Outcome> {
        if cell.is_aborted() {
            return Some(Outcome::Error(
                "cancelled: the calling cell was aborted".into(),
            ));
        }

        match live.engine().for_model(live.options.model.as_deref()) {
            Ok(engine) => *lock(&live.engine) = engine,
            Err(refused) => return Some(Outcome::Error(refused)),
        }

        let Some(tasks) = self.tasks.get() else {
            return Some(self.converse(live, cell, None));
        };

        let task = lock(&live.frame).task.clone();
        let input = json_obj([
            ("frame", JsonValue::from(live.id.clone())),
            ("task", JsonValue::from(bounded(&task, 200))),
        ]);
        let timeout_ms = live.options.timeout.as_millis() as u64;
        let task_id = match tasks.spawn(lane, input, live.options.model.as_deref(), timeout_ms) {
            Ok(id) => id,
            Err(error) => return Some(Outcome::Error(format!("Admission refused: {error}"))),
        };

        lock(&live.frame).task_id = Some(task_id.clone());
        let result = tasks.result(lane, &task_id, cell);
        let status = result
            .get("status")
            .and_then(JsonValue::as_str)
            .unwrap_or("failed");

        Some(if status == "succeeded" {
            Outcome::Complete(result.get("value").cloned().unwrap_or(JsonValue::Null))
        } else {
            let error = result
                .get("error")
                .and_then(JsonValue::as_str)
                .unwrap_or("frame did not finish");
            Outcome::Error(format!("{status}: {error}"))
        })
    }

    /// Runs one `rlm-frame@1` task on the calling thread for the task host.
    pub fn execute(self: &Arc<Self>, run: FrameExecution) -> Result<JsonValue, String> {
        let id = run
            .input
            .get("frame")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let live = lock(&self.live).iter().find(|live| live.id == id).cloned();
        let Some(live) = live else {
            return Err("rlm-frame tasks are started only by rlm.infer and rlm.map".into());
        };

        {
            let mut frame = lock(&live.frame);
            frame.task_id = Some(run.task_id.clone());
            frame.lane = Some(run.lane.clone());
        }
        lock(&self.lanes).insert(run.lane.clone(), live.clone());

        let outcome = if live.options.depth > 1 {
            let outcome = self.converse_with_code(&live, &run);
            if let Some(tasks) = self.tasks.get() {
                tasks.close_lane(&run.lane);
            }
            outcome
        } else {
            self.converse(&live, &run.signal, Some(&run))
        };

        lock(&self.lanes).remove(&run.lane);
        self.release_call(&live);
        live.set_outcome(outcome.clone());

        match outcome {
            Outcome::Complete(value) => Ok(value),
            _ if run.signal.is_aborted() => Err("cancelled".into()),
            Outcome::Incomplete(reason, detail) => Err(format!("Incomplete ({reason}): {detail}")),
            Outcome::Error(error) => Err(error),
        }
    }

    fn reserve(
        &self,
        live: &Live,
        run: Option<&FrameExecution>,
        attempt: u64,
    ) -> Result<Option<JsonValue>, String> {
        let (Some(run), Some(tasks)) = (run, self.tasks.get()) else {
            return Ok(None);
        };

        let mut map = JsonMap::new();
        map.insert("kind".into(), JsonValue::from("model"));
        map.insert("taskId".into(), JsonValue::from(run.task_id.clone()));
        map.insert("parentTaskId".into(), JsonValue::from(run.task_id.clone()));
        map.insert(
            "requestKey".into(),
            JsonValue::from(format!("{}:frame:{attempt}", run.task_id)),
        );
        map.insert("budgetId".into(), JsonValue::from(live.budget.id.clone()));
        if let Some(root) = &run.usage_root {
            map.insert("rootId".into(), JsonValue::from(root.clone()));
        }
        match run.deadline_at {
            Some(deadline) => {
                map.insert("deadlineAt".into(), jsrt::json::number(deadline));
            }
            None => {
                map.insert("timeoutMs".into(), JsonValue::from(run.timeout_ms));
            }
        }
        tasks.reserve(&JsonValue::Object(map))
    }

    fn settle(&self, reservation: Option<JsonValue>, status: &str, usage: Option<JsonValue>) {
        if let (Some(reservation), Some(tasks)) = (reservation, self.tasks.get()) {
            tasks.settle(&reservation, status, usage.as_ref());
        }
    }

    fn seed_prompt(live: &Live, engine: &Engine) -> String {
        let mut frame = lock(&live.frame);
        frame.model = Some(engine.own_model());
        frame_prompt(&frame.task, &frame.views, live.options.contract.as_ref())
    }

    fn prepare_attempt(
        &self,
        live: &Live,
        engine: &Engine,
        deadline: Instant,
        signal: &Signal,
        attempt: u64,
        estimate: u64,
    ) -> Result<(u64, u64), Outcome> {
        if signal.is_aborted() || Instant::now() >= deadline {
            return Err(Outcome::Error("cancelled".into()));
        }
        if let Some(error) = self.window_error(engine, estimate) {
            return Err(Outcome::Error(error));
        }
        self.claim(live, estimate)
            .ok_or_else(|| Outcome::Incomplete("budget_exhausted", exhausted_detail(attempt)))
    }

    fn finish_converse_reply(
        &self,
        state: &mut ConverseState<'_>,
        attempt: u64,
        reply: AssistantMessage,
    ) -> TurnResult {
        add_measured(state.live, std::slice::from_ref(&reply));
        if let (Some(run), Some(tasks)) = (state.run, self.tasks.get()) {
            tasks.charge_turn(run.usage_root.as_deref(), &reply);
        }
        if state.signal.is_aborted() {
            return TurnResult::Done(Outcome::Error("cancelled".into()));
        }
        if let Some(outcome) = failed_reply(&reply) {
            return TurnResult::Done(outcome);
        }

        let text = reply_text(&reply);
        state.history.push(Message::Assistant(reply));
        state.conversation_chars += jsrt::utf16::len(&text) as u64;
        match self.judge(state.live, attempt, text) {
            Ok(outcome) => TurnResult::Done(outcome),
            Err(next) => TurnResult::Retry(next),
        }
    }

    async fn converse_turn_async(
        &self,
        state: &mut ConverseState<'_>,
        attempt: u64,
        message: &str,
    ) -> TurnResult {
        let estimate = estimate_tokens(state.conversation_chars, message);
        let (held, tranche) = match self.prepare_attempt(
            state.live,
            &state.engine,
            state.deadline,
            state.signal,
            attempt,
            estimate,
        ) {
            Ok(hold) => hold,
            Err(outcome) => return TurnResult::Done(outcome),
        };

        state.conversation_chars += jsrt::utf16::len(message) as u64;
        state.history.push(user_message(message));

        let reservation = match self.reserve(state.live, state.run, attempt) {
            Ok(reservation) => reservation,
            Err(error) => {
                self.release(state.live, held);
                return TurnResult::Done(Outcome::Error(error));
            }
        };

        let response = state
            .engine
            .request_async(
                &state.system,
                &state.history,
                tranche,
                &state.live.options,
                state.deadline,
                state.signal,
            )
            .await;

        let charged = response
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map_or(0, |reply| charged_tokens(&reply.usage));
        self.settle_request(
            state.live,
            held,
            tranche,
            response.as_ref().ok().and_then(Option::as_ref),
            charged,
        );
        let (status, usage) = request_settlement(&response, state.signal);
        self.settle(reservation, status, usage);

        match response {
            Ok(Some(reply)) => self.finish_converse_reply(state, attempt, reply),
            Ok(None) => TurnResult::Done(Outcome::Error("cancelled".into())),
            Err(error) => TurnResult::Done(Outcome::Error(format!(
                "frame request failed: {}",
                JsonValue::String(error)
            ))),
        }
    }

    async fn converse_async(
        &self,
        live: &Live,
        signal: &Signal,
        run: Option<&FrameExecution>,
    ) -> Outcome {
        let engine = live.engine();
        let system = frame_system(&live.options);
        let mut message = Self::seed_prompt(live, &engine);
        let mut state = ConverseState {
            live,
            signal,
            run,
            engine,
            conversation_chars: jsrt::utf16::len(&system) as u64,
            system,
            deadline: Instant::now() + live.options.timeout,
            history: Vec::new(),
        };

        for attempt in 0u64.. {
            match self.converse_turn_async(&mut state, attempt, &message).await {
                TurnResult::Done(outcome) => return outcome,
                TurnResult::Retry(next) => message = next,
            }
        }
        unreachable!("the attempt counter is unbounded")
    }

    fn converse(&self, live: &Live, signal: &Signal, run: Option<&FrameExecution>) -> Outcome {
        ultron_async::block_on(self.converse_async(live, signal, run))
    }

    fn build_code_agent(
        self: &Arc<Self>,
        live: &Arc<Live>,
        run: &FrameExecution,
        tasks: &Arc<dyn FrameTasks>,
        engine: &Engine,
        system: &str,
        deadline: Instant,
    ) -> Result<(Agent, PendingHold), String> {
        let tool = tasks.code_tool(&run.lane)?;
        let pending: PendingHold = Arc::default();
        let context_use: Arc<Mutex<Option<u64>>> = Arc::default();
        let meter_use = context_use.clone();
        tasks.frame_context(
            &run.lane,
            &engine.model,
            Arc::new(move || *lock(&meter_use)),
        );

        let stream = BudgetedStream {
            session: self.clone(),
            live: live.clone(),
            pending: pending.clone(),
            deadline,
            signal: run.signal.clone(),
            context_use,
            tasks: tasks.clone(),
            lane: run.lane.clone(),
            root: run.usage_root.clone(),
        };

        let mut agent_options = AgentOptions::new(engine.model.clone());
        agent_options.system_prompt = Some(system.to_string());
        agent_options.tools = vec![tool];
        let (gate_tasks, gate_lane, gate_root) =
            (tasks.clone(), run.lane.clone(), run.usage_root.clone());
        agent_options.before_tool_call = Some(Arc::new(move |_, _| {
            let decision = gate_tasks.gate_tool(&gate_lane, gate_root.as_deref());
            Box::pin(async move {
                Ok(
                    decision.map(|(reason, terminate)| agent::BeforeToolCallResult {
                        block: true,
                        reason: Some(reason),
                        terminate: Some(terminate),
                    }),
                )
            })
        }));
        agent_options.thinking_level = live
            .options
            .thinking
            .clone()
            .filter(|_| engine.model.reasoning)
            .unwrap_or_else(|| "off".into());

        Ok((Agent::new(agent_options, Box::new(stream)), pending))
    }

    fn finish_code_attempt(
        &self,
        state: &mut CodeConverseState<'_>,
        reservation: Option<JsonValue>,
        attempt: u64,
        replies: Vec<AssistantMessage>,
    ) -> TurnResult {
        let status = if state.run.signal.is_aborted() {
            "cancelled"
        } else {
            "succeeded"
        };
        self.settle(reservation, status, measured(&replies));
        add_measured(state.live, &replies);

        if state.run.signal.is_aborted() {
            return TurnResult::Done(Outcome::Error("cancelled".into()));
        }
        if let Some(exhausted) = lock(&state.live.frame).exhausted.clone() {
            return TurnResult::Done(Outcome::Incomplete("budget_exhausted", exhausted));
        }

        let Some(reply) = replies.last() else {
            return TurnResult::Done(Outcome::Error("frame run did not complete: failed".into()));
        };
        if let Some(outcome) = failed_reply(reply) {
            return TurnResult::Done(outcome);
        }

        let text = reply_text(reply);
        state.conversation_chars += jsrt::utf16::len(&text) as u64;
        match self.judge(state.live, attempt, text) {
            Ok(outcome) => TurnResult::Done(outcome),
            Err(next) => TurnResult::Retry(next),
        }
    }

    fn converse_with_code_turn(
        &self,
        state: &mut CodeConverseState<'_>,
        attempt: u64,
        message: &str,
    ) -> TurnResult {
        let estimate = estimate_tokens(state.conversation_chars, message);
        let hold = match self.prepare_attempt(
            state.live,
            &state.engine,
            state.deadline,
            &state.run.signal,
            attempt,
            estimate,
        ) {
            Ok(hold) => hold,
            Err(outcome) => return TurnResult::Done(outcome),
        };

        *lock(&state.pending) = Some(hold);
        state.conversation_chars += jsrt::utf16::len(message) as u64;

        let reservation = match self.reserve(state.live, Some(state.run), attempt) {
            Ok(reservation) => reservation,
            Err(error) => {
                if let Some((held, _)) = lock(&state.pending).take() {
                    self.release(state.live, held);
                }
                return TurnResult::Done(Outcome::Error(error));
            }
        };

        let before = state.agent.messages.len();
        ultron_async::block_on(state.agent.prompt_text(message, Vec::new()));
        if let Some((held, _)) = lock(&state.pending).take() {
            self.release(state.live, held);
        }

        let replies = assistant_replies(&state.agent.messages[before..]);
        self.finish_code_attempt(state, reservation, attempt, replies)
    }

    fn converse_with_code(self: &Arc<Self>, live: &Arc<Live>, run: &FrameExecution) -> Outcome {
        let Some(tasks) = self.tasks.get() else {
            return Outcome::Error("frames that run code need a task host".into());
        };

        let engine = live.engine();
        let deadline = Instant::now() + live.options.timeout;
        let system = frame_system(&live.options);
        let mut message = Self::seed_prompt(live, &engine);
        let (agent, pending) =
            match self.build_code_agent(live, run, tasks, &engine, &system, deadline) {
                Ok(built) => built,
                Err(error) => return Outcome::Error(error),
            };

        let control = agent.control();
        let listener = run.signal.on_abort(move |_| control.abort());
        let mut state = CodeConverseState {
            live,
            run,
            engine,
            deadline,
            pending,
            agent,
            conversation_chars: jsrt::utf16::len(&system) as u64,
        };
        let outcome = loop_code_attempts(self, &mut state, &mut message);
        if let Some(listener) = listener {
            run.signal.forget(listener);
        }
        outcome
    }

    fn window_error(&self, engine: &Engine, estimate: u64) -> Option<String> {
        let window = engine.model.context_window;
        if window == 0 || estimate + MIN_TRANCHE <= window {
            return None;
        }
        let provider = &engine.model.provider;
        let model_id = &engine.model.id;
        Some(format!(
            "context too large for {provider}/{model_id}: {}",
            format_args!(
                "about {estimate} tokens against a {window}-token window; pass smaller slices"
            )
        ))
    }

    fn claim(&self, live: &Live, estimate: u64) -> Option<(u64, u64)> {
        let mut ledger = lock(&self.ledger);
        let mut frame = lock(&live.frame);
        let held = frame.call_held;
        frame.call_held = false;
        let model_max = live.engine().model.max_tokens;
        ledger.claim(live.node, estimate, model_max, held)
    }

    fn release(&self, live: &Live, held: u64) {
        let mut ledger = lock(&self.ledger);
        ledger.release(live.node, Kind::Calls, 1);
        ledger.release(live.node, Kind::Tokens, held);
    }

    fn settle_request(
        &self,
        live: &Live,
        held: u64,
        tranche: u64,
        reply: Option<&AssistantMessage>,
        charged: u64,
    ) {
        let mut ledger = lock(&self.ledger);
        ledger.release(live.node, Kind::Calls, 1);
        ledger.release(live.node, Kind::Tokens, held);
        if reply.is_some() {
            ledger.charge(live.node, Kind::Calls, 1);
            ledger.charge(live.node, Kind::Tokens, charged);
        }
        drop(ledger);

        if let Some(reply) = reply {
            record_request(live, tranche, held, charged, reply.stop_reason);
        }
    }

    fn judge(&self, live: &Live, attempt: u64, text: String) -> Result<Outcome, String> {
        let options = &live.options;
        let output = bounded(&text, OUTPUT_PREVIEW_CHARS);
        let mut frame = lock(&live.frame);
        frame.outputs.push(output.clone());
        if frame.outputs.len() > LAST_OUTPUTS {
            frame.outputs.remove(0);
        }

        let make_record = |error: Option<&str>| {
            let mut record = JsonMap::new();
            record.insert("attempt".into(), JsonValue::from(attempt));
            record.insert("at".into(), JsonValue::from(jsrt::date::now_ms() as u64));
            record.insert("output".into(), JsonValue::from(output.clone()));
            if let Some(error) = error {
                record.insert("error".into(), JsonValue::from(error));
            }
            JsonValue::Object(record)
        };

        let error = if jsrt::string::trim(&text).is_empty() {
            "the reply is empty".to_string()
        } else {
            let parsed = match &options.contract {
                None => Ok(JsonValue::String(text)),
                Some(contract) => parse_reply(&text, contract),
            };
            match parsed {
                Ok(value) => {
                    frame.attempts.push(make_record(None));
                    return Ok(Outcome::Complete(value));
                }
                Err(error) => error,
            }
        };

        frame.attempts.push(make_record(Some(&error)));
        if attempt >= options.max_repairs {
            return Ok(Outcome::Incomplete(
                "contract_unmet",
                format!("no valid answer after {} attempt(s): {error}", attempt + 1),
            ));
        }

        let fallback = json_obj([
            ("type", JsonValue::from("string")),
            ("minLength", JsonValue::from(1u64)),
        ]);
        Err(repair_prompt(
            &error,
            options.contract.as_ref().unwrap_or(&fallback),
        ))
    }

    fn finalize(&self, live: &Arc<Live>) {
        if live.finalized.swap(true, Ordering::SeqCst) {
            return;
        }
        lock(&live.frame).ended_at = Some(jsrt::date::now_ms() as u64);
        let outcome = live.outcome();
        let (document, summary) = {
            let mut ledger = lock(&self.ledger);
            let frame = lock(&live.frame);
            let spec = live.spec();
            (
                trace::trace(&mut ledger, &live.budget, &frame, &spec, outcome.as_ref()),
                trace::summary(&ledger, &live.budget, &frame, outcome.as_ref()),
            )
        };

        lock(&self.traces).write(&live.id, &document, summary);
        lock(&self.live).retain(|other| !Arc::ptr_eq(other, live));
        for view in &mut lock(&live.frame).views {
            view.text = String::new();
        }
    }

    pub(crate) fn observation(&self, live: &Live) -> JsonValue {
        let outcome = live
            .outcome()
            .unwrap_or_else(|| Outcome::Error("frame did not run".into()));
        let mut ledger = lock(&self.ledger);
        let frame = lock(&live.frame);
        let mut out = JsonMap::new();
        let complete = matches!(outcome, Outcome::Complete(_));

        match outcome {
            Outcome::Complete(value) => {
                out.insert("status".into(), JsonValue::from("complete"));
                out.insert("value".into(), value);
            }
            Outcome::Incomplete(reason, detail) => {
                out.insert("status".into(), JsonValue::from("incomplete"));
                out.insert("reason".into(), JsonValue::from(reason));
                let detail = incomplete_detail(reason, detail, live, &ledger);
                out.insert("detail".into(), JsonValue::from(detail));
            }
            Outcome::Error(error) => {
                out.insert("status".into(), JsonValue::from("error"));
                out.insert("error".into(), JsonValue::from(error));
            }
        }

        out.insert("trace_id".into(), JsonValue::from(frame.id.clone()));
        if let Some(task) = &frame.task_id {
            out.insert("task_id".into(), JsonValue::from(task.clone()));
        }
        out.insert("spent".into(), frame.spent(&ledger));
        out.insert(
            "remaining".into(),
            frame.remaining(&mut ledger, live.options.depth),
        );
        if !complete {
            let outputs: Vec<JsonValue> = frame.outputs.iter().cloned().map(JsonValue::from).collect();
            out.insert("last_outputs".into(), JsonValue::Array(outputs));
        }

        JsonValue::Object(out)
    }

    pub(crate) fn budget_reply(&self, budget: &Budget) -> JsonValue {
        let mut ledger = lock(&self.ledger);
        let mut reply = budget.snapshot(&ledger);
        let remaining = json_obj([
            (
                "calls",
                ledger
                    .available(budget.node, Kind::Calls)
                    .map_or(JsonValue::Null, JsonValue::from),
            ),
            (
                "tokens",
                ledger
                    .available(budget.node, Kind::Tokens)
                    .map_or(JsonValue::Null, JsonValue::from),
            ),
            ("depth", JsonValue::from(budget.depth)),
        ]);
        if let JsonValue::Object(map) = &mut reply {
            map.insert("remaining".into(), remaining);
        }
        reply
    }

    pub(crate) fn measured(&self, live: &Live) -> (u64, u64, f64) {
        lock(&live.frame).measured
    }

    pub(crate) fn list(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let live: Vec<Arc<Live>> = lock(&self.live).clone();
        let build_view = |live: &Live, full: bool| {
            let outcome = live.outcome();
            let mut ledger = lock(&self.ledger);
            let frame = lock(&live.frame);
            if full {
                trace::trace(&mut ledger, &live.budget, &frame, &live.spec(), outcome.as_ref())
            } else {
                trace::summary(&ledger, &live.budget, &frame, outcome.as_ref())
            }
        };

        let summaries: Vec<JsonValue> = live.iter().map(|frame| build_view(frame, false)).collect();
        let by_id = |id: &str| {
            live.iter()
                .find(|frame| frame.id == id)
                .map(|frame| build_view(frame, true))
        };
        lock(&self.traces).list(payload, &by_id, &summaries)
    }
}

fn record_request(
    live: &Live,
    tranche: u64,
    held: u64,
    charged: u64,
    stop_reason: StopReason,
) {
    let mut frame = lock(&live.frame);
    if frame.requests.len() >= trace::TRACE_REQUEST_LIMIT {
        return;
    }
    frame.requests.push(json_obj([
        ("at", JsonValue::from(jsrt::date::now_ms() as u64)),
        ("tranche", JsonValue::from(tranche)),
        ("held", JsonValue::from(held)),
        ("charged", JsonValue::from(charged)),
        ("status", stop_reason.to_json()),
    ]));
}

fn incomplete_detail(reason: &str, detail: String, live: &Live, ledger: &Ledger) -> String {
    if reason != "budget_exhausted" || !live.budget.default_tokens {
        return detail;
    }
    let limit = ledger.nodes[live.budget.node]
        .tokens
        .limit
        .unwrap_or_default();
    let hint = "pass budget=Budget(tokens=...) to allow more";
    format!("{detail} (rlm.map's default budget is {limit} tokens; {hint})")
}

fn exhausted_detail(attempt: u64) -> String {
    if attempt == 0 {
        "the budget cannot cover the first request".to_string()
    } else {
        format!("the budget ran out after {attempt} attempt(s) without a valid answer")
    }
}

fn user_message(text: &str) -> Message {
    Message::User(ai::UserMessage {
        content: ai::UserMessageContent::Text(text.to_string()),
        timestamp: 0,
    })
}

fn reply_text(reply: &AssistantMessage) -> String {
    reply
        .content
        .iter()
        .filter_map(|part| match part {
            AssistantContent::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn failed_reply(reply: &AssistantMessage) -> Option<Outcome> {
    let limited = reply
        .diagnostics
        .iter()
        .flatten()
        .any(|diag| diag.kind == "provider_usage_limit");
    if limited {
        let detail = reply
            .error_message
            .clone()
            .unwrap_or_else(|| "the provider's usage limit is reached".into());
        return Some(Outcome::Incomplete("usage_limit", detail));
    }

    if matches!(reply.stop_reason, StopReason::Error | StopReason::Aborted) {
        let status = if reply.stop_reason == StopReason::Aborted {
            "aborted"
        } else {
            "failed"
        };
        let error = reply.error_message.clone().unwrap_or_default();
        let detail = json_obj([("message", JsonValue::from(error))]);
        return Some(Outcome::Error(format!(
            "frame run did not complete: {status} ({detail})"
        )));
    }
    None
}

fn measured(replies: &[AssistantMessage]) -> Option<JsonValue> {
    if replies.is_empty()
        || replies
            .iter()
            .any(|reply| reply.stop_reason == StopReason::Error)
    {
        return None;
    }

    let (mut input, mut output, mut total, mut cost) = (0u64, 0u64, 0u64, 0.0_f64);
    for reply in replies {
        input += reply.usage.input;
        output += reply.usage.output;
        total += reply.usage.total_tokens;
        cost += reply.usage.cost.total;
    }
    Some(json_obj([
        ("inputTokens", JsonValue::from(input)),
        ("outputTokens", JsonValue::from(output)),
        ("totalTokens", JsonValue::from(total)),
        ("cost", jsrt::json::number(cost)),
    ]))
}

fn add_measured(live: &Live, replies: &[AssistantMessage]) {
    let mut frame = lock(&live.frame);
    for reply in replies {
        frame.measured.0 += reply.usage.input;
        frame.measured.1 += reply.usage.output;
        frame.measured.2 += reply.usage.cost.total;
    }
}

fn unsent(engine: &Engine, stop_reason: StopReason, error: String) -> AssistantMessage {
    AssistantMessage {
        content: Vec::new(),
        api: engine.model.api.clone(),
        provider: engine.model.provider.clone(),
        model: engine.model.id.clone(),
        response_model: None,
        response_id: None,
        provider_thinking_level: None,
        diagnostics: None,
        usage: ai::Usage::default(),
        stop_reason,
        deferred: None,
        error_message: Some(error),
        raw_stop_reason: None,
        end_turn: None,
        provider_metadata: None,
        timestamp: jsrt::date::now_ms(),
    }
}

struct BudgetedStream {
    session: Arc<FrameSession>,
    live: Arc<Live>,
    pending: PendingHold,
    deadline: Instant,
    signal: Signal,
    context_use: Arc<Mutex<Option<u64>>>,
    tasks: Arc<dyn FrameTasks>,
    lane: String,
    root: Option<String>,
}

impl BudgetedStream {
    async fn run_stream(
        &self,
        context: &ai::TranscriptContext,
        options: &ai::SimpleStreamOptions,
        sink: &mut ai::EventSink<'_>,
    ) -> AssistantMessage {
        let session = &self.session;
        let live = &self.live;
        let engine = &live.engine();
        let mut options = options.clone();
        let gated;

        let context = match self.tasks.gate_request(&self.lane, self.root.as_deref()) {
            FrameGate::Allow => context,
            FrameGate::Block(reason) => {
                if let Some((held, _)) = lock(&self.pending).take() {
                    session.release(live, held);
                }
                return unsent(engine, StopReason::Error, reason);
            }
            FrameGate::Final(note) => {
                options.tool_choice = Some("none".into());
                let mut messages = context.messages.clone();
                messages.push(user_message(&note));
                gated = ai::TranscriptContext { messages };
                &gated
            }
        };

        let hold = lock(&self.pending).take().or_else(|| {
            let encoded = ultron_json::to_json_string(context);
            let estimate = (encoded.len() as u64).div_ceil(4) + REQUEST_OVERHEAD_TOKENS;
            session.claim(live, estimate)
        });
        let Some((held, tranche)) = hold else {
            lock(&live.frame).exhausted = Some(FOLLOW_UP_EXHAUSTED.into());
            return unsent(
                engine,
                StopReason::Error,
                format!("Inference frame {}: {FOLLOW_UP_EXHAUSTED}", live.id),
            );
        };

        engine.prepare(&mut options, tranche, live.options.contract.as_ref());
        let response = engine
            .stream(context, &options, sink, self.deadline, &self.signal)
            .await;
        let charged = match &response {
            Ok(Some(reply)) => charged_tokens(&reply.usage),
            _ => 0,
        };
        session.settle_request(
            live,
            held,
            tranche,
            response.as_ref().ok().and_then(Option::as_ref),
            charged,
        );

        if let Ok(Some(reply)) = &response {
            self.tasks.charge_turn(self.root.as_deref(), reply);
            let mut messages = context.messages.clone();
            messages.push(Message::Assistant(reply.clone()));
            *lock(&self.context_use) =
                Some(ai::transcript::estimate_context_tokens(&messages).tokens);
        }

        match response {
            Ok(Some(reply)) => reply,
            Ok(None) => unsent(engine, StopReason::Aborted, "cancelled".into()),
            Err(error) => unsent(engine, StopReason::Error, error),
        }
    }
}

impl StreamFn for BudgetedStream {
    fn stream<'a>(
        &'a self,
        _model: &'a ai::Model,
        context: &'a ai::TranscriptContext,
        options: &'a ai::SimpleStreamOptions,
        sink: &'a mut ai::EventSink<'_>,
    ) -> ai::http::BoxFuture<'a, AssistantMessage> {
        Box::pin(self.run_stream(context, options, sink))
    }
}

//! Data model and defensive parsing for the live RLM views (experimental/rlm-visualizer.ts). The TUI polls read-only
//! inspections (`agents.status {graph: true}`, `instances.list`, `rlm.pool`, `rlm.frames`, `ctx.state`) and reads the
//! root turn's `rlm` cells from the lane transcript; this module turns them into an [`RlmSnapshot`].

mod transcript;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use theme::Theme;
use ultron_json::JsonValue as Value;

use super::flat;
use crate::bold;
use jsrt::{number, utf16};
use theme::Fg;

pub use transcript::{RunningTool, TranscriptView, extract_root_cell, extract_turn};

/// A task's result (`agents.status`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmTaskResult {
    pub status: Option<String>,
    /// Present (possibly `null`) when the payload had a `value` key.
    pub value: Option<Value>,
    pub error: Option<String>,
    /// Bounded result preview (`agents.status {graph: true}`).
    pub preview: Option<String>,
}

/// A task's workflow node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmWorkflowMembership {
    pub run: String,
    pub node: String,
    pub depends_on: Vec<String>,
    pub join: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmTask {
    pub id: String,
    pub definition: String,
    pub state: String,
    pub parent_id: Option<String>,
    pub result: Option<RlmTaskResult>,
    pub lane: Option<String>,
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
    pub cost: Option<f64>,
    pub tokens: Option<f64>,
    pub input: Option<String>,
    pub fetch: Option<String>,
    pub workflow: Option<RlmWorkflowMembership>,
    pub model: Option<String>,
    /// The `name` an `rlm.spawn` child was given (the worker's subagent listing).
    pub name: Option<String>,
    pub turns: Option<f64>,
    pub tool_call_count: Option<f64>,
    pub last_text: Option<String>,
    pub worktree: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmWorkflowNode {
    pub id: String,
    pub definition: String,
    pub depends_on: Vec<String>,
    pub join: String,
    pub status: Option<String>,
    pub reason: Option<String>,
}

/// A `workflows.run` plan from `agents.status {graph: true}`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmWorkflowRun {
    pub run: String,
    pub parent_id: Option<String>,
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
    pub nodes: Vec<RlmWorkflowNode>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmReservation {
    pub task_id: Option<String>,
    pub admitted_at: Option<f64>,
}

/// The root's usage (`agents.status` `usage`, read leniently).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmUsage {
    pub root_id: Option<String>,
    pub admitted_tasks: Option<f64>,
    pub remaining_wall_ms: Option<f64>,
    pub started_at: Option<f64>,
    pub deadline_at: Option<f64>,
    /// `usage.cost`, `usage.totalTokens`.
    pub usage_cost: Option<f64>,
    pub usage_total_tokens: Option<f64>,
    pub reservations: Vec<RlmReservation>,
    pub spent_usd: Option<f64>,
    pub max_cost_usd: Option<f64>,
    pub turns: Option<f64>,
    pub turn_tokens: Option<f64>,
    pub max_total_turns: Option<f64>,
    pub max_total_tokens: Option<f64>,
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&Value::Null)
}

impl RlmUsage {
    /// The usage object as the worker sends it.
    pub fn from_json(v: &Value) -> Option<RlmUsage> {
        if !v.is_object() {
            return None;
        }
        let num = |v: &Value| v.as_f64();
        let str_val = |v: &Value| v.as_str().map(str::to_string);
        let usage = field(v, "usage");
        let cost = field(v, "cost");
        let turns = field(v, "turns");
        let reservations = field(v, "reservations")
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| RlmReservation {
                task_id: str_val(field(r, "taskId")),
                admitted_at: num(field(r, "admittedAt")),
            })
            .collect();

        Some(RlmUsage {
            root_id: str_val(field(v, "rootId")),
            admitted_tasks: num(field(v, "admittedTasks")),
            remaining_wall_ms: num(field(v, "remainingWallMs")),
            started_at: num(field(v, "startedAt")),
            deadline_at: num(field(v, "deadlineAt")),
            usage_cost: num(field(usage, "cost")),
            usage_total_tokens: num(field(usage, "totalTokens")),
            reservations,
            spent_usd: num(field(cost, "spentUsd")),
            max_cost_usd: num(field(cost, "maxCostUsd")),
            turns: num(field(turns, "turns")),
            turn_tokens: num(field(turns, "tokens")),
            max_total_turns: num(field(turns, "maxTotalTurns")),
            max_total_tokens: num(field(turns, "maxTotalTokens")),
        })
    }
}

/// The root's limits.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmLimits {
    pub max_admitted_tasks: Option<f64>,
    pub max_wall_ms: Option<f64>,
    pub max_cost_usd: Option<f64>,
    pub max_total_tokens: Option<f64>,
    pub max_total_turns: Option<f64>,
}

impl RlmLimits {
    pub fn from_json(v: &Value) -> Option<RlmLimits> {
        if !v.is_object() {
            return None;
        }
        Some(RlmLimits {
            max_admitted_tasks: field(v, "maxAdmittedTasks").as_f64(),
            max_wall_ms: field(v, "maxWallMs").as_f64(),
            max_cost_usd: field(v, "maxCostUsd").as_f64(),
            max_total_tokens: field(v, "maxTotalTokens").as_f64(),
            max_total_turns: field(v, "maxTotalTurns").as_f64(),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmPoolLane {
    pub lane: String,
    pub running: f64,
    pub pinned_by: Vec<String>,
    pub memory_bytes: Option<f64>,
}

/// A file-write guard's counters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmGuard {
    pub name: String,
    pub checks: f64,
    pub blocked: f64,
    pub unchecked: f64,
    pub after_checks: f64,
    pub after_findings: f64,
    pub turn_ms: f64,
    pub total_ms: f64,
}

/// The kernel pool (`rlm.pool`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmPool {
    pub live: f64,
    pub max_live: f64,
    pub lanes: Vec<RlmPoolLane>,
    pub evictions: Option<f64>,
    pub memory_bytes: Option<f64>,
    pub memory_cap_bytes: Option<f64>,
    pub guards: Option<Vec<RlmGuard>>,
}

/// A frame's shared budget node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmBudget {
    pub id: String,
    pub calls: Option<f64>,
    pub tokens: Option<f64>,
    pub depth: f64,
}

/// A string field that may be absent, `null`, or a string (`taskId`, `callerTaskId`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Tri {
    #[default]
    Absent,
    Null,
    Some(String),
}

impl Tri {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Tri::Some(s) => Some(s),
            _ => None,
        }
    }
}

/// One inference frame (`rlm.frames`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmFrame {
    pub id: String,
    pub status: String,
    pub reason: Option<String>,
    pub task: String,
    pub spent_calls: f64,
    pub spent_tokens: f64,
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
    pub task_id: Tri,
    pub kind: Option<String>,
    pub batch: Option<f64>,
    pub caller_task_id: Tri,
    pub lane: Option<String>,
    pub budget: Option<RlmBudget>,
}

/// A host-owned shell job.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmJob {
    pub id: String,
    pub status: String,
    pub command: String,
    pub exit_code: Option<f64>,
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
    pub lane: Option<String>,
    pub tail: Option<String>,
}

/// An extension/MCP tool call from the REPL, or a tool the model called directly.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmToolCall {
    pub id: String,
    pub name: String,
    pub label: String,
    pub status: String,
    /// `repl` or `native`.
    pub native: bool,
    pub lane: Option<String>,
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
    pub input: Option<String>,
    pub preview: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CellStatus {
    #[default]
    Running,
    Ok,
    Error,
}

/// One root `rlm` cell.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmRootCell {
    pub tool_call_id: String,
    pub code: String,
    pub status: CellStatus,
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
    pub output: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmProgress {
    pub classification: String,
    pub receipts: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RlmTiming {
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
}

/// The current root turn.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmTurn {
    pub started_at: Option<f64>,
    pub prompt: Option<String>,
}

/// One forgotten or pinned context item.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmContextItem {
    pub id: String,
    pub kind: Option<String>,
    pub preview: Option<String>,
    pub source: Option<String>,
    pub reason: Option<String>,
}

/// Root context control state (`ctx.state`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmContextState {
    pub forgotten: Vec<RlmContextItem>,
    pub forgotten_count: f64,
    pub collapsed_count: f64,
    pub pinned: Vec<RlmContextItem>,
    pub pinned_count: f64,
    pub notes: f64,
}

/// Everything the views draw.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RlmSnapshot {
    pub now: f64,
    pub tasks: Vec<RlmTask>,
    pub usage: Option<RlmUsage>,
    pub limits: Option<RlmLimits>,
    pub pool: Option<RlmPool>,
    pub root_cell: Option<RlmRootCell>,
    /// Task ids that belong to an open retained instance.
    pub retained: HashSet<String>,
    pub progress: HashMap<String, RlmProgress>,
    pub timing: HashMap<String, RlmTiming>,
    /// Recent inference frames, newest first.
    pub frames: Vec<RlmFrame>,
    pub jobs: Vec<RlmJob>,
    pub tool_calls: Vec<RlmToolCall>,
    /// Last inspection failure.
    pub error: Option<String>,
    pub context: Option<RlmContextState>,
    /// Root `rlm` cells of the current turn, oldest first.
    pub cells: Vec<RlmRootCell>,
    pub turn: Option<RlmTurn>,
    pub truncated_tasks: Option<f64>,
    pub workflows: Vec<RlmWorkflowRun>,
}

type FgFn = Rc<dyn Fn(Fg, &str) -> String>;
type BoldFn = Rc<dyn Fn(&str) -> String>;

/// Fg hooks: the theme in the TUI, identity in tests (`PLAIN_STYLE`).
#[derive(Clone)]
pub struct RlmStyle {
    pub fg: FgFn,
    pub bold: BoldFn,
}

impl RlmStyle {
    pub fn plain() -> RlmStyle {
        RlmStyle {
            fg: Rc::new(|_, t| t.to_string()),
            bold: Rc::new(|s: &str| s.to_string()),
        }
    }

    /// `rlmStyle` of client-tui.ts: `theme.fg` and `theme.bold`.
    pub fn themed(theme: Rc<Theme>) -> RlmStyle {
        RlmStyle {
            fg: Rc::new(move |c, t| theme.fg(c, t)),
            bold: Rc::new(bold),
        }
    }

    pub fn fg(&self, color: Fg, text: &str) -> String {
        (self.fg)(color, text)
    }

    pub fn bold(&self, text: &str) -> String {
        (self.bold)(text)
    }
}

const TERMINAL: [&str; 4] = ["completed", "failed", "cancelled", "interrupted"];

pub fn is_active_state(state: &str) -> bool {
    !TERMINAL.contains(&state)
}

/// Whitespace collapsed, at most 200 UTF-16 units.
pub(crate) fn one_line(text: &str) -> String {
    flat(text, 200)
}

/// The id without `ultron-task-`/`ultron-instance-`, first 8 characters.
pub fn short_id(id: &str) -> String {
    let rest = id
        .strip_prefix("ultron-task-")
        .or_else(|| id.strip_prefix("ultron-instance-"))
        .unwrap_or(id);
    utf16::head_lossy(rest, 8)
}

pub fn format_duration(ms: f64) -> String {
    if ms < 1000.0 {
        return format!("{}ms", number::to_string(ms.round()));
    }
    let seconds = ms / 1000.0;
    if seconds < 10.0 {
        return format!("{}s", number::to_fixed(seconds, 1));
    }
    if seconds < 60.0 {
        return format!("{}s", seconds.floor());
    }
    let minutes = (seconds / 60.0).floor();
    if minutes < 60.0 {
        let rest = (seconds % 60.0).floor();
        return if rest == 0.0 || minutes >= 10.0 {
            format!("{minutes}m")
        } else {
            format!("{minutes}m{rest}s")
        };
    }
    let hours = (minutes / 60.0).floor();
    let rest = minutes % 60.0;
    if rest == 0.0 {
        format!("{hours}h")
    } else {
        format!("{hours}h{rest}m")
    }
}

/// Tracks first-seen and finished times (task records carry no timestamps).
#[derive(Clone, Debug, Default)]
pub struct RlmClock {
    marks: HashMap<String, RlmTiming>,
}

impl RlmClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mark(
        &mut self,
        key: &str,
        active: bool,
        now: f64,
        known_start: Option<f64>,
    ) -> RlmTiming {
        let Some(mark) = self.marks.get_mut(key) else {
            let started_at = active.then(|| known_start.unwrap_or(now));
            let mark = RlmTiming {
                started_at,
                ended_at: None,
            };
            self.marks.insert(key.to_string(), mark);
            return mark;
        };
        if active {
            if let Some(start) = known_start {
                mark.started_at = Some(start);
            }
            mark.started_at.get_or_insert(now);
            mark.ended_at = None;
        } else if mark.started_at.is_some() && mark.ended_at.is_none() {
            mark.ended_at = Some(now);
        }
        *mark
    }

    pub fn timings(
        &mut self,
        tasks: &[RlmTask],
        usage: Option<&RlmUsage>,
        now: f64,
    ) -> HashMap<String, RlmTiming> {
        let mut admitted = HashMap::new();
        for r in usage.map_or(&[][..], |u| u.reservations.as_slice()) {
            if let (Some(id), Some(at)) = (&r.task_id, r.admitted_at) {
                admitted.insert(id.clone(), at);
            }
        }
        tasks
            .iter()
            .map(|t| {
                let timing = self.mark(
                    &format!("task:{}", t.id),
                    is_active_state(&t.state),
                    now,
                    admitted.get(&t.id).copied(),
                );
                (t.id.clone(), timing)
            })
            .collect()
    }
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// A finite number field.
fn n(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|x| x.is_finite())
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentsStatus {
    pub truncated_tasks: Option<f64>,
    pub tasks: Vec<RlmTask>,
    pub usage: Option<RlmUsage>,
    pub limits: Option<RlmLimits>,
    pub jobs: Vec<RlmJob>,
    pub tool_calls: Vec<RlmToolCall>,
    pub workflows: Vec<RlmWorkflowRun>,
}

fn parse_task(t: &Value) -> Option<RlmTask> {
    if !t.is_object() {
        return None;
    }
    let id = s(t, "id")?;
    let state = s(t, "state")?;
    let result = t
        .get("result")
        .filter(|r| r.is_object())
        .map(|r| RlmTaskResult {
            status: s(r, "status"),
            value: r.get("value").cloned(),
            error: s(r, "error"),
            preview: s(r, "preview"),
        });

    let w = field(t, "workflow");
    let workflow = (w.is_object() && field(w, "run").is_string() && field(w, "node").is_string())
        .then(|| RlmWorkflowMembership {
            run: s(w, "run").unwrap_or_default(),
            node: s(w, "node").unwrap_or_default(),
            depends_on: strings(field(w, "dependsOn")),
            join: s(w, "join").unwrap_or_else(|| "all".into()),
        });

    Some(RlmTask {
        id,
        definition: s(t, "definition").unwrap_or_else(|| "task".into()),
        state,
        parent_id: s(t, "parentId"),
        result,
        lane: s(t, "lane"),
        input: s(t, "input"),
        fetch: s(t, "fetch"),
        model: s(t, "model"),
        name: s(t, "name"),
        last_text: s(t, "lastText"),
        worktree: s(t, "worktree"),
        started_at: n(t, "startedAt"),
        ended_at: n(t, "endedAt"),
        cost: n(t, "cost"),
        tokens: n(t, "tokens"),
        turns: n(t, "turns"),
        tool_call_count: n(t, "toolCallCount"),
        workflow,
    })
}

fn parse_job(j: &Value) -> Option<RlmJob> {
    Some(RlmJob {
        id: s(j, "id")?,
        status: s(j, "status")?,
        command: s(j, "command").unwrap_or_default(),
        exit_code: j.get("exitCode").and_then(Value::as_f64),
        started_at: j.get("startedAt").and_then(Value::as_f64),
        ended_at: j.get("endedAt").and_then(Value::as_f64),
        lane: s(j, "lane"),
        tail: s(j, "tail"),
    })
}

fn parse_tool_call(c: &Value) -> Option<RlmToolCall> {
    let id = s(c, "id")?;
    let status = s(c, "status")?;
    let name = s(c, "name").unwrap_or_else(|| "tool".into());
    Some(RlmToolCall {
        id,
        label: s(c, "label").unwrap_or_else(|| name.clone()),
        name,
        status,
        native: field(c, "source").as_str() == Some("native"),
        started_at: c.get("startedAt").and_then(Value::as_f64),
        ended_at: c.get("endedAt").and_then(Value::as_f64),
        lane: s(c, "lane"),
        input: s(c, "input"),
        preview: s(c, "preview"),
        error: s(c, "error"),
    })
}

fn parse_workflow_run(r: &Value) -> Option<RlmWorkflowRun> {
    let run = s(r, "run")?;
    let nodes = field(r, "nodes")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|node| {
            Some(RlmWorkflowNode {
                id: s(node, "id")?,
                definition: s(node, "definition").unwrap_or_else(|| "task".into()),
                depends_on: strings(field(node, "dependsOn")),
                join: s(node, "join").unwrap_or_else(|| "all".into()),
                status: s(node, "status"),
                reason: s(node, "reason"),
            })
        })
        .collect();
    Some(RlmWorkflowRun {
        run,
        parent_id: s(r, "parentId"),
        started_at: n(r, "startedAt"),
        ended_at: n(r, "endedAt"),
        nodes,
    })
}

fn parse_list<T>(value: &Value, key: &str, parse: fn(&Value) -> Option<T>) -> Vec<T> {
    field(value, key)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(parse)
        .collect()
}

/// The `agents.status {graph: true}` answer.
pub fn parse_agents_status(value: &Value) -> AgentsStatus {
    let body = if value.is_object() {
        value
    } else {
        &Value::Null
    };
    let usage_value = field(body, "usage");
    let limits_value = field(body, "limits");
    let limits = if limits_value.is_object() {
        RlmLimits::from_json(limits_value)
    } else {
        RlmLimits::from_json(field(usage_value, "limits"))
    };

    AgentsStatus {
        truncated_tasks: field(body, "truncatedTasks").as_f64(),
        tasks: parse_list(body, "tasks", parse_task),
        usage: RlmUsage::from_json(usage_value),
        limits,
        jobs: parse_list(body, "jobs", parse_job),
        tool_calls: parse_list(body, "toolCalls", parse_tool_call),
        workflows: parse_list(body, "workflows", parse_workflow_run),
    }
}

/// `instances.list`: task ids owned by open retained instances.
pub fn parse_retained(value: &Value) -> HashSet<String> {
    let mut retained = HashSet::new();
    for instance in value.as_array().into_iter().flatten() {
        if field(instance, "state").as_str() != Some("open") {
            continue;
        }
        if let Some(id) = field(instance, "task_id").as_str() {
            retained.insert(id.to_string());
        }
        for invocation in field(instance, "invocations")
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(id) = field(invocation, "task_id").as_str() {
                retained.insert(id.to_string());
            }
        }
    }
    retained
}

fn parse_guard(g: &Value) -> Option<RlmGuard> {
    let count = |k: &str| field(g, k).as_f64().unwrap_or(0.0);
    Some(RlmGuard {
        name: s(g, "name")?,
        checks: count("checks"),
        blocked: count("blocked"),
        unchecked: count("unchecked"),
        after_checks: count("afterChecks"),
        after_findings: count("afterFindings"),
        turn_ms: count("turnMs"),
        total_ms: count("totalMs"),
    })
}

/// The `rlm.pool` answer.
pub fn parse_pool(value: &Value) -> Option<RlmPool> {
    let (Some(live), Some(max_live)) = (
        field(value, "live").as_f64(),
        field(value, "maxLive").as_f64(),
    ) else {
        return None;
    };
    let lanes = field(value, "lanes")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|lane| {
            Some(RlmPoolLane {
                lane: s(lane, "lane")?,
                running: field(lane, "running").as_f64().unwrap_or(0.0),
                pinned_by: strings(field(lane, "pinnedBy")),
                memory_bytes: n(lane, "memoryBytes"),
            })
        })
        .collect();
    let guards = field(value, "guards")
        .as_array()
        .map(|items| items.iter().filter_map(parse_guard).collect());
    Some(RlmPool {
        live,
        max_live,
        lanes,
        evictions: field(value, "evictions").as_f64(),
        memory_bytes: n(value, "memoryBytes"),
        memory_cap_bytes: n(value, "memoryCapBytes"),
        guards,
    })
}

fn tri(v: &Value, key: &str) -> Tri {
    match v.get(key) {
        Some(Value::String(s)) => Tri::Some(s.clone()),
        Some(Value::Null) => Tri::Null,
        _ => Tri::Absent,
    }
}

fn parse_frame(f: &Value) -> Option<RlmFrame> {
    let id = s(f, "id")?;
    let status = s(f, "status")?;
    let b = field(f, "budget");
    let budget = field(b, "id").as_str().map(|id| RlmBudget {
        id: id.to_string(),
        calls: field(b, "calls").as_f64(),
        tokens: field(b, "tokens").as_f64(),
        depth: field(b, "depth").as_f64().unwrap_or(0.0),
    });
    let spent = field(f, "spent");

    Some(RlmFrame {
        id,
        status,
        reason: s(f, "reason"),
        task: s(f, "task").unwrap_or_default(),
        spent_calls: field(spent, "calls").as_f64().unwrap_or(0.0),
        spent_tokens: field(spent, "tokens").as_f64().unwrap_or(0.0),
        started_at: f.get("startedAt").and_then(Value::as_f64),
        ended_at: f.get("endedAt").and_then(Value::as_f64),
        task_id: tri(f, "taskId"),
        caller_task_id: tri(f, "callerTaskId"),
        kind: s(f, "kind"),
        lane: s(f, "lane"),
        batch: n(f, "batch"),
        budget,
    })
}

/// The `rlm.frames` answer.
pub fn parse_frames(value: &Value) -> Vec<RlmFrame> {
    parse_list(value, "frames", parse_frame)
}

/// The `progress.assess` answer.
pub fn parse_progress(value: &Value) -> Option<RlmProgress> {
    Some(RlmProgress {
        classification: s(value, "classification")?,
        receipts: field(value, "receipts").as_array().map_or(0, Vec::len),
    })
}

/// The `ctx.state` answer.
pub fn parse_context_state(value: &Value) -> Option<RlmContextState> {
    if !value.is_object() {
        return None;
    }
    let list = |items: &Value| -> Vec<RlmContextItem> {
        items
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                Some(RlmContextItem {
                    id: s(item, "id")?,
                    kind: s(item, "kind"),
                    preview: s(item, "preview"),
                    source: s(item, "source"),
                    reason: s(item, "reason"),
                })
            })
            .collect()
    };
    let count = |v: &Value| v.as_f64().filter(|x| x.is_finite()).unwrap_or(0.0);
    Some(RlmContextState {
        forgotten: list(field(value, "forgotten")),
        forgotten_count: count(field(value, "forgottenCount")),
        collapsed_count: count(field(value, "collapsedCount")),
        pinned: list(field(value, "pinned")),
        pinned_count: count(field(value, "pinnedCount")),
        notes: count(field(value, "notes")),
    })
}

/// Context lines of the panel: a summary line, then the latest forgotten and pinned items (at most three each).
pub fn render_context_lines(context: Option<&RlmContextState>, style: &RlmStyle) -> Vec<String> {
    let Some(c) = context else { return Vec::new() };
    if c.forgotten_count + c.collapsed_count + c.pinned_count + c.notes == 0.0 {
        return Vec::new();
    }
    let mut lines = vec![style.fg(
        Fg::Muted,
        &format!(
            "context: {} forgotten · {} collapsed · {} pinned · {} notes",
            number::to_string(c.forgotten_count),
            number::to_string(c.collapsed_count),
            number::to_string(c.pinned_count),
            number::to_string(c.notes)
        ),
    )];
    let tail = |items: &[RlmContextItem]| items[items.len().saturating_sub(3)..].to_vec();
    for item in tail(&c.forgotten) {
        let why = match (&item.reason, &item.source) {
            (Some(r), _) if !r.is_empty() => format!(" ({})", one_line(r)),
            (_, Some(s)) if !s.is_empty() => format!(" ({s})"),
            _ => String::new(),
        };
        lines.push(style.fg(
            Fg::Dim,
            &format!(
                "  forgot {} {} {}{why}",
                short_id(&item.id),
                item.kind.clone().unwrap_or_default(),
                one_line(item.preview.as_deref().unwrap_or(""))
            ),
        ));
    }
    for item in tail(&c.pinned) {
        lines.push(style.fg(
            Fg::Dim,
            &format!(
                "  pinned {} {} {}",
                short_id(&item.id),
                item.kind.clone().unwrap_or_default(),
                one_line(item.preview.as_deref().unwrap_or(""))
            ),
        ));
    }
    lines
}

/// A root cell from its JSON form (`{toolCallId, code, status: running|ok|error, startedAt?, endedAt?, output?}`).
pub fn parse_cell(value: &Value) -> Option<RlmRootCell> {
    Some(RlmRootCell {
        tool_call_id: s(value, "toolCallId")?,
        code: s(value, "code").unwrap_or_default(),
        status: match value.get("status").and_then(Value::as_str) {
            Some("ok") => CellStatus::Ok,
            Some("error") => CellStatus::Error,
            _ => CellStatus::Running,
        },
        started_at: n(value, "startedAt"),
        ended_at: n(value, "endedAt"),
        output: s(value, "output"),
    })
}

fn parse_timing_map(value: &Value) -> HashMap<String, RlmTiming> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(id, t)| {
            let timing = RlmTiming {
                started_at: n(t, "startedAt"),
                ended_at: n(t, "endedAt"),
            };
            (id.clone(), timing)
        })
        .collect()
}

fn parse_progress_map(value: &Value) -> HashMap<String, RlmProgress> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(id, p)| Some((id.clone(), parse_progress(p)?)))
        .collect()
}

impl RlmSnapshot {
    /// A snapshot from the inspection payloads and the transcript-derived turn, in one JSON object:
    /// `{now, agentsStatus, instances, pool, frames, ctx, cells, turn: {startedAt?, prompt?}, rootCell, timing:
    /// {taskId: {startedAt?, endedAt?}}, progress: {taskId: progress.assess payload}, error}` (every key optional).
    /// `agentsStatus` is `agents.status {graph: true}`, `instances` `instances.list`, `pool` `rlm.pool`, `frames`
    /// `rlm.frames`, `ctx` `ctx.state`; `cells`/`turn`/`rootCell` come from [`extract_turn`]/[`extract_root_cell`]
    /// (JSON form of [`parse_cell`]), `timing` from [`RlmClock::timings`].
    pub fn from_wire(w: &Value) -> RlmSnapshot {
        let status = parse_agents_status(field(w, "agentsStatus"));
        let turn_val = field(w, "turn");
        let turn = turn_val.is_object().then(|| RlmTurn {
            started_at: n(turn_val, "startedAt"),
            prompt: s(turn_val, "prompt"),
        });

        RlmSnapshot {
            now: field(w, "now").as_f64().unwrap_or(0.0),
            tasks: status.tasks,
            usage: status.usage,
            limits: status.limits,
            jobs: status.jobs,
            tool_calls: status.tool_calls,
            workflows: status.workflows,
            truncated_tasks: status.truncated_tasks,
            pool: parse_pool(field(w, "pool")),
            retained: parse_retained(field(w, "instances")),
            frames: parse_frames(field(w, "frames")),
            context: parse_context_state(field(w, "ctx")),
            cells: parse_list(w, "cells", parse_cell),
            turn,
            root_cell: parse_cell(field(w, "rootCell")),
            timing: parse_timing_map(field(w, "timing")),
            progress: parse_progress_map(field(w, "progress")),
            error: s(w, "error"),
        }
    }
}

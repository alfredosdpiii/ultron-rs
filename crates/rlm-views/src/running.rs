//! The running-work panel: what the session has running in the background, one line each, between the transcript
//! and the editor, so the user sees it while they keep chatting. It lists the running shell jobs (`agents.status`'s
//! `jobs`), the subagents and other tasks still active (`rlm.list_subagents` and `agents.status`'s `tasks`) and the
//! root lane's detached cells (`rlm.detached`: cells whose `rlm` call returned while they kept running; each end
//! arrives as a `cell_done` event). It draws from what the RLM views poll and has no lines while nothing runs.

use theme::Fg;
use tui::{truncate_to_width, visible_width};
use ultron_json::JsonValue as Value;

use super::flat;
use super::visualizer::{
    RlmJob, RlmSnapshot, RlmStyle, RlmTask, format_duration, is_active_state, short_id,
};

/// Lines the panel takes at most (its `+N more` tail included).
pub const RUNNING_WORK_MAX_LINES: usize = 4;

/// A detached cell of the root lane (`rlm.detached`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DetachedCell {
    pub id: String,
    pub lane: String,
    /// Waiting on the host (an `rlm.collect` parked it), not running Python.
    pub parked: bool,
    /// Being cancelled.
    pub cancelling: bool,
    /// ms since the epoch.
    pub started_at: Option<f64>,
}

fn parse_detached_cell(cell: &Value) -> Option<DetachedCell> {
    let id = cell.get("cell").and_then(Value::as_str)?.to_string();
    let lane = cell.get("lane").and_then(Value::as_str).unwrap_or("main").to_string();
    let started_at = cell.get("startedAt").and_then(Value::as_f64).filter(|at| at.is_finite());
    Some(DetachedCell {
        id,
        lane,
        parked: cell.get("parked").and_then(Value::as_bool) == Some(true),
        cancelling: cell.get("cancelling").and_then(Value::as_bool) == Some(true),
        started_at,
    })
}

/// `rlm.detached`'s `{cells: [{cell, lane, parked, startedAt, cancelling?}]}`; anything unreadable is left out.
pub fn parse_detached_cells(value: &Value) -> Vec<DetachedCell> {
    value
        .get("cells")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(parse_detached_cell)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkKind {
    /// An `rlm.spawn` child.
    Agent,
    /// A typed agent task or background job (`agents.*`, `background.*`).
    Task,
    /// A host shell job (`rlm.jobs`).
    Job,
    /// A detached cell.
    Cell,
}

impl WorkKind {
    pub fn name(self) -> &'static str {
        match self {
            WorkKind::Agent => "agent",
            WorkKind::Task => "task",
            WorkKind::Job => "job",
            WorkKind::Cell => "cell",
        }
    }

    fn rank(self) -> u8 {
        match self {
            WorkKind::Agent => 0,
            WorkKind::Task => 1,
            WorkKind::Job => 2,
            WorkKind::Cell => 3,
        }
    }
}

/// One line of the panel.
#[derive(Clone, Debug, PartialEq)]
pub struct RunningWork {
    pub kind: WorkKind,
    /// What identifies it: the job or cell id, the short task id.
    pub id: String,
    /// What it is: the command, `name · model · state`, the definition, the cell's state.
    pub detail: String,
    /// Running (the accent dot), else waiting (a muted ring) or stopping (a warning dot).
    pub state: WorkState,
    /// ms since the epoch.
    pub started_at: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkState {
    Running,
    Waiting,
    Stopping,
}

fn running_job(job: &RlmJob) -> bool {
    job.status == "running"
}

/// Whether the panel has anything to show.
pub fn any_running_work(tasks: &[RlmTask], jobs: &[RlmJob], cells: &[DetachedCell]) -> bool {
    !cells.is_empty()
        || jobs.iter().any(running_job)
        || tasks.iter().any(|t| is_active_state(&t.state))
}

/// The definition without its `@version`.
fn definition_name(definition: &str) -> &str {
    match definition.rsplit_once('@') {
        Some((name, version))
            if !name.is_empty() && version.chars().all(|c| c.is_ascii_digit()) =>
        {
            name
        }
        _ => definition,
    }
}

fn task_work_item(task: &RlmTask, snapshot: &RlmSnapshot) -> RunningWork {
    let child = task.definition == "rlm-child@1";
    let mut detail: Vec<&str> = Vec::new();
    if child {
        detail.extend(task.name.as_deref());
    } else {
        detail.push(
            task.workflow
                .as_ref()
                .map_or(definition_name(&task.definition), |w| w.node.as_str()),
        );
    }
    detail.extend(task.model.as_deref());
    detail.push(&task.state);
    RunningWork {
        kind: if child {
            WorkKind::Agent
        } else {
            WorkKind::Task
        },
        id: short_id(&task.id),
        detail: detail.join(" · "),
        state: if task.state == "running" {
            WorkState::Running
        } else {
            WorkState::Waiting
        },
        started_at: task
            .started_at
            .or_else(|| snapshot.timing.get(&task.id).and_then(|t| t.started_at)),
    }
}

fn job_work_item(job: &RlmJob) -> RunningWork {
    RunningWork {
        kind: WorkKind::Job,
        id: job.id.clone(),
        detail: flat(&job.command, 200),
        state: WorkState::Running,
        started_at: job.started_at,
    }
}

fn cell_work_item(cell: &DetachedCell) -> RunningWork {
    let status = if cell.cancelling {
        "cancelling"
    } else if cell.parked {
        "detached · waiting on the host"
    } else {
        "detached"
    };
    let mut detail = vec![status.to_string()];
    if cell.lane != "main" {
        detail.push(format!("lane {}", cell.lane));
    }
    let state = match (cell.cancelling, cell.parked) {
        (true, _) => WorkState::Stopping,
        (false, true) => WorkState::Waiting,
        (false, false) => WorkState::Running,
    };
    RunningWork {
        kind: WorkKind::Cell,
        id: cell.id.clone(),
        detail: detail.join(" · "),
        state,
        started_at: cell.started_at,
    }
}

/// What runs, in panel order: subagents, other tasks, shell jobs, detached cells; each kind oldest first.
pub fn running_work(snapshot: &RlmSnapshot, cells: &[DetachedCell]) -> Vec<RunningWork> {
    let mut work: Vec<RunningWork> = snapshot
        .tasks
        .iter()
        .filter(|t| is_active_state(&t.state))
        .map(|task| task_work_item(task, snapshot))
        .chain(
            snapshot
                .jobs
                .iter()
                .filter(|j| running_job(j))
                .map(job_work_item),
        )
        .chain(cells.iter().map(cell_work_item))
        .collect();
    work.sort_by(|a, b| {
        a.kind.rank().cmp(&b.kind.rank()).then(
            a.started_at
                .unwrap_or(f64::MAX)
                .total_cmp(&b.started_at.unwrap_or(f64::MAX)),
        )
    });
    work
}

/// The panel, `width` columns, at most `max_lines` (at least 1) lines: one per item, `● kind  id  detail` with its
/// elapsed time at the right edge; when more run than fit, the last line counts the rest (`+N more`).
pub fn render_running_work(
    work: &[RunningWork],
    width: usize,
    style: &RlmStyle,
    now: f64,
    max_lines: usize,
) -> Vec<String> {
    if work.is_empty() {
        return Vec::new();
    }
    let max = max_lines.max(1);
    let shown = if work.len() > max {
        &work[..max - 1]
    } else {
        work
    };
    let mut lines: Vec<String> = shown
        .iter()
        .map(|item| work_line(item, width, style, now))
        .collect();
    if shown.len() < work.len() {
        let more = format!("  +{} more", work.len() - shown.len());
        lines.push(style.fg(Fg::Dim, &truncate_to_width(&more, width.max(1), "…", false)));
    }
    lines
}

fn state_badge(state: WorkState) -> (&'static str, Fg) {
    match state {
        WorkState::Running => ("●", Fg::Accent),
        WorkState::Waiting => ("○", Fg::Muted),
        WorkState::Stopping => ("●", Fg::Warning),
    }
}

fn elapsed_label(started_at: Option<f64>, now: f64) -> String {
    match started_at {
        Some(start) if now >= start => format_duration(now - start),
        _ => String::new(),
    }
}

fn work_line(item: &RunningWork, width: usize, style: &RlmStyle, now: f64) -> String {
    let width = width.max(1);
    let (glyph, color) = state_badge(item.state);
    let elapsed = elapsed_label(item.started_at, now);
    let kind = format!("{:<5}", item.kind.name());
    let head = format!(
        "{} {} {}",
        style.fg(color, glyph),
        style.fg(Fg::Muted, &kind),
        style.fg(Fg::Text, &item.id)
    );
    let head_width = visible_width(glyph) + 1 + kind.len() + 1 + visible_width(&item.id);
    let tail_width = if elapsed.is_empty() {
        0
    } else {
        visible_width(&elapsed) + 2
    };
    if head_width + tail_width > width {
        return truncate_to_width(&head, width, "…", false);
    }
    let room = width - head_width - tail_width;
    let mut line = head;
    let mut used = head_width;
    if room > 2 && !item.detail.is_empty() {
        let detail = truncate_to_width(&style.fg(Fg::Muted, &item.detail), room - 2, "…", false);
        line.push_str("  ");
        line.push_str(&detail);
        used += 2 + visible_width(&detail);
    }
    if !elapsed.is_empty() {
        line.push_str(&" ".repeat(width - used - visible_width(&elapsed)));
        line.push_str(&style.fg(Fg::Dim, &elapsed));
    }
    line
}

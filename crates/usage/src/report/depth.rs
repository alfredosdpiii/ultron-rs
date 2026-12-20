use super::*;

fn frame_level(
    trace: &JsonMap,
    seen: &mut HashSet<String>,
    levels: &mut HashMap<String, f64>,
    traces: &OrderedMap<String, &JsonMap>,
    level_of_task: &dyn Fn(Option<&str>) -> f64,
) -> f64 {
    let id = trace
        .get("id")
        .map_or_else(String::new, |val| jsrt::value::string(Some(val)));
    if let Some(known) = levels.get(&id) {
        return *known;
    }
    seen.insert(id.clone());
    let parent = trace
        .get("parentFrame")
        .and_then(JsonValue::as_str)
        .filter(|parent_id| !seen.contains(*parent_id))
        .and_then(|parent_id| traces.get(&parent_id.to_string()).copied());
    let level = match parent {
        Some(parent) => frame_level(parent, seen, levels, traces, level_of_task) + 1.0,
        None => level_of_task(trace.get("callerTaskId").and_then(JsonValue::as_str)) + 1.0,
    };
    levels.insert(id, level);
    level
}

fn child_depth(task: &Task, task_by_id: &HashMap<&str, &Task>) -> f64 {
    let mut depth = 0.0;
    let mut seen: HashSet<&str> = HashSet::new();
    let mut current = Some(task);

    while let Some(node) = current {
        if !seen.insert(node.id.as_str()) {
            break;
        }
        if node.definition == "rlm-child" {
            depth += 1.0;
        }
        current = node
            .parent_id
            .as_deref()
            .and_then(|parent_id| task_by_id.get(parent_id).copied());
    }
    depth
}

fn task_level(id: Option<&str>, task_by_id: &HashMap<&str, &Task>) -> f64 {
    id.and_then(|task_id| task_by_id.get(task_id))
        .map_or(0.0, |task| child_depth(task, task_by_id))
}

fn count_states(items: &[&Task], states: &[&str]) -> f64 {
    items
        .iter()
        .filter(|task| states.contains(&task.state.as_str()))
        .count() as f64
}

#[derive(Default)]
struct VerdictCounts {
    verified: f64,
    contradicted: f64,
    unverified: f64,
    invalid: f64,
    unchecked: f64,
    none: f64,
}

#[derive(Default)]
struct ClaimCounts {
    passed: f64,
    failed: f64,
    blocked: f64,
}

struct ChildrenSummary {
    verdicts: VerdictCounts,
    claims: ClaimCounts,
    worktrees: Vec<JsonValue>,
    by_model: OrderedMap<String, ModelCount>,
    max_depth: f64,
    nested: f64,
}

fn record_child_verdict(
    result: &JsonMap,
    verdicts: &mut VerdictCounts,
    claims: &mut ClaimCounts,
) {
    let verdict = record(result.get("verdict"));
    let outcome = record(result.get("check"))
        .and_then(|check| check.get("outcome"))
        .and_then(JsonValue::as_str);

    match (verdict, outcome) {
        (None, Some("invalid")) => verdicts.invalid += 1.0,
        (None, _) => verdicts.none += 1.0,
        (Some(_), Some("verified")) => verdicts.verified += 1.0,
        (Some(_), Some("contradicted")) => verdicts.contradicted += 1.0,
        (Some(_), _) => verdicts.unchecked += 1.0,
    }
    match verdict
        .and_then(|val| val.get("status"))
        .and_then(JsonValue::as_str)
    {
        Some("passed") => claims.passed += 1.0,
        Some("failed") => claims.failed += 1.0,
        Some("blocked") => claims.blocked += 1.0,
        _ => {}
    }
}

fn child_worktree_entry(
    child_id: &str,
    result: &JsonMap,
    stats: Option<&Stats>,
) -> Option<JsonValue> {
    let worktree = record(result.get("worktree"))?;
    let branch = worktree.get("branch").and_then(JsonValue::as_str)?;
    let merge = stats
        .and_then(|val| val.merges.get(&child_id.to_string()).cloned())
        .map_or_else(
            || {
                if worktree.get("commit") == Some(&JsonValue::Null) {
                    JsonValue::String("empty".into())
                } else {
                    JsonValue::Null
                }
            },
            JsonValue::String,
        );
    let changed_files = worktree
        .get("changed_files")
        .and_then(JsonValue::as_array)
        .map_or(0, Vec::len) as f64;

    Some(json_object!(
        "task" => child_id,
        "branch" => branch,
        "changedFiles" => jsrt::json::number(changed_files),
        "merge" => merge,
    ))
}

fn durable_models_by_lane(log: &SessionLog) -> HashMap<&str, &str> {
    let mut durable_models: HashMap<&str, &str> = HashMap::new();
    for response in &log.durable_responses {
        if let Some(lane) = &response.lane {
            durable_models
                .entry(lane.as_str())
                .or_insert(response.model.as_str());
        }
    }
    durable_models
}

fn resolve_child_model(
    child: &Task,
    lane: &str,
    lane_models: &HashMap<String, String>,
    durable_models: &HashMap<&str, &str>,
    child_models: &HashMap<String, String>,
    stats: Option<&Stats>,
) -> String {
    lane_models
        .get(lane)
        .cloned()
        .or_else(|| durable_models.get(lane).map(std::string::ToString::to_string))
        .or_else(|| child_models.get(child.id.as_str()).cloned())
        .or_else(|| stats.and_then(|val| val.child_models.get(&child.id).cloned()))
        .unwrap_or_else(|| "not recorded".into())
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal report-stage helper taking disjoint precomputed tables"
)]
fn summarize_children(
    log: &SessionLog,
    children: &[&Task],
    task_by_id: &HashMap<&str, &Task>,
    lane_models: &HashMap<String, String>,
    buckets: &Buckets<'_>,
    child_models: &HashMap<String, String>,
    process_children: &HashSet<String>,
    stats: Option<&Stats>,
) -> ChildrenSummary {
    let mut verdicts = VerdictCounts::default();
    let mut claims = ClaimCounts::default();
    let mut worktrees = Vec::new();
    let mut by_model: OrderedMap<String, ModelCount> = OrderedMap::new();
    let durable_models = durable_models_by_lane(log);

    for child in children {
        let lane = child_lane(&child.id);
        let model = resolve_child_model(
            child,
            &lane,
            lane_models,
            &durable_models,
            child_models,
            stats,
        );
        let tokens = buckets.by_lane.get(&lane).map(|bucket| bucket.total_tokens);
        let entry = ordered_entry_mut(&mut by_model, &model);
        entry.count += 1.0;
        entry.tokens += tokens.unwrap_or(0.0);
        if tokens.is_none()
            && process_children.contains(child.id.as_str())
            && child.result.is_some()
        {
            entry.unmeasured += 1.0;
        }
        let Some(result) = &child.result else {
            continue;
        };
        record_child_verdict(result, &mut verdicts, &mut claims);
        if let Some(worktree) = child_worktree_entry(&child.id, result, stats) {
            worktrees.push(worktree);
        }
    }

    verdicts.unverified = verdicts.invalid + verdicts.unchecked + verdicts.none;
    let depths: Vec<f64> = children
        .iter()
        .map(|child| child_depth(child, task_by_id))
        .collect();
    ChildrenSummary {
        verdicts,
        claims,
        worktrees,
        by_model,
        max_depth: depths.iter().fold(0.0_f64, |acc, depth| acc.max(*depth)),
        nested: depths.iter().filter(|depth| **depth > 1.0).count() as f64,
    }
}

#[derive(Default)]
struct FrameCounts {
    total: f64,
    complete: f64,
    incomplete: f64,
    failed: f64,
    cancelled: f64,
    running: f64,
    nested: f64,
}

#[derive(Default)]
struct FramesSummary {
    counts: FrameCounts,
    incomplete_reasons: OrderedMap<String, f64>,
    budget_tokens: f64,
    by_model: OrderedMap<String, ModelCount>,
    max_level: f64,
}

fn collect_frame_traces(log: &SessionLog) -> OrderedMap<String, &JsonMap> {
    let mut trace_by_id = OrderedMap::new();
    for (key, value) in log.values_of(ns::RLM_FRAMES) {
        if key == "index" {
            continue;
        }
        if let Some(trace) = value.as_object()
            && let Some(id) = trace.get("id").and_then(JsonValue::as_str)
        {
            trace_by_id.insert(id.to_string(), trace);
        }
    }
    trace_by_id
}

fn count_frame_model(
    model: &str,
    lane: Option<&str>,
    buckets: &Buckets<'_>,
    by_model: &mut OrderedMap<String, ModelCount>,
) {
    let tokens = lane
        .and_then(|name| buckets.by_lane.get(name))
        .map(|bucket| bucket.total_tokens);
    let entry = ordered_entry_mut(by_model, model);
    entry.count += 1.0;
    entry.tokens += tokens.unwrap_or(0.0);
}

fn record_trace_status(trace: &JsonMap, summary: &mut FramesSummary) {
    match trace.get("status").and_then(JsonValue::as_str) {
        Some("complete") => summary.counts.complete += 1.0,
        Some("incomplete") => {
            summary.counts.incomplete += 1.0;
            let reason = trace
                .get("reason")
                .and_then(JsonValue::as_str)
                .unwrap_or("unknown");
            *ordered_entry_mut(&mut summary.incomplete_reasons, reason) += 1.0;
        }
        Some("error") => summary.counts.failed += 1.0,
        _ => summary.counts.running += 1.0,
    }
    if let Some(spent) = record(trace.get("spent"))
        .and_then(|obj| obj.get("tokens"))
        .and_then(JsonValue::as_f64)
        && spent.is_finite()
    {
        summary.budget_tokens += spent;
    }
}

fn trace_lane(trace: &JsonMap) -> Option<String> {
    if let Some(lane) = trace.get("lane").and_then(JsonValue::as_str) {
        return Some(lane.to_string());
    }
    trace
        .get("taskId")
        .and_then(JsonValue::as_str)
        .map(frame_lane)
}

fn summarize_frames(
    log: &SessionLog,
    tasks: &[Task],
    task_by_id: &HashMap<&str, &Task>,
    lane_models: &HashMap<String, String>,
    buckets: &Buckets<'_>,
) -> FramesSummary {
    let trace_by_id = collect_frame_traces(log);
    let level_of_task = |id: Option<&str>| task_level(id, task_by_id);
    let mut traced: HashSet<&str> = HashSet::new();
    let mut frame_levels: HashMap<String, f64> = HashMap::new();
    let mut summary = FramesSummary::default();

    for trace in trace_by_id.values() {
        summary.counts.total += 1.0;
        if let Some(task_id) = trace.get("taskId").and_then(JsonValue::as_str) {
            traced.insert(task_id);
        }
        record_trace_status(trace, &mut summary);
        let level = frame_level(
            trace,
            &mut HashSet::new(),
            &mut frame_levels,
            &trace_by_id,
            &level_of_task,
        );
        if level > 1.0 {
            summary.counts.nested += 1.0;
        }
        summary.max_level = summary.max_level.max(level);
        let lane = trace_lane(trace);
        let model = trace
            .get("model")
            .and_then(JsonValue::as_str)
            .map(str::to_string)
            .or_else(|| lane.as_deref().and_then(|name| lane_models.get(name).cloned()))
            .unwrap_or_else(|| "not recorded".into());
        count_frame_model(&model, lane.as_deref(), buckets, &mut summary.by_model);
    }

    accumulate_untraced_frame_tasks(tasks, &traced, task_by_id, lane_models, buckets, &mut summary);
    summary
}

fn accumulate_untraced_frame_tasks(
    tasks: &[Task],
    traced: &HashSet<&str>,
    task_by_id: &HashMap<&str, &Task>,
    lane_models: &HashMap<String, String>,
    buckets: &Buckets<'_>,
    summary: &mut FramesSummary,
) {
    let untraced = tasks
        .iter()
        .filter(|task| task.definition == "rlm-frame" && !traced.contains(task.id.as_str()));

    for task in untraced {
        summary.counts.total += 1.0;
        match task.state.as_str() {
            "completed" => summary.counts.complete += 1.0,
            "cancelled" | "interrupted" => summary.counts.cancelled += 1.0,
            "failed" => summary.counts.failed += 1.0,
            _ => summary.counts.running += 1.0,
        }
        let level = task_level(task.parent_id.as_deref(), task_by_id) + 1.0;
        if level > 1.0 {
            summary.counts.nested += 1.0;
        }
        summary.max_level = summary.max_level.max(level);
        let lane = frame_lane(&task.id);
        let model = lane_models
            .get(lane.as_str())
            .cloned()
            .unwrap_or_else(|| "not recorded".into());
        count_frame_model(&model, Some(&lane), buckets, &mut summary.by_model);
    }
}

fn subagents_value(children: &[&Task], summary: ChildrenSummary) -> JsonValue {
    let verdicts = json_object!(
        "verified" => jsrt::json::number(summary.verdicts.verified),
        "contradicted" => jsrt::json::number(summary.verdicts.contradicted),
        "unverified" => jsrt::json::number(summary.verdicts.unverified),
        "invalid" => jsrt::json::number(summary.verdicts.invalid),
        "unchecked" => jsrt::json::number(summary.verdicts.unchecked),
        "none" => jsrt::json::number(summary.verdicts.none),
    );
    let claims = json_object!(
        "passed" => jsrt::json::number(summary.claims.passed),
        "failed" => jsrt::json::number(summary.claims.failed),
        "blocked" => jsrt::json::number(summary.claims.blocked),
    );

    json_object!(
        "count" => jsrt::json::number(children.len() as f64),
        "maxDepth" => jsrt::json::number(summary.max_depth),
        "nested" => jsrt::json::number(summary.nested),
        "completed" => jsrt::json::number(count_states(children, &["completed"])),
        "failed" => jsrt::json::number(count_states(children, &["failed"])),
        "cancelled" => jsrt::json::number(count_states(children, &["cancelled"])),
        "interrupted" => jsrt::json::number(count_states(children, &["interrupted"])),
        "running" => jsrt::json::number(count_states(children, &["admitted", "running"])),
        "byModel" => by_model_list(summary.by_model),
        "verdicts" => verdicts,
        "claims" => claims,
        "worktrees" => summary.worktrees,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal report-stage helper taking disjoint precomputed tables"
)]
pub(super) fn build_depth(
    log: &SessionLog,
    tasks: &[Task],
    task_by_id: &HashMap<&str, &Task>,
    lane_models: &HashMap<String, String>,
    buckets: &Buckets<'_>,
    child_models: &HashMap<String, String>,
    process_children: &HashSet<String>,
    stats: Option<&Stats>,
    stats_cover: bool,
    unrecorded: &mut JsonMap,
) -> JsonValue {
    let children: Vec<&Task> = tasks
        .iter()
        .filter(|task| task.definition == "rlm-child")
        .collect();
    let child_summary = summarize_children(
        log,
        &children,
        task_by_id,
        lane_models,
        buckets,
        child_models,
        process_children,
        stats,
    );
    let frame_summary = summarize_frames(log, tasks, task_by_id, lane_models, buckets);

    let typed: Vec<&Task> = tasks
        .iter()
        .filter(|task| {
            !["rlm-child", "rlm-frame", "background-job"].contains(&task.definition.as_str())
        })
        .collect();
    let mut by_definition: OrderedMap<String, f64> = OrderedMap::new();
    for task in &typed {
        *ordered_entry_mut(&mut by_definition, &task.definition) += 1.0;
    }
    let background: Vec<&Task> = tasks
        .iter()
        .filter(|task| task.definition == "background-job")
        .collect();
    let other_level = typed.iter().chain(&background).fold(0.0_f64, |acc, task| {
        acc.max(task_level(task.parent_id.as_deref(), task_by_id) + 1.0)
    });
    let level = child_summary
        .max_depth
        .max(frame_summary.max_level)
        .max(other_level);

    if !stats_cover {
        let reason = if stats.is_none() {
            "this session predates Ultron's runtime counters"
        } else {
            "the runtime counters began after this session did"
        };
        unrecorded.insert("depth.workflows".into(), JsonValue::from(reason));
        unrecorded.insert("depth.frames.calls".into(), JsonValue::from(reason));
    }

    let host_call = |name: &str| {
        jsrt::json::number(
            stats
                .and_then(|val| val.host_calls.get(&name.to_string()).copied())
                .unwrap_or(0.0),
        )
    };
    let frames_value = json_object!(
        "count" => jsrt::json::number(frame_summary.counts.total),
        "complete" => jsrt::json::number(frame_summary.counts.complete),
        "incomplete" => jsrt::json::number(frame_summary.counts.incomplete),
        "failed" => jsrt::json::number(frame_summary.counts.failed),
        "cancelled" => jsrt::json::number(frame_summary.counts.cancelled),
        "running" => jsrt::json::number(frame_summary.counts.running),
        "nested" => jsrt::json::number(frame_summary.counts.nested),
        "incompleteReasons" => counts_value(&frame_summary.incomplete_reasons),
        "budgetTokens" => jsrt::json::number(frame_summary.budget_tokens),
        "byModel" => by_model_list(frame_summary.by_model),
        "calls" => if stats_cover {
            json_object!(
                "infer" => host_call("rlm.infer"),
                "map" => host_call("rlm.map"),
            )
        } else {
            JsonValue::Null
        },
    );
    let verdict = depth_verdict(
        level,
        frame_summary.counts.total,
        children.len() as f64,
        child_summary.nested,
        typed.len() as f64,
        background.len() as f64,
    );
    let subagents = subagents_value(&children, child_summary);

    json_object!(
        "verdict" => verdict,
        "level" => jsrt::json::number(level),
        "frames" => frames_value,
        "subagents" => subagents,
        "workflows" => if stats_cover {
            json_object!("runs" => host_call("workflows.run"))
        } else {
            JsonValue::Null
        },
        "typedAgents" => json_object!(
            "count" => jsrt::json::number(typed.len() as f64),
            "byDefinition" => counts_value(&by_definition),
        ),
        "backgroundJobs" => json_object!(
            "count" => jsrt::json::number(background.len() as f64),
            "completed" => jsrt::json::number(count_states(&background, &["completed"])),
            "failed" => jsrt::json::number(count_states(&background, &["failed"])),
            "cancelled" => jsrt::json::number(count_states(&background, &["cancelled", "interrupted"])),
            "running" => jsrt::json::number(count_states(&background, &["admitted", "running"])),
        ),
    )
}

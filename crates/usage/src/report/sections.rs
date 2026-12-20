use super::*;

pub(super) struct LaneAttribution {
    pub(super) lanes: Vec<Option<String>>,
    pub(super) lane_models: HashMap<String, String>,
}

fn resolve_tree_root(
    id: &str,
    entry_by_id: &HashMap<&str, &LogEntry>,
    root_ids: &mut HashMap<String, String>,
) -> String {
    let mut visited: HashSet<String> = HashSet::new();
    let mut current = Some(id.to_string());
    let mut root = id.to_string();

    while let Some(node_id) = current {
        if let Some(known) = root_ids.get(&node_id) {
            root = known.clone();
            break;
        }
        visited.insert(node_id.clone());
        root = node_id.clone();
        let parent = entry_by_id
            .get(node_id.as_str())
            .and_then(|entry| entry.parent_id.clone());
        current = parent.filter(|parent_id| !visited.contains(parent_id));
    }

    for node_id in visited {
        root_ids.insert(node_id, root.clone());
    }
    root
}

pub(super) fn resolve_lanes(
    log: &SessionLog,
    entry_by_id: &HashMap<&str, &LogEntry>,
) -> LaneAttribution {
    let mut root_ids: HashMap<String, String> = HashMap::new();
    let mut tree_lane: HashMap<String, String> = HashMap::new();

    let mut claim = |entry_id: Option<&str>, lane: &str, roots: &mut HashMap<String, String>| {
        let Some(entry_id) = entry_id.filter(|id| entry_by_id.contains_key(id)) else {
            return;
        };
        let root = resolve_tree_root(entry_id, entry_by_id, roots);
        if !tree_lane.contains_key(&root) || lane == "main" {
            tree_lane.insert(root, lane.to_string());
        }
    };

    for (lane, tip) in log.values_of(ns::BRANCH_TIP) {
        claim(tip.as_str(), lane, &mut root_ids);
    }
    for result in &log.results {
        let Some(op) = log.operations.get(&result.operation_id) else {
            continue;
        };
        claim(result.tip_id.as_deref(), &op.lane, &mut root_ids);
        claim(result.from_tip_id.as_deref(), &op.lane, &mut root_ids);
    }

    let lanes: Vec<Option<String>> = log
        .entries
        .iter()
        .map(|entry| {
            let root = resolve_tree_root(&entry.id, entry_by_id, &mut root_ids);
            tree_lane.get(&root).cloned()
        })
        .collect();

    let mut lane_models: HashMap<String, String> = HashMap::new();
    for (lane, config) in log.values_of(ns::LANE_CONFIG) {
        if let Some(model) = model_name(config) {
            lane_models.insert(lane.to_string(), model);
        }
    }

    LaneAttribution { lanes, lane_models }
}

pub(super) fn build_turns(
    log: &SessionLog,
    main_runs: &[&crate::log::LogResult],
    external: bool,
    stats: Option<&Stats>,
    unrecorded: &mut JsonMap,
) -> JsonValue {
    if external {
        return match stats {
            None => {
                unrecorded.insert(
                    "turns".into(),
                    JsonValue::from(
                        "Claude Code owns the root conversation; this session predates Ultron's turn count",
                    ),
                );
                JsonValue::Null
            }
            Some(saved) => json_object!(
                "count" => jsrt::json::number(saved.external_turns.0),
                "completed" => jsrt::json::number(saved.external_turns.0),
                "aborted" => 0,
                "failed" => 0,
                "running" => 0,
                "wallMs" => jsrt::json::number(saved.external_turns.1),
            ),
        };
    }

    let ended: HashSet<&str> = log
        .results
        .iter()
        .map(|res| res.operation_id.as_str())
        .collect();
    let running = log
        .operations
        .values()
        .filter(|op| op.lane == "main" && op.kind == "run" && !ended.contains(op.id.as_str()))
        .count() as f64;
    let count_status = |predicate: &dyn Fn(&str) -> bool| {
        main_runs
            .iter()
            .filter(|res| predicate(&res.status))
            .count() as f64
    };
    let wall_ms = main_runs
        .iter()
        .fold(0.0, |acc, res| acc + (res.ended_at - res.started_at).max(0.0));

    json_object!(
        "count" => jsrt::json::number(main_runs.len() as f64 + running),
        "completed" => jsrt::json::number(count_status(&|status| status == "completed")),
        "aborted" => jsrt::json::number(count_status(&|status| status == "aborted")),
        "failed" => jsrt::json::number(count_status(&|status| status == "failed" || status == "declined")),
        "running" => jsrt::json::number(running),
        "wallMs" => jsrt::json::number(wall_ms),
    )
}

pub(super) struct CellsSection {
    pub(super) cells: JsonValue,
    pub(super) redactions: f64,
    pub(super) nudges: [f64; 3],
}

fn cell_lane_index(lane: Option<&str>) -> usize {
    match lane_kind(lane) {
        Lane::Root => 0,
        Lane::Subagents => 1,
        Lane::Frames | Lane::Other => 2,
    }
}

fn record_assistant_calls(
    entry: &LogEntry,
    cells: &mut Cells,
    other_tools: &mut OrderedMap<String, (f64, f64)>,
) {
    for call in &entry.tool_calls {
        if call.name != "rlm" {
            ordered_entry_mut(other_tools, &call.name).0 += 1.0;
            continue;
        }
        cells.count += 1.0;
        record_call_apis(cells, call.apis.as_deref().unwrap_or_default());
    }
}

fn record_tool_error(
    entry: &LogEntry,
    cells: &mut Cells,
    other_tools: &mut OrderedMap<String, (f64, f64)>,
) {
    if !entry.is_error {
        return;
    }
    match entry.tool_name.as_deref() {
        Some("rlm") => cells.failed += 1.0,
        Some(name) => ordered_entry_mut(other_tools, name).1 += 1.0,
        None => {}
    }
}

fn format_cells_section(source: &str, by_lane: &[Cells; 3], other_tools: &JsonValue) -> JsonValue {
    let mut total = Cells::default();
    for part in by_lane {
        total.count += part.count;
        total.failed += part.failed;
        for (api, count) in &part.apis {
            *ordered_entry_mut(&mut total.apis, api) += count;
        }
    }
    json_object!(
        "source" => source,
        "total" => cells_value(&total),
        "root" => cells_value(&by_lane[0]),
        "subagents" => cells_value(&by_lane[1]),
        "other" => cells_value(&by_lane[2]),
        "otherTools" => other_tools.clone(),
    )
}

fn record_nudge(nudges: &mut [f64; 3], nudge: Option<&str>) {
    let Some(nudge) = nudge else { return };
    let slot = ["toolRounds", "wait", "skill"]
        .iter()
        .position(|name| *name == nudge)
        .unwrap_or(0);
    nudges[slot] += 1.0;
}

pub(super) fn build_cells(
    log: &SessionLog,
    lanes: &[Option<String>],
    external: bool,
    stats: Option<&Stats>,
    unrecorded: &mut JsonMap,
) -> CellsSection {
    let mut transcript: [Cells; 3] = Default::default();
    let mut other_tools: OrderedMap<String, (f64, f64)> = OrderedMap::new();
    let mut redactions = 0.0;
    let mut nudges = [0.0; 3];

    for (entry, lane) in log.entries.iter().zip(lanes) {
        let kind = cell_lane_index(lane.as_deref());
        match entry.kind {
            EntryKind::Assistant => {
                record_assistant_calls(entry, &mut transcript[kind], &mut other_tools);
            }
            EntryKind::ToolResult => {
                redactions += entry.redactions;
                record_tool_error(entry, &mut transcript[kind], &mut other_tools);
            }
            EntryKind::User => record_nudge(&mut nudges, entry.nudge),
            _ => {}
        }
    }

    let other_tools_value = JsonValue::Object(
        other_tools
            .iter()
            .map(|(name, (calls, failed))| {
                (
                    name.clone(),
                    json_object!(
                        "calls" => jsrt::json::number(*calls),
                        "failed" => jsrt::json::number(*failed),
                    ),
                )
            })
            .collect(),
    );

    let cells = if !external {
        format_cells_section("transcript", &transcript, &other_tools_value)
    } else if let Some(saved) = stats {
        format_cells_section("counters", &saved.cells, &other_tools_value)
    } else {
        unrecorded.insert(
            "cells".into(),
            JsonValue::from(
                "Claude Code owns the transcript; this session predates Ultron's cell count",
            ),
        );
        JsonValue::Null
    };

    CellsSection {
        cells,
        redactions,
        nudges,
    }
}

fn record_call_apis(cells: &mut Cells, apis: &[&str]) {
    for api in apis {
        *ordered_entry_mut(&mut cells.apis, api) += 1.0;
    }
}

fn collect_hint_counts(log: &SessionLog) -> OrderedMap<String, f64> {
    let mut hints: OrderedMap<String, f64> = OrderedMap::new();
    let Some(lanes) =
        record(record(log.value(ns::MODULE, "hints")).and_then(|obj| obj.get("lanes")))
    else {
        return hints;
    };

    for fired in lanes.values().filter_map(|lane| record(lane.get("fired"))) {
        for (tag, val) in fired {
            if let Some(count) = val.as_f64().filter(|num| *num > 0.0) {
                *ordered_entry_mut(&mut hints, tag) += count;
            }
        }
    }
    hints
}

fn guard_json(guard: &crate::stats::Guard) -> JsonValue {
    json_object!(
        "checks" => jsrt::json::number(guard.checks),
        "blocked" => jsrt::json::number(guard.blocked),
        "unchecked" => jsrt::json::number(guard.unchecked),
        "afterChecks" => jsrt::json::number(guard.after_checks),
        "afterFindings" => jsrt::json::number(guard.after_findings),
        "ms" => jsrt::json::number(guard.ms),
    )
}

pub(super) fn build_guardrails(
    log: &SessionLog,
    external: bool,
    stats: Option<&Stats>,
    stats_cover: bool,
    redactions: f64,
    nudges: &[f64; 3],
    unrecorded: &mut JsonMap,
) -> JsonValue {
    let hints = collect_hint_counts(log);
    if stats.is_none() {
        unrecorded.insert(
            "guardrails.guards".into(),
            JsonValue::from("kept only in the worker's memory when this session ran"),
        );
        unrecorded.insert(
            "guardrails.usageLimitBlocks".into(),
            JsonValue::from("this session predates the count"),
        );
    }

    let nudges_value = |counts: &[f64; 3]| {
        json_object!(
            "toolRounds" => jsrt::json::number(counts[0]),
            "wait" => jsrt::json::number(counts[1]),
            "skill" => jsrt::json::number(counts[2]),
        )
    };
    let (secrets_masked, reported_nudges) = if !external {
        (jsrt::json::number(redactions), nudges_value(nudges))
    } else if let Some(saved) = stats {
        (
            jsrt::json::number(saved.secrets_masked),
            nudges_value(&saved.nudges),
        )
    } else {
        unrecorded.insert(
            "guardrails.secretsMasked".into(),
            JsonValue::from("cell output went to Claude Code; this session predates the count"),
        );
        unrecorded.insert(
            "guardrails.nudges".into(),
            JsonValue::from(
                "steers went to Claude Code with a cell result; this session predates the count",
            ),
        );
        (JsonValue::Null, JsonValue::Null)
    };

    let guards = stats.map_or(JsonValue::Null, |saved| {
        JsonValue::Object(
            saved
                .guards
                .iter()
                .map(|(name, guard)| (name.clone(), guard_json(guard)))
                .collect(),
        )
    });
    let usage_limit_blocks =
        stats.map_or(JsonValue::Null, |saved| jsrt::json::number(saved.usage_limit_blocks));

    json_object!(
        "guards" => guards,
        "secretsMasked" => secrets_masked,
        "hints" => counts_value(&hints),
        "nudges" => reported_nudges,
        "usageLimitBlocks" => usage_limit_blocks,
        "countersSince" => match stats {
            Some(saved) if !stats_cover => jsrt::json::number(saved.since),
            _ => JsonValue::Null,
        },
    )
}

pub(super) fn build_memory(log: &SessionLog, unrecorded: &mut JsonMap) -> JsonValue {
    let memory = record(log.value(ns::MEMORY_STATE, "root"))
        .and_then(|state| state.get("operations"))
        .and_then(JsonValue::as_array)
        .filter(|ops| !ops.is_empty());
    let recalls: Vec<_> = log.entries.iter().filter_map(|entry| entry.recall).collect();
    let recall = (!recalls.is_empty()).then(|| {
        json_object!(
            "messages" => recalls.len(),
            "memories" => recalls.iter().map(|item| item.memories).sum::<usize>(),
            "briefs" => recalls.iter().filter(|item| item.brief).count(),
            "stale" => recalls.iter().map(|item| item.stale).sum::<usize>(),
        )
    });

    let operations = match memory {
        Some(ops) => {
            let mut counted: OrderedMap<String, f64> = OrderedMap::new();
            for op in ops {
                let field = |key: &str| match op.as_object().and_then(|obj| obj.get(key)) {
                    None | Some(JsonValue::Null) => "unknown".to_string(),
                    Some(val) => jsrt::value::string(Some(val)),
                };
                let label = format!("{}.{}", field("kind"), field("state"));
                *ordered_entry_mut(&mut counted, &label) += 1.0;
            }
            counts_value(&counted)
        }
        None => {
            unrecorded.insert(
                "memory.operations".into(),
                JsonValue::from(if recall.is_some() {
                    "the model made no memory call; automatic recall is below"
                } else {
                    "no memory operation recorded: Hindsight not configured, or memory unused"
                }),
            );
            JsonValue::Null
        }
    };

    match recall {
        Some(recall) => json_object!("operations" => operations, "recall" => recall),
        None => json_object!("operations" => operations),
    }
}

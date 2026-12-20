//! The parts of `ultron/session-stats.ts` the report reads: which REPL APIs a cell names, which
//! steer a message is, and the stored runtime counters (`ultron.module/stats`).

use ai_types::OrderedMap;
use std::sync::LazyLock;
use ultron_json::{JsonMap, JsonValue, json_object};
use ultron_regex::Regex;

/// The module name: the session value `ultron.module/stats`.
pub const SESSION_STATS_MODULE: &str = "stats";
/// The stored document's format version.
pub const STATS_VERSION: u64 = 1;

/// REPL APIs a cell's code can name, in the order the report lists them.
pub const CELL_APIS: [&str; 16] = [
    "bash",
    "read",
    "edit",
    "write",
    "rlm.load",
    "rlm.infer",
    "rlm.map",
    "rlm.spawn",
    "rlm.collect",
    "rlm.merge",
    "mcp.call",
    "tools.call",
    "workflows.run",
    "agents.*",
    "background.start",
    "view_image",
];

static API_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    let bare = |name: &str| format!(r"(?:^|[^A-Za-z0-9_.]){name}\s*\(");
    let dotted = |name: &str| format!(r"(?:^|[^A-Za-z0-9_]){}\s*\(", name.replace('.', r"\."));

    CELL_APIS
        .iter()
        .map(|&name| {
            let pattern = match name {
                "bash" | "read" | "edit" | "write" | "view_image" => bare(name),
                "agents.*" => {
                    r"(?:^|[^A-Za-z0-9_])agents\.(?:spawn|invoke|register)\s*\(".to_string()
                }
                _ => dotted(name),
            };
            (name, Regex::new(&pattern).expect("API pattern compiles"))
        })
        .collect()
});

/// The REPL APIs a cell's code names (each at most once): a static read of the source, so a call
/// inside a function the cell only defines counts too, and a call made through an alias does not.
pub fn cell_apis(code: &str) -> Vec<&'static str> {
    API_PATTERNS
        .iter()
        .filter(|(_, pattern)| pattern.is_match(code))
        .map(|(name, _)| *name)
        .collect()
}

static NUDGES: LazyLock<[(&'static str, Regex); 3]> = LazyLock::new(|| {
    let compile = |pattern: &str| Regex::new(pattern).expect("nudge pattern compiles");
    [
        (
            "skill",
            compile(r"^\[Ultron\] [0-9]+ tool rounds in a row succeeded(?:$|[^A-Za-z0-9_])"),
        ),
        (
            "wait",
            compile(concat!(
                r"^\[Ultron\] (?:1 subagent or task you started is|",
                r"[0-9]+ subagents or tasks you started are) still running(?:$|[^A-Za-z0-9_])",
            )),
        ),
        (
            "toolRounds",
            compile(
                r"^\[Ultron\] You have (?:now )?used [0-9]+ rounds of tool calls(?:$|[^A-Za-z0-9_])",
            ),
        ),
    ]
});

/// Which steer a `[Ultron] ...` message is (`skill`, `wait` or `toolRounds`), or `None`.
pub fn classify_nudge(text: &str) -> Option<&'static str> {
    if !text.starts_with("[Ultron] ") {
        return None;
    }
    NUDGES
        .iter()
        .find(|(_, pattern)| pattern.is_match(text))
        .map(|(kind, _)| *kind)
}

/// Which counter a lane's cells go to: the root lane, `rlm.spawn` subagents, or anything else
/// (typed agents, jobs).
pub fn stats_lane(lane: &str) -> &'static str {
    if lane == "main" {
        "root"
    } else if matches!(
        lanes::lane_names::parse_lane(lane),
        Some(lanes::lane_names::LaneOwner::Child(_))
    ) {
        "subagents"
    } else {
        "other"
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cells {
    pub count: f64,
    pub failed: f64,
    pub apis: OrderedMap<String, f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Guard {
    pub checks: f64,
    pub blocked: f64,
    pub unchecked: f64,
    pub after_checks: f64,
    pub after_findings: f64,
    pub ms: f64,
}

/// A stored stats document with every field present (`SessionStatsDocument`).
#[derive(Clone, Debug, PartialEq)]
pub struct Stats {
    pub external: bool,
    pub since: f64,
    pub updated_at: f64,
    pub cells: [Cells; 3],
    pub host_calls: OrderedMap<String, f64>,
    pub secrets_masked: f64,
    pub guards: OrderedMap<String, Guard>,
    /// toolRounds, wait, skill.
    pub nudges: [f64; 3],
    pub usage_limit_blocks: f64,
    pub merges: OrderedMap<String, String>,
    pub child_models: OrderedMap<String, String>,
    pub external_turns: (f64, f64),
}

fn numbers_map(map: &OrderedMap<String, f64>) -> JsonMap {
    map.iter()
        .map(|(key, value)| (key.clone(), jsrt::json::number(*value)))
        .collect()
}

fn texts_map(map: &OrderedMap<String, String>) -> JsonMap {
    map.iter()
        .map(|(key, value)| (key.clone(), JsonValue::String(value.clone())))
        .collect()
}

fn cells_to_json(cells: &Cells) -> JsonValue {
    json_object!(
        "count" => jsrt::json::number(cells.count),
        "failed" => jsrt::json::number(cells.failed),
        "apis" => numbers_map(&cells.apis),
    )
}

fn guard_to_json(guard: &Guard) -> JsonValue {
    json_object!(
        "checks" => jsrt::json::number(guard.checks),
        "blocked" => jsrt::json::number(guard.blocked),
        "unchecked" => jsrt::json::number(guard.unchecked),
        "afterChecks" => jsrt::json::number(guard.after_checks),
        "afterFindings" => jsrt::json::number(guard.after_findings),
        "ms" => jsrt::json::number(guard.ms),
    )
}

impl Stats {
    /// The stored document (`SessionStatsDocument`), every field present.
    pub fn to_json(&self) -> JsonValue {
        let guards: JsonMap = self
            .guards
            .iter()
            .map(|(name, guard)| (name.clone(), guard_to_json(guard)))
            .collect();
        let [tool_rounds, wait, skill] = self.nudges;
        let root_mode = if self.external { "external" } else { "lane" };

        json_object!(
            "version" => STATS_VERSION,
            "root" => root_mode,
            "since" => jsrt::json::number(self.since),
            "updatedAt" => jsrt::json::number(self.updated_at),
            "cells" => json_object!(
                "root" => cells_to_json(&self.cells[0]),
                "subagents" => cells_to_json(&self.cells[1]),
                "other" => cells_to_json(&self.cells[2]),
            ),
            "hostCalls" => numbers_map(&self.host_calls),
            "secretsMasked" => jsrt::json::number(self.secrets_masked),
            "guards" => guards,
            "nudges" => json_object!(
                "toolRounds" => jsrt::json::number(tool_rounds),
                "wait" => jsrt::json::number(wait),
                "skill" => jsrt::json::number(skill),
            ),
            "usageLimitBlocks" => jsrt::json::number(self.usage_limit_blocks),
            "merges" => texts_map(&self.merges),
            "childModels" => texts_map(&self.child_models),
            "externalTurns" => json_object!(
                "count" => jsrt::json::number(self.external_turns.0),
                "wallMs" => jsrt::json::number(self.external_turns.1),
            ),
        )
    }

    /// `emptySessionStats("lane", now)`.
    pub fn empty(now: f64) -> Stats {
        Stats {
            external: false,
            since: now,
            updated_at: now,
            cells: Default::default(),
            host_calls: OrderedMap::new(),
            secrets_masked: 0.0,
            guards: OrderedMap::new(),
            nudges: [0.0; 3],
            usage_limit_blocks: 0.0,
            merges: OrderedMap::new(),
            child_models: OrderedMap::new(),
            external_turns: (0.0, 0.0),
        }
    }
}

fn count(value: Option<&JsonValue>) -> f64 {
    match value.and_then(JsonValue::as_f64) {
        Some(num) if num.is_finite() && num >= 0.0 => num,
        _ => 0.0,
    }
}

fn object(value: Option<&JsonValue>) -> Option<&JsonMap> {
    value.and_then(JsonValue::as_object)
}

fn counts(value: Option<&JsonValue>) -> OrderedMap<String, f64> {
    object(value).map_or_else(OrderedMap::new, |map| {
        jsrt::json::object_entries(map)
            .into_iter()
            .filter(|(_, val)| count(Some(val)) > 0.0)
            .map(|(key, val)| (key.clone(), count(Some(val))))
            .collect()
    })
}

fn strings(value: Option<&JsonValue>) -> OrderedMap<String, String> {
    object(value).map_or_else(OrderedMap::new, |map| {
        jsrt::json::object_entries(map)
            .into_iter()
            .filter_map(|(key, val)| Some((key.clone(), val.as_str()?.to_string())))
            .collect()
    })
}

fn parse_guards(value: Option<&JsonValue>) -> OrderedMap<String, Guard> {
    let mut guards = OrderedMap::new();
    let Some(map) = object(value) else {
        return guards;
    };

    for (name, entry) in jsrt::json::object_entries(map) {
        let field = |key: &str| {
            count(
                Some(entry)
                    .filter(|val| !val.is_null())
                    .and_then(|val| val.get(key)),
            )
        };
        guards.insert(
            name.clone(),
            Guard {
                checks: field("checks"),
                blocked: field("blocked"),
                unchecked: field("unchecked"),
                after_checks: field("afterChecks"),
                after_findings: field("afterFindings"),
                ms: field("ms"),
            },
        );
    }

    guards
}

/// `parseSessionStats`: `None` when `saved` is not a stats document of version 1. Unknown fields
/// are dropped and malformed counters read as zero. A value that is not an object (`null`
/// included) reads as an empty part.
pub fn parse_session_stats(saved: Option<&JsonValue>) -> Option<Stats> {
    let item = object(saved)?;
    if let Some(version) = item.get("version")
        && version.as_f64() != Some(STATS_VERSION as f64)
    {
        return None;
    }

    let part = |key: &str| item.get(key).filter(|val| !val.is_null());
    let cells = part("cells");
    let cells_of = |name: &str| {
        let lane_cells = cells
            .and_then(|val| val.get(name))
            .filter(|val| !val.is_null());
        Cells {
            count: count(lane_cells.and_then(|val| val.get("count"))),
            failed: count(lane_cells.and_then(|val| val.get("failed"))),
            apis: counts(lane_cells.and_then(|val| val.get("apis"))),
        }
    };

    let nudges = part("nudges");
    let nudge = |key: &str| count(nudges.and_then(|val| val.get(key)));
    let turns = part("externalTurns");

    Some(Stats {
        external: item.get("root").and_then(JsonValue::as_str) == Some("external"),
        since: count(item.get("since")),
        updated_at: count(item.get("updatedAt")),
        cells: [cells_of("root"), cells_of("subagents"), cells_of("other")],
        host_calls: counts(item.get("hostCalls")),
        secrets_masked: count(item.get("secretsMasked")),
        guards: parse_guards(item.get("guards")),
        nudges: [nudge("toolRounds"), nudge("wait"), nudge("skill")],
        usage_limit_blocks: count(item.get("usageLimitBlocks")),
        merges: strings(item.get("merges")),
        child_models: strings(item.get("childModels")),
        external_turns: (
            count(turns.and_then(|val| val.get("count"))),
            count(turns.and_then(|val| val.get("wallMs"))),
        ),
    })
}

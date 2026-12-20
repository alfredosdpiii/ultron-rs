//! The session report as text (`ultron/session-report-text.ts`): the full report of one session
//! and the one-line-per-session table. A number the session did not keep prints as `not recorded`
//! (`n/r` in the table), and a cost nobody reported as `unknown`: neither is ever printed as zero.
//! Plain style only (the CLI prints no color).

use jsrt::localtime::Zone;
use ultron_json::{JsonMap, JsonValue};

const NOT_RECORDED: &str = "not recorded";
const LABEL_WIDTH: usize = 11;

pub struct TextOptions<'a> {
    pub utc: bool,
    pub home: &'a str,
    pub zone: &'a Zone,
}

fn pointer<'a>(value: &'a JsonValue, path: &str) -> Option<&'a JsonValue> {
    let rest = path.strip_prefix('/')?;
    let mut current = value;
    for segment in rest.split('/') {
        current = match current {
            JsonValue::Object(map) => map.get(segment)?,
            JsonValue::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value.get(key).unwrap_or(&JsonValue::Null)
}

pub fn format_tokens(tokens: f64) -> String {
    if tokens < 1000.0 {
        return jsrt::number::to_string(tokens);
    }
    if tokens < 999_950.0 {
        return format!("{}k", jsrt::number::to_fixed(tokens / 1000.0, 1));
    }
    let digits = if tokens < 99_950_000.0 { 2 } else { 1 };
    format!("{}M", jsrt::number::to_fixed(tokens / 1_000_000.0, digits))
}

pub fn format_elapsed(ms: f64) -> String {
    let seconds = jsrt::number::round(ms / 1000.0);
    if seconds < 60.0 {
        return format!("{}s", jsrt::number::to_string(seconds));
    }
    let minutes = (seconds / 60.0).floor();
    if minutes < 60.0 {
        return format!(
            "{}m{:0>2}s",
            jsrt::number::to_string(minutes),
            jsrt::number::to_string(seconds % 60.0)
        );
    }
    format!(
        "{}h{:0>2}m",
        jsrt::number::to_string((minutes / 60.0).floor()),
        jsrt::number::to_string(minutes % 60.0)
    )
}

fn usd(amount: f64) -> String {
    let digits = if amount >= 10.0 { 2 } else { 3 };
    format!("${}", jsrt::number::to_fixed(amount, digits))
}

fn num(value: &JsonValue, path: &str) -> f64 {
    pointer(value, path)
        .and_then(JsonValue::as_f64)
        .unwrap_or(0.0)
}

/// `$1.234`, `$3.287 (sub)`, `unknown`, or a sum of those; `-` when nothing was spent.
fn format_cost(cost: &JsonValue, tokens: f64) -> String {
    let mut parts = Vec::new();
    if let Some(reported) = field(cost, "reportedUsd").as_f64() {
        parts.push(usd(reported));
    }
    if let Some(sub) = field(cost, "subscriptionUsd").as_f64() {
        parts.push(if sub > 0.0 {
            format!("{} (sub)", usd(sub))
        } else {
            "subscription".into()
        });
    }
    let unpriced = num(cost, "/unpricedResponses");
    if unpriced > 0.0 {
        parts.push(if parts.is_empty() {
            "unknown".into()
        } else {
            format!("unknown ({} unpriced)", jsrt::number::to_string(unpriced))
        });
    }
    if parts.is_empty() {
        return if tokens > 0.0 {
            "unknown".into()
        } else {
            "-".into()
        };
    }
    parts.join(" + ")
}

fn format_date(at: f64, options: &TextOptions) -> String {
    let parts = if options.utc {
        jsrt::localtime::fields(at, 0)
    } else {
        options.zone.fields(at)
    };
    format!(
        "{}-{:02}-{:02} {:02}:{:02}",
        parts.year, parts.month, parts.day, parts.hour, parts.minute
    )
}

fn short_path(path: &str, home: &str) -> String {
    if !home.is_empty() && (path == home || path.starts_with(&format!("{home}/"))) {
        format!("~{}", &path[home.len()..])
    } else {
        path.to_string()
    }
}

fn format_bytes(bytes: f64) -> String {
    if bytes < 1024.0 {
        return format!("{} B", jsrt::number::to_string(bytes));
    }
    if bytes < 1024.0 * 1024.0 {
        return format!("{} kB", jsrt::number::to_fixed(bytes / 1024.0, 1));
    }
    format!(
        "{} MB",
        jsrt::number::to_fixed(bytes / (1024.0 * 1024.0), 1)
    )
}

fn plural(count: f64, one: &str) -> String {
    format!(
        "{} {}{}",
        jsrt::number::to_string(count),
        one,
        if count == 1.0 { "" } else { "s" }
    )
}

fn non_zero(pairs: &[(&str, f64)]) -> String {
    pairs
        .iter()
        .filter(|(_, count)| *count > 0.0)
        .map(|(label, count)| format!("{} {label}", jsrt::number::to_string(*count)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn entries(value: &JsonValue) -> Vec<(&String, &JsonValue)> {
    value
        .as_object()
        .map_or_else(Vec::new, jsrt::json::object_entries)
}

fn apis_line(apis: &JsonValue) -> String {
    entries(apis)
        .into_iter()
        .filter(|(_, count)| count.as_f64().unwrap_or(0.0) > 0.0)
        .map(|(name, count)| {
            format!(
                "{name} {}",
                jsrt::number::to_string(count.as_f64().unwrap_or(0.0))
            )
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn cells_line(cells: &JsonValue) -> String {
    let count = num(cells, "/count");
    let failed_suffix = if count > 0.0 {
        format!(", {} failed", jsrt::number::to_string(num(cells, "/failed")))
    } else {
        String::new()
    };
    format!("{}{failed_suffix}", plural(count, "cell"))
}

fn tokens_text(bucket: &JsonValue) -> String {
    let unmeasured = num(bucket, "/unmeasured");
    if num(bucket, "/responses") == 0.0 && unmeasured > 0.0 {
        return NOT_RECORDED.into();
    }
    format!(
        "{}{}",
        format_tokens(num(bucket, "/totalTokens")),
        if unmeasured > 0.0 { " +?" } else { "" }
    )
}

fn format_table_row(row: &[String], widths: &[usize], right: &[usize]) -> String {
    row.iter()
        .enumerate()
        .map(|(col, cell)| {
            if right.contains(&col) {
                pad_start(cell, widths[col])
            } else {
                pad_end(cell, widths[col])
            }
        })
        .collect::<Vec<_>>()
        .join("  ")
        .trim_end_matches(jsrt::string::is_space)
        .to_string()
}

fn table(rows: &[Vec<String>], right: &[usize]) -> Vec<String> {
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        for (col, cell) in row.iter().enumerate() {
            if widths.len() <= col {
                widths.push(0);
            }
            widths[col] = widths[col].max(jsrt::utf16::len(cell));
        }
    }

    rows.iter()
        .map(|row| format_table_row(row, &widths, right))
        .collect()
}

fn str_of<'a>(value: &'a JsonValue, path: &str) -> &'a str {
    pointer(value, path).and_then(JsonValue::as_str).unwrap_or("")
}

fn missing_reason(unrecorded: &JsonMap, path: &str) -> String {
    match unrecorded
        .get(path)
        .and_then(JsonValue::as_str)
        .filter(|text| !text.is_empty())
    {
        Some(why) => format!("{NOT_RECORDED} ({why})"),
        None => NOT_RECORDED.into(),
    }
}

fn push_row(lines: &mut Vec<String>, name: &str, text: &str) {
    lines.push(format!("{}{text}", pad_end(name, LABEL_WIDTH)));
}

fn push_more(lines: &mut Vec<String>, text: &str) {
    lines.push(format!("{}{text}", " ".repeat(LABEL_WIDTH)));
}

fn render_header(lines: &mut Vec<String>, report: &JsonValue, options: &TextOptions) {
    let session = field(report, "session");
    let mode = str_of(report, "/mode");
    let name = str_of(session, "/name");
    let name_suffix = if name.is_empty() {
        String::new()
    } else {
        format!("  {name}")
    };

    lines.push(format!(
        "Session {}{name_suffix}  [{mode}]",
        str_of(session, "/id")
    ));
    lines.push(format!(
        "{}  ·  {} to {}{}  ·  {}",
        short_path(str_of(session, "/cwd"), options.home),
        format_date(num(session, "/createdAt"), options),
        format_date(num(session, "/modifiedAt"), options),
        if options.utc { " UTC" } else { "" },
        format_bytes(num(session, "/bytes"))
    ));
    lines.push(String::new());
}

fn render_turns_and_root(
    lines: &mut Vec<String>,
    report: &JsonValue,
    unrecorded: &JsonMap,
    partial: &str,
) {
    let turns = field(report, "turns");
    if turns.is_null() {
        push_row(lines, "Turns", &missing_reason(unrecorded, "turns"));
    } else {
        let ended = non_zero(&[
            ("aborted", num(turns, "/aborted")),
            ("failed", num(turns, "/failed")),
            ("running", num(turns, "/running")),
        ]);
        let ended_suffix = if ended.is_empty() {
            String::new()
        } else {
            format!(" ({ended})")
        };
        push_row(
            lines,
            "Turns",
            &format!(
                "{}, {} wall{ended_suffix}{partial}",
                plural(num(turns, "/count"), "turn"),
                format_elapsed(num(turns, "/wallMs")),
            ),
        );
    }

    let root_models = pointer(report, "/root/models")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default();
    let root_text = if !root_models.is_empty() {
        root_models
            .iter()
            .map(|item| {
                format!(
                    "{} ({})",
                    str_of(item, "/model"),
                    plural(num(item, "/responses"), "response")
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    } else if unrecorded
        .get("root.models")
        .and_then(JsonValue::as_str)
        .is_some_and(|text| !text.is_empty())
    {
        missing_reason(unrecorded, "root.models")
    } else {
        "no model response yet".into()
    };
    push_row(lines, "Root", &root_text);
}

fn format_other_tool(name: &str, tool: &JsonValue) -> String {
    let failed = num(tool, "/failed");
    let failed_part = if failed > 0.0 {
        format!(" ({} failed)", jsrt::number::to_string(failed))
    } else {
        String::new()
    };
    format!(
        "{name} {}{failed_part}",
        jsrt::number::to_string(num(tool, "/calls")),
    )
}

fn render_cells(
    lines: &mut Vec<String>,
    report: &JsonValue,
    unrecorded: &JsonMap,
    partial: &str,
) {
    let cells = field(report, "cells");
    if cells.is_null() {
        push_row(lines, "Cells", &missing_reason(unrecorded, "cells"));
        return;
    }

    let source_note = if str_of(cells, "/source") == "counters" {
        "  (runtime count)"
    } else {
        ""
    };
    push_row(
        lines,
        "Cells",
        &format!("{}{source_note}{partial}", cells_line(field(cells, "total"))),
    );

    let apis = apis_line(field(field(cells, "total"), "apis"));
    if !apis.is_empty() {
        push_more(lines, &apis);
    }

    let sub = num(cells, "/subagents/count");
    let other = num(cells, "/other/count");
    if sub > 0.0 || other > 0.0 {
        let other_part = if other > 0.0 {
            format!(" · other lanes {}", jsrt::number::to_string(other))
        } else {
            String::new()
        };
        push_more(
            lines,
            &format!(
                "root {} · sub-agents {}{other_part}",
                jsrt::number::to_string(num(cells, "/root/count")),
                jsrt::number::to_string(sub),
            ),
        );
    }

    let tools = entries(field(cells, "otherTools"));
    if !tools.is_empty() {
        let text = tools
            .iter()
            .map(|(name, tool)| format_other_tool(name, tool))
            .collect::<Vec<_>>()
            .join(" · ");
        push_more(lines, &format!("other tools: {text}"));
    }
}

fn render_frames(lines: &mut Vec<String>, report: &JsonValue, frames: &JsonValue) {
    if num(frames, "/count") == 0.0 {
        push_row(lines, "Frames", "0");
        return;
    }

    let states = non_zero(&[
        ("complete", num(frames, "/complete")),
        ("incomplete", num(frames, "/incomplete")),
        ("failed", num(frames, "/failed")),
        ("cancelled", num(frames, "/cancelled")),
        ("running", num(frames, "/running")),
    ]);
    let nested = num(frames, "/nested");
    let nested_part = if nested > 0.0 {
        format!(" · {} nested", jsrt::number::to_string(nested))
    } else {
        String::new()
    };
    let frame_lane = field(field(field(report, "usage"), "lanes"), "frames");

    push_row(
        lines,
        "Frames",
        &format!(
            "{}: {states}{nested_part} · {} tokens",
            jsrt::number::to_string(num(frames, "/count")),
            tokens_text(frame_lane)
        ),
    );

    let calls = field(frames, "calls");
    if !calls.is_null() {
        push_more(
            lines,
            &format!(
                "from {} and {}",
                plural(num(calls, "/map"), "rlm.map call"),
                plural(num(calls, "/infer"), "rlm.infer call")
            ),
        );
    }

    let reasons = entries(field(frames, "incompleteReasons"));
    if !reasons.is_empty() {
        let text = reasons
            .iter()
            .map(|(reason, count)| {
                format!(
                    "{reason} {}",
                    jsrt::number::to_string(count.as_f64().unwrap_or(0.0))
                )
            })
            .collect::<Vec<_>>()
            .join(" · ");
        push_more(lines, &format!("incomplete: {text}"));
    }

    for model in field(frames, "byModel").as_array().into_iter().flatten() {
        push_more(
            lines,
            &format!(
                "{}  {}  {} tokens",
                str_of(model, "/model"),
                plural(num(model, "/count"), "frame"),
                format_tokens(num(model, "/tokens"))
            ),
        );
    }
}

fn render_subagent_models(lines: &mut Vec<String>, subagents: &JsonValue) {
    for model in field(subagents, "byModel").as_array().into_iter().flatten() {
        let count = num(model, "/count");
        let unmeasured = num(model, "/unmeasured");
        let tokens = if unmeasured == count {
            format!("tokens {NOT_RECORDED}")
        } else {
            let unmeasured_part = if unmeasured > 0.0 {
                format!(
                    " ({} {NOT_RECORDED})",
                    jsrt::number::to_string(unmeasured)
                )
            } else {
                String::new()
            };
            format!("{} tokens{unmeasured_part}", format_tokens(num(model, "/tokens")))
        };
        push_more(
            lines,
            &format!(
                "{}  {}  {tokens}",
                str_of(model, "/model"),
                plural(count, "sub-agent")
            ),
        );
    }
}

fn render_subagents(lines: &mut Vec<String>, subagents: &JsonValue) {
    if num(subagents, "/count") == 0.0 {
        push_row(lines, "Sub-agents", "0");
        return;
    }

    let states = non_zero(&[
        ("completed", num(subagents, "/completed")),
        ("failed", num(subagents, "/failed")),
        ("cancelled", num(subagents, "/cancelled")),
        ("interrupted", num(subagents, "/interrupted")),
        ("running", num(subagents, "/running")),
    ]);
    let nested = num(subagents, "/nested");
    let nested_part = if nested > 0.0 {
        format!(" ({} nested)", jsrt::number::to_string(nested))
    } else {
        String::new()
    };

    push_row(
        lines,
        "Sub-agents",
        &format!(
            "{}: {states} · max depth {}{nested_part}",
            jsrt::number::to_string(num(subagents, "/count")),
            jsrt::number::to_string(num(subagents, "/maxDepth")),
        ),
    );

    let verdicts = field(subagents, "verdicts");
    let unverified = num(verdicts, "/unverified");
    let unverified_part = if unverified > 0.0 {
        format!(
            " ({})",
            non_zero(&[
                ("without a verdict", num(verdicts, "/none")),
                ("unchecked", num(verdicts, "/unchecked")),
                ("invalid", num(verdicts, "/invalid")),
            ])
        )
    } else {
        String::new()
    };
    push_more(
        lines,
        &format!(
            "verdicts: {} verified · {} contradicted · {} unverified{unverified_part}",
            jsrt::number::to_string(num(verdicts, "/verified")),
            jsrt::number::to_string(num(verdicts, "/contradicted")),
            jsrt::number::to_string(unverified),
        ),
    );

    render_subagent_models(lines, subagents);

    for worktree in field(subagents, "worktrees").as_array().into_iter().flatten() {
        push_more(
            lines,
            &format!(
                "worktree {}: {}, merge {}",
                str_of(worktree, "/branch"),
                plural(num(worktree, "/changedFiles"), "file"),
                field(worktree, "merge").as_str().unwrap_or(NOT_RECORDED)
            ),
        );
    }
}

fn render_other_work(lines: &mut Vec<String>, depth: &JsonValue, unrecorded: &JsonMap) {
    let workflows = field(depth, "workflows");
    let workflows_text = if workflows.is_null() {
        missing_reason(unrecorded, "depth.workflows")
    } else {
        plural(num(workflows, "/runs"), "run")
    };
    push_row(lines, "Workflows", &workflows_text);

    let typed = entries(field(field(depth, "typedAgents"), "byDefinition"));
    let typed_part = if typed.is_empty() {
        String::new()
    } else {
        let joined = typed
            .iter()
            .map(|(def, count)| {
                format!(
                    "{def} {}",
                    jsrt::number::to_string(count.as_f64().unwrap_or(0.0))
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(" ({joined})")
    };
    push_row(
        lines,
        "Other work",
        &format!(
            "{}{typed_part} · {}",
            plural(num(depth, "/typedAgents/count"), "typed-agent task"),
            plural(num(depth, "/backgroundJobs/count"), "background job")
        ),
    );
}

fn usage_row(name: &str, bucket: &JsonValue) -> Vec<String> {
    vec![
        format!("  {name}"),
        jsrt::number::to_string(num(bucket, "/responses")),
        format_tokens(num(bucket, "/input")),
        format_tokens(num(bucket, "/output")),
        format_tokens(num(bucket, "/cacheRead")),
        format_tokens(num(bucket, "/cacheWrite")),
        tokens_text(bucket),
        format_cost(field(bucket, "cost"), num(bucket, "/totalTokens")),
    ]
}

fn usage_header(first: &str) -> Vec<String> {
    [
        first,
        "responses",
        "input",
        "output",
        "cache read",
        "cache write",
        "total",
        "cost",
    ]
    .map(String::from)
    .to_vec()
}

fn render_usage_notes(lines: &mut Vec<String>, total: &JsonValue, mode: &str) {
    let mut notes = Vec::new();
    if mode == "ultron claude" {
        notes.push(
            concat!(
                "root n/r: Claude Code owns the root conversation; ",
                "its tokens and cost are Claude Code's, not in this session.",
            )
            .to_string(),
        );
    }
    if !field(field(total, "cost"), "subscriptionUsd").is_null() {
        notes.push(
            concat!(
                "(sub): made on a subscription login; ",
                "the amount is the provider's notional figure, not a charge.",
            )
            .into(),
        );
    }
    let unpriced = num(total, "/cost/unpricedResponses");
    if unpriced > 0.0 {
        notes.push(format!(
            "unknown: {} used tokens and reported no price.",
            plural(unpriced, "response")
        ));
    }
    let unmeasured = num(total, "/unmeasured");
    if unmeasured > 0.0 {
        notes.push(format!(
            "+?: {} reported no usage; their tokens are not in the totals.",
            plural(unmeasured, "sub-agent")
        ));
    }
    let cache_read = num(total, "/cacheRead");
    let prompt_tokens = num(total, "/input") + cache_read;
    if cache_read > 0.0 && prompt_tokens > 0.0 {
        let pct = jsrt::number::round(cache_read / prompt_tokens * 100.0);
        notes.push(format!(
            "cache hit: {}% ({} cached of {} prompt tokens).",
            jsrt::number::to_string(pct),
            format_tokens(cache_read),
            format_tokens(prompt_tokens),
        ));
    }
    for note in notes {
        lines.push(format!("  {note}"));
    }
}

fn render_tokens_and_cost(lines: &mut Vec<String>, report: &JsonValue, mode: &str) {
    lines.push(String::new());
    lines.push("Tokens and cost".into());
    let usage = field(report, "usage");
    let lanes = field(usage, "lanes");
    let mut rows = vec![usage_header("  lane")];

    if mode == "ultron claude" && num(lanes, "/root/responses") == 0.0 {
        let mut row = vec!["  root".to_string()];
        row.extend(std::iter::repeat_n("n/r".to_string(), 7));
        rows.push(row);
    } else {
        rows.push(usage_row("root", field(lanes, "root")));
    }
    rows.push(usage_row("frames", field(lanes, "frames")));
    rows.push(usage_row("sub-agents", field(lanes, "subagents")));
    if num(lanes, "/other/responses") > 0.0 || num(lanes, "/other/unmeasured") > 0.0 {
        rows.push(usage_row("other", field(lanes, "other")));
    }
    rows.push(usage_row("total", field(usage, "total")));

    let numeric = [1, 2, 3, 4, 5, 6];
    lines.extend(table(&rows, &numeric));

    let models = field(usage, "models")
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !models.is_empty() {
        let mut model_rows = vec![usage_header("  model")];
        for model in &models {
            model_rows.push(usage_row(str_of(model, "/model"), model));
        }
        lines.extend(table(&model_rows, &numeric));
    }
    render_usage_notes(lines, field(usage, "total"), mode);
}

fn format_guard_line(guard: &JsonValue, since: &str) -> String {
    format!(
        "{}, {} blocked, {} unchecked · after cells: {}, {} · {}{since}",
        plural(num(guard, "/checks"), "check"),
        jsrt::number::to_string(num(guard, "/blocked")),
        jsrt::number::to_string(num(guard, "/unchecked")),
        plural(num(guard, "/afterChecks"), "check"),
        plural(num(guard, "/afterFindings"), "finding"),
        format_elapsed(num(guard, "/ms"))
    )
}

fn render_guardrails(
    lines: &mut Vec<String>,
    report: &JsonValue,
    unrecorded: &JsonMap,
    counters_since: Option<f64>,
    options: &TextOptions,
) {
    lines.push(String::new());
    lines.push("Guardrails".into());
    let guardrails = field(report, "guardrails");
    let since = counters_since.map_or(String::new(), |val| {
        format!(" (counted since {})", format_date(val, options))
    });

    let guards = field(guardrails, "guards");
    if guards.is_null() {
        push_row(lines, "  Loki", &missing_reason(unrecorded, "guardrails.guards"));
    } else if entries(guards).is_empty() {
        push_row(lines, "  Loki", &format!("no write was checked{since}"));
    } else {
        for (name, guard) in entries(guards) {
            push_row(lines, &format!("  {name}"), &format_guard_line(guard, &since));
        }
    }

    let secrets = field(guardrails, "secretsMasked");
    let secrets_text = if secrets.is_null() {
        missing_reason(unrecorded, "guardrails.secretsMasked")
    } else {
        format!(
            "{} masked",
            jsrt::number::to_string(secrets.as_f64().unwrap_or(0.0))
        )
    };
    push_row(lines, "  Secrets", &secrets_text);

    let hints_val = field(guardrails, "hints");
    let hints = entries(hints_val);
    let stuck = field(hints_val, "stuck-loop").as_f64().unwrap_or(0.0);
    let extra_hints: String = hints
        .iter()
        .filter(|(tag, _)| tag.as_str() != "stuck-loop")
        .map(|(tag, count)| {
            format!(
                " · {tag} {}",
                jsrt::number::to_string(count.as_f64().unwrap_or(0.0))
            )
        })
        .collect();
    push_row(
        lines,
        "  Hints",
        &format!("stuck-loop {}{extra_hints}", jsrt::number::to_string(stuck)),
    );

    let nudges = field(guardrails, "nudges");
    let nudges_text = if nudges.is_null() {
        missing_reason(unrecorded, "guardrails.nudges")
    } else {
        format!(
            "tool rounds {} · wait {} · skill {}",
            jsrt::number::to_string(num(nudges, "/toolRounds")),
            jsrt::number::to_string(num(nudges, "/wait")),
            jsrt::number::to_string(num(nudges, "/skill"))
        )
    };
    push_row(lines, "  Nudges", &nudges_text);

    let limits = field(guardrails, "usageLimitBlocks");
    let limits_text = if limits.is_null() {
        missing_reason(unrecorded, "guardrails.usageLimitBlocks")
    } else {
        format!(
            "{}{since}",
            plural(limits.as_f64().unwrap_or(0.0), "usage-limit block")
        )
    };
    push_row(lines, "  Limits", &limits_text);
}

fn render_memory(lines: &mut Vec<String>, report: &JsonValue, unrecorded: &JsonMap) {
    lines.push(String::new());
    lines.push("Memory".into());
    let memory = field(report, "memory");
    let operations = field(memory, "operations");
    if operations.is_null() {
        push_row(
            lines,
            "  Store",
            &missing_reason(unrecorded, "memory.operations"),
        );
    } else {
        let text = entries(operations)
            .iter()
            .map(|(op, count)| {
                format!(
                    "{op} {}",
                    jsrt::number::to_string(count.as_f64().unwrap_or(0.0))
                )
            })
            .collect::<Vec<_>>()
            .join(" · ");
        push_row(lines, "  Store", &text);
    }

    let recall = field(memory, "recall");
    if recall.is_object() {
        let count = |key: &str| field(recall, key).as_f64().unwrap_or(0.0);
        let memories = count("memories");
        let mut text = format!(
            "{} · {} {}",
            plural(count("messages"), "automatic recall"),
            jsrt::number::to_string(memories),
            if memories == 1.0 { "memory" } else { "memories" }
        );
        if count("briefs") > 0.0 {
            text.push_str(&format!(" · {}", plural(count("briefs"), "project brief")));
        }
        if count("stale") > 0.0 {
            text.push_str(&format!(" · {} stale", jsrt::number::to_string(count("stale"))));
        }
        push_row(lines, "  Recall", &text);
    }
}

/// The full report of one session, as lines.
pub fn render_session_report(report: &JsonValue, options: &TextOptions) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let empty = JsonMap::new();
    let unrecorded = field(report, "unrecorded").as_object().unwrap_or(&empty);
    let depth = field(report, "depth");
    let mode = str_of(report, "/mode");

    render_header(&mut lines, report, options);
    push_row(&mut lines, "Depth", str_of(depth, "/verdict"));

    let counters_since = pointer(report, "/guardrails/countersSince").and_then(JsonValue::as_f64);
    let partial = match counters_since {
        Some(since) if mode == "ultron claude" => {
            format!(" (counted since {})", format_date(since, options))
        }
        _ => String::new(),
    };

    render_turns_and_root(&mut lines, report, unrecorded, &partial);
    render_cells(&mut lines, report, unrecorded, &partial);
    render_frames(&mut lines, report, field(depth, "frames"));
    render_subagents(&mut lines, field(depth, "subagents"));
    render_other_work(&mut lines, depth, unrecorded);
    render_tokens_and_cost(&mut lines, report, mode);
    render_guardrails(&mut lines, report, unrecorded, counters_since, options);
    render_memory(&mut lines, report, unrecorded);
    lines
}

fn table_model(report: &JsonValue) -> String {
    let models = pointer(report, "/root/models").and_then(JsonValue::as_array);
    match models.and_then(|list| list.first()) {
        Some(first) => {
            let model = str_of(first, "/model").to_string();
            let count = models.map_or(0, Vec::len);
            if count > 1 {
                format!("{model} +{}", count - 1)
            } else {
                model
            }
        }
        None if str_of(report, "/mode") == "ultron claude" => "Claude Code".into(),
        None => "-".into(),
    }
}

fn clip(text: &str, width: usize) -> String {
    if jsrt::utf16::len(text) <= width {
        text.to_string()
    } else {
        format!(
            "…{}",
            jsrt::utf16::skip(text, jsrt::utf16::len(text) - width + 1)
        )
    }
}

/// One line per session, in the order given.
pub fn render_session_table(reports: &[JsonValue], options: &TextOptions) -> Vec<String> {
    let mut rows: Vec<Vec<String>> = vec![
        [
            "LAST ACTIVE",
            "ID",
            "CWD",
            "MODE",
            "MODEL",
            "TURNS",
            "CELLS",
            "FRAMES",
            "SUBS",
            "TOKENS",
            "COST",
            "DEPTH",
        ]
        .map(String::from)
        .to_vec(),
    ];
    let mut unrecorded = false;

    for report in reports {
        let mut count = |value: Option<f64>| match value {
            None => {
                unrecorded = true;
                "n/r".to_string()
            }
            Some(val) => jsrt::number::to_string(val),
        };
        let total = field(field(report, "usage"), "total");
        let unknown_usage = str_of(report, "/mode") == "ultron claude"
            && num(total, "/responses") == 0.0
            && num(total, "/unmeasured") == 0.0;
        let id = str_of(report, "/session/id");
        let turns = count(pointer(report, "/turns/count").and_then(JsonValue::as_f64));
        let cells = count(pointer(report, "/cells/total/count").and_then(JsonValue::as_f64));
        let (tokens, cost) = if unknown_usage {
            (count(None), count(None))
        } else {
            (
                tokens_text(total),
                format_cost(field(total, "cost"), num(total, "/totalTokens")),
            )
        };

        rows.push(vec![
            format_date(num(report, "/session/modifiedAt"), options),
            jsrt::utf16::head(id, 13).to_string(),
            clip(
                &short_path(str_of(report, "/session/cwd"), options.home),
                32,
            ),
            str_of(report, "/mode").to_string(),
            clip(&table_model(report), 34),
            turns,
            cells,
            jsrt::number::to_string(num(report, "/depth/frames/count")),
            jsrt::number::to_string(num(report, "/depth/subagents/count")),
            tokens,
            cost,
            str_of(report, "/depth/verdict").to_string(),
        ]);
    }

    let mut lines = table(&rows, &[5, 6, 7, 8, 9]);
    if unrecorded {
        lines.push(
            concat!(
                "n/r: not recorded by that session (never zero). ",
                "Tokens and cost of an `ultron claude` session leave out the root, ",
                "which is Claude Code's.",
            )
            .into(),
        );
    }
    lines
}

/// `text.padEnd(width)`, in UTF-16 code units.
fn pad_end(text: &str, width: usize) -> String {
    format!(
        "{text}{}",
        " ".repeat(width.saturating_sub(jsrt::utf16::len(text)))
    )
}

/// `text.padStart(width)`, in UTF-16 code units.
fn pad_start(text: &str, width: usize) -> String {
    format!(
        "{}{text}",
        " ".repeat(width.saturating_sub(jsrt::utf16::len(text)))
    )
}

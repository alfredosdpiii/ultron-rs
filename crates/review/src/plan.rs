//! From an engine result to what is posted (`autoreview/plan.ts`, levels from `types.ts`): the verdict, a few inline
//! comments, and the body. Pure functions; nothing here talks to GitHub.
//!
//! - Verdict: REQUEST_CHANGES when a confirmed finding is at or above `blockAt`, or an earlier one is still present
//!   at that level; APPROVE only when coverage was complete; otherwise COMMENT. The account's own pull request, and
//!   a closed or merged one, always get COMMENT. On a re-review, a new finding on lines that did not change since
//!   the last review blocks only when critical; one at `blockAt` or above makes it COMMENT, not APPROVE.
//! - Few, short comments, ranked by level and evidence strength; a nit takes a slot only when one is left.
//! - An inline comment sits on its line or the nearest diff line within three; else the body names it.

use ai::OrderedMap;
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue, expect_object, impl_json_string_enum,
    impl_json_struct, optional_field, optional_field_or, require_field,
};

use crate::settings::SIGNATURE;

pub const LEVELS: [&str; 5] = ["critical", "high", "medium", "low", "nit"];
pub const DEFAULT_BLOCK_AT: &str = "medium";
pub const DEFAULT_MAX_COMMENTS: i64 = crate::settings::DEFAULT_MAX_COMMENTS as i64;
pub const RELOCATE_WITHIN: i64 = 3;
/// An inline comment's sentences (before any code block) aim to stay under this.
const MAX_BLOCKING_LISTED: usize = 8;
const MAX_FINDINGS_LISTED: usize = 12;
const MAX_NOT_CHECKED: usize = 3;
const MAX_BODY_LINES: usize = 80;
/// `notChecked` lines that account for internal pass skipping/bookkeeping: kept in the record, not posted.
const PIPELINE_ACCOUNTING: [&str; 8] = [
    "Not traced by the deep pass",
    "Checks the deep pass",
    "AI and LLM integration reviewer skipped",
    "Correctness reviewer skipped",
    "Architecture and maintainability reviewer skipped",
    "Tests and QA reviewer skipped",
    "Conventions: exceeded",
    "Conventions: CLAUDE.md changed",
];
const MAX_SOURCES_LISTED: usize = 6;
const MAX_MISSING_LISTED: usize = 6;
const STRENGTHS: [&str; 3] = ["test", "outside", "diff"];

/// A finding's level: its `level`, or its old-scale `severity` (blocker, major, minor) mapped to one; else `low`.
pub fn level_of(level: Option<&str>, severity: Option<&str>) -> &'static str {
    for name in [level, severity].into_iter().flatten() {
        if let Some(level) = LEVELS.iter().find(|item| **item == name) {
            return level;
        }
        match name {
            "blocker" => return "critical",
            "major" => return "high",
            "minor" => return "low",
            _ => {}
        }
    }
    "low"
}

/// A level on the old scale; medium has no equal there and is written as `minor`.
pub fn severity_of(level: &str) -> &'static str {
    match level {
        "critical" => "blocker",
        "high" => "major",
        "nit" => "nit",
        _ => "minor",
    }
}

fn rank(level: &str) -> usize {
    LEVELS.iter().position(|item| *item == level).unwrap_or(LEVELS.len())
}

fn at_or_above(level: &str, threshold: &str) -> bool {
    rank(level) <= rank(threshold)
}

fn decode_line_ranges(value: &JsonValue) -> Result<OrderedMap<String, Vec<(i64, i64)>>, JsonDecodeError> {
    let object = expect_object(value)?;
    let mut out = OrderedMap::new();
    for (path, ranges_val) in object {
        let arr = ranges_val
            .as_array()
            .ok_or_else(|| JsonDecodeError::new(format!("expected array, got {}", ranges_val.kind_name())).at_field(path))?;
        let mut ranges = Vec::with_capacity(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            let pair = item
                .as_array()
                .filter(|p| p.len() == 2)
                .ok_or_else(|| JsonDecodeError::new("expected 2-element range array").at_index(idx).at_field(path))?;
            let start = i64::from_json(&pair[0])
                .map_err(|e| e.at_index(0).at_index(idx).at_field(path))?;
            let end = i64::from_json(&pair[1])
                .map_err(|e| e.at_index(1).at_index(idx).at_field(path))?;
            ranges.push((start, end));
        }
        out.insert(path.clone(), ranges);
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub file: String,
    pub line: i64,
}

impl_json_struct!(Place {
    required file: "file",
    required line: "line",
});

/// The fields of an engine finding the plan reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineFinding {
    pub file: String,
    pub line: i64,
    pub end_line: Option<i64>,
    pub level: Option<String>,
    pub severity: Option<String>,
    /// `test`, `outside` or `diff` (absent: `diff`).
    pub strength: Option<String>,
    pub also_at: Option<Vec<Place>>,
    pub scenario: Option<String>,
    pub category: String,
    pub claim: String,
    pub why: String,
    pub suggested_fix: Option<String>,
    /// The exact new text of lines `line..endLine`, when the fix is a drop-in replacement.
    pub replacement: Option<String>,
    pub source: Option<String>,
    pub lesson: Option<String>,
    /// The verifier's sentence on why the finding has this level and not a neighbouring one.
    pub level_reason: Option<String>,
    /// `confirmed` or `uncertain`.
    pub verification: String,
}

impl_json_struct!(EngineFinding {
    required file: "file",
    required line: "line",
    optional end_line: "endLine",
    optional level: "level",
    optional severity: "severity",
    optional strength: "strength",
    optional also_at: "alsoAt",
    optional scenario: "scenario",
    default category: "category" = String::new(),
    required claim: "claim",
    default why: "why" = String::new(),
    optional suggested_fix: "suggestedFix",
    optional replacement: "replacement",
    optional source: "source",
    optional lesson: "lesson",
    optional level_reason: "levelReason",
    required verification: "verification",
});

impl EngineFinding {
    pub fn level(&self) -> &'static str {
        level_of(self.level.as_deref(), self.severity.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EarlierStatus {
    pub file: String,
    pub line: i64,
    pub level: Option<String>,
    pub severity: Option<String>,
    /// `fixed`, `still_present`, `not_applicable` or `unknown`.
    pub status: String,
    pub claim: String,
    /// What the re-check saw (the quoted line).
    pub evidence: String,
}

impl_json_struct!(EarlierStatus {
    required file: "file",
    required line: "line",
    optional level: "level",
    optional severity: "severity",
    required status: "status",
    default claim: "claim" = String::new(),
    default evidence: "evidence" = String::new(),
});

#[derive(Debug, Clone, PartialEq)]
pub struct AlsoRaised {
    pub by: Vec<String>,
}

impl_json_struct!(AlsoRaised {
    required by: "by",
});

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dropped {
    pub rejected: i64,
}

impl_json_struct!(Dropped {
    default rejected: "rejected" = 0,
});

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Timing {
    pub total_ms: f64,
}

impl_json_struct!(Timing {
    required total_ms: "totalMs",
});

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    pub cost_usd: f64,
    pub frames: f64,
    pub tokens: f64,
}

impl_json_struct!(Usage {
    required cost_usd: "costUsd",
    required frames: "frames",
    required tokens: "tokens",
});

/// The fields of an engine result the plan reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineResult {
    pub complete: bool,
    pub files: i64,
    pub added: i64,
    pub removed: i64,
    pub findings: Vec<EngineFinding>,
    /// Real problems the verifier found in code the change did not alter (Rust-only): named in the body, never
    /// inline, never blocking.
    pub preexisting: Vec<EngineFinding>,
    pub also_raised: Vec<AlsoRaised>,
    pub earlier: Vec<EarlierStatus>,
    pub dropped: Dropped,
    pub timing: Timing,
    pub usage: Usage,
    pub assurance: Option<Vec<String>>,
    pub not_checked: Vec<String>,
    pub incomplete: Vec<String>,
    /// New-file line ranges of the diff's hunks, by path.
    pub diff_lines: OrderedMap<String, Vec<(i64, i64)>>,
}

impl JsonDecode for EngineResult {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let diff_lines = match object.get("diffLines") {
            None | Some(JsonValue::Null) => OrderedMap::new(),
            Some(entry) => decode_line_ranges(entry).map_err(|e| e.at_field("diffLines"))?,
        };
        Ok(Self {
            complete: require_field(object, "complete")?,
            files: require_field(object, "files")?,
            added: require_field(object, "added")?,
            removed: require_field(object, "removed")?,
            findings: require_field(object, "findings")?,
            preexisting: optional_field_or(object, "preexisting", Vec::new())?,
            also_raised: optional_field_or(object, "alsoRaised", Vec::new())?,
            earlier: optional_field_or(object, "earlier", Vec::new())?,
            dropped: optional_field_or(object, "dropped", Dropped::default())?,
            timing: require_field(object, "timing")?,
            usage: require_field(object, "usage")?,
            assurance: optional_field(object, "assurance")?,
            not_checked: optional_field_or(object, "notChecked", Vec::new())?,
            incomplete: optional_field_or(object, "incomplete", Vec::new())?,
            diff_lines,
        })
    }
}

impl EngineResult {
    /// The plan's view of an engine's raw result; an unreadable result is an error, never an empty review.
    pub fn parse(raw: &JsonValue) -> Result<EngineResult, String> {
        EngineResult::from_json(raw).map_err(|error| format!("the engine returned an unreadable result: {error}"))
    }
}

#[derive(Debug, Clone)]
pub struct PlanOptions {
    /// The reviewing account wrote the pull request.
    pub self_authored: bool,
    /// `open`, `closed` or `merged`.
    pub state: String,
    pub head_sha: String,
    /// A re-review of the changes since this commit.
    pub since_sha: Option<String>,
    pub signature: bool,
    pub block_at: Option<String>,
    pub never_request_changes: bool,
    pub max_comments: Option<i64>,
    /// More changed lines (added plus removed) than this requests changes; `None` or `0` disables the limit.
    pub max_pr_lines: Option<i64>,
    /// A cherry-pick or promotion: only what differs from the merged pull requests it carries was read.
    pub promotion: Option<PromotionNote>,
    /// A re-review: the new-file line ranges, by path, that changed since this account's last review (empty when
    /// the head did not move). `None` (a first review, a force-push) puts every line in play.
    pub fresh_lines: Option<OrderedMap<String, Vec<(i64, i64)>>>,
}

impl JsonDecode for PlanOptions {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let fresh_lines = match object.get("freshLines") {
            None | Some(JsonValue::Null) => None,
            Some(entry) => Some(decode_line_ranges(entry).map_err(|e| e.at_field("freshLines"))?),
        };
        Ok(Self {
            self_authored: require_field(object, "selfAuthored")?,
            state: require_field(object, "state")?,
            head_sha: require_field(object, "headSha")?,
            since_sha: optional_field(object, "sinceSha")?,
            signature: require_field(object, "signature")?,
            block_at: optional_field(object, "blockAt")?,
            never_request_changes: optional_field_or(object, "neverRequestChanges", false)?,
            max_comments: optional_field(object, "maxComments")?,
            max_pr_lines: optional_field(object, "maxPrLines")?,
            promotion: optional_field(object, "promotion")?,
            fresh_lines,
        })
    }
}

/// What a cherry-pick or promotion carries (`promotion.rs`): its sources and what matched them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PromotionNote {
    pub sources: Vec<String>,
    pub carried_lines: u64,
    pub carried_files: u64,
    pub context_files: u64,
    pub missing: Vec<crate::promotion::Missing>,
    /// Every changed line was carried: nothing was left to read.
    pub entire: bool,
}

impl_json_struct!(PromotionNote {
    required sources: "sources",
    required carried_lines: "carriedLines",
    required carried_files: "carriedFiles",
    default context_files: "contextFiles" = 0,
    required missing: "missing",
    default entire: "entire" = false,
});

fn counted_noun(n: u64, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// `a`, `a and b`, `a, b and c`; past `max`, `a, b, ... and N more`.
fn listed(items: &[String], max: usize) -> String {
    let shown: Vec<&str> = items.iter().take(max).map(String::as_str).collect();
    let rest = items.len().saturating_sub(max);
    match (shown.as_slice(), rest) {
        ([], _) => String::new(),
        ([one], 0) => (*one).to_string(),
        (_, 0) => format!("{} and {}", shown[..shown.len() - 1].join(", "), shown[shown.len() - 1]),
        (_, rest) => format!("{} and {rest} more", shown.join(", ")),
    }
}

/// The lead of the body for a cherry-pick: what it carries and that the rest was read, or that there was no rest.
fn promotion_lead(note: &PromotionNote) -> String {
    let names = listed(&note.sources, MAX_SOURCES_LISTED);
    let matches = if note.carried_lines == 1 { "matches" } else { "match" };
    let them = if note.sources.len() == 1 { "it" } else { "them" };
    if note.entire {
        let what = if note.carried_lines == 1 {
            "its one changed line matches".to_string()
        } else {
            format!("all {} changed lines match", note.carried_lines)
        };
        let was = if note.carried_lines == 1 { "was" } else { "were" };
        return format!(
            "Cherry-pick of {names}: {what} {them} line for line and {was} reviewed there; nothing else changed."
        );
    }
    let files = if note.carried_files > 0 {
        format!(" ({} entirely)", counted_noun(note.carried_files, "file"))
    } else {
        String::new()
    };
    let context = if note.context_files > 0 {
        format!(
            ", and in full {} where this branch's code differs from what {} reviewed against",
            counted_noun(note.context_files, "file"),
            if note.sources.len() == 1 { "it was" } else { "they were" }
        )
    } else {
        String::new()
    };
    format!(
        "Cherry-pick of {names}: {} {matches} {them} line for line and {} reviewed there{files}; this review reads the \
         rest{context}.",
        counted_noun(note.carried_lines, "changed line"),
        if note.carried_lines == 1 { "was" } else { "were" }
    )
}

/// The lines the sources add that the head does not have, for the author to confirm.
fn promotion_missing(note: &PromotionNote) -> Option<String> {
    if note.missing.is_empty() {
        return None;
    }
    let named: Vec<String> = note
        .missing
        .iter()
        .take(MAX_MISSING_LISTED)
        .map(|missing| format!("`{}` ({})", missing.path, counted_noun(missing.lines, "line")))
        .collect();
    let more = note.missing.len().saturating_sub(MAX_MISSING_LISTED);
    let more = if more > 0 {
        format!(", and {} more", counted_noun(more as u64, "file"))
    } else {
        String::new()
    };
    let verb = if note.sources.len() == 1 { "adds" } else { "add" };
    Some(format!(
        "Not carried over: lines {} {verb} are not in this head, in {}{more}. Worth confirming they are left out on purpose.",
        listed(&note.sources, MAX_SOURCES_LISTED),
        named.join(", ")
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Approve,
    RequestChanges,
    Comment,
}

impl_json_string_enum!(Verdict {
    Approve => "approve",
    RequestChanges => "request_changes",
    Comment => "comment",
});

impl Verdict {
    /// The verdict as the state and the outcome name it (its serialized form).
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Approve => "approve",
            Verdict::RequestChanges => "request_changes",
            Verdict::Comment => "comment",
        }
    }

    pub fn event(self) -> &'static str {
        match self {
            Verdict::Approve => "APPROVE",
            Verdict::RequestChanges => "REQUEST_CHANGES",
            Verdict::Comment => "COMMENT",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Verdict::Approve => "Approve",
            Verdict::RequestChanges => "Request changes",
            Verdict::Comment => "Comment",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub verdict: Verdict,
    pub reason: String,
}

impl_json_struct!(Decision {
    required verdict: "verdict",
    required reason: "reason",
});

#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub line: i64,
    pub relocated: bool,
    pub range: (i64, i64),
}

impl JsonEncode for Placed {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("line".into(), self.line.to_json());
        map.insert("relocated".into(), self.relocated.to_json());
        map.insert(
            "range".into(),
            JsonValue::Array(vec![self.range.0.to_json(), self.range.1.to_json()]),
        );
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlannedComment {
    /// Index into the result's findings.
    pub finding: usize,
    /// The marker in the body that identifies the comment when the review is read back.
    pub marker: String,
    pub relocated: bool,
    pub suggestion: bool,
    pub path: String,
    pub line: i64,
    pub side: &'static str,
    pub start_line: Option<i64>,
    pub start_side: Option<&'static str>,
    pub body: String,
}

impl JsonEncode for PlannedComment {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("finding".into(), self.finding.to_json());
        map.insert("marker".into(), self.marker.to_json());
        map.insert("relocated".into(), self.relocated.to_json());
        map.insert("suggestion".into(), self.suggestion.to_json());
        map.insert("path".into(), self.path.to_json());
        map.insert("line".into(), self.line.to_json());
        map.insert("side".into(), JsonValue::String(self.side.to_string()));
        if let Some(start_line) = self.start_line {
            map.insert("start_line".into(), start_line.to_json());
        }
        if let Some(start_side) = self.start_side {
            map.insert("start_side".into(), JsonValue::String(start_side.to_string()));
        }
        map.insert("body".into(), self.body.to_json());
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewPlan {
    pub verdict: Verdict,
    pub event: &'static str,
    pub body: String,
    pub comments: Vec<PlannedComment>,
    /// Confirmed findings named in the body instead of inline, by index.
    pub in_summary: Vec<usize>,
    /// Confirmed findings neither inline nor named: past the comment limit, or nits. By index.
    pub over_cap: Vec<usize>,
}

impl JsonEncode for ReviewPlan {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("verdict".into(), self.verdict.to_json());
        map.insert("event".into(), JsonValue::String(self.event.to_string()));
        map.insert("body".into(), self.body.to_json());
        map.insert("comments".into(), self.comments.to_json());
        map.insert("inSummary".into(), self.in_summary.to_json());
        map.insert("overCap".into(), self.over_cap.to_json());
        JsonValue::Object(map)
    }
}

/// Where an inline comment for `line` can go: the line itself, a diff line within three lines, or nowhere.
pub fn place_line(ranges: Option<&[(i64, i64)]>, line: i64) -> Option<Placed> {
    let mut best: Option<(i64, i64, (i64, i64))> = None;
    for &(start, end) in ranges.unwrap_or_default() {
        let nearest = line.max(start).min(end);
        let distance = (nearest - line).abs();
        if best.is_none_or(|(_, best_distance, _)| distance < best_distance) {
            best = Some((nearest, distance, (start, end)));
        }
    }
    let (line, distance, range) = best?;
    (distance <= RELOCATE_WITHIN).then_some(Placed {
        line,
        relocated: distance > 0,
        range,
    })
}

fn fence(code: &str, info: &str) -> String {
    let mut longest = 2;
    let mut run = 0;
    for c in code.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let ticks = "`".repeat(longest + 1);
    format!("{ticks}{info}\n{code}\n{ticks}")
}

pub fn comment_marker(key: &str) -> String {
    format!("<!-- ultron-autoreview:{key} -->")
}

/// `text` ending as a sentence.
fn sentence(text: &str) -> String {
    let flat = jsrt::string::flatten(text);
    if flat.is_empty() || flat.ends_with(['.', '!', '?', '…', ':']) {
        flat
    } else {
        format!("{flat}.")
    }
}

fn place(file: &str, line: i64) -> String {
    format!("`{file}:{line}`")
}

fn where_(finding: &EngineFinding) -> String {
    place(&finding.file, finding.line)
}

fn non_empty(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|text| !text.is_empty())
}

/// `[level] what is wrong, with the evidence. The fix.`: the sentences of an inline comment.
pub fn comment_text(finding: &EngineFinding) -> String {
    let head = format!("[{}] {}", finding.level(), sentence(&finding.claim));
    let fix = match (&finding.replacement, non_empty(&finding.suggested_fix)) {
        (None, Some(fix)) => sentence(fix),
        _ => String::new(),
    };
    let evidence = match &finding.scenario {
        Some(scenario) if !jsrt::string::trim(scenario).is_empty() => scenario.as_str(),
        _ => finding.why.as_str(),
    };
    let middle = sentence(evidence);
    [head, middle, fix, certainty(finding)]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// How sure the review is, when a run the host made proves it; and when the repository's history lowered it.
pub fn certainty(finding: &EngineFinding) -> String {
    let mut parts = Vec::new();
    if finding.strength.as_deref() == Some("test") {
        parts.push("Proven by a test run.".to_string());
    }
    if let Some(lesson) = non_empty(&finding.lesson) {
        parts.push(format!("Posted as a note: this repository {lesson}."));
    }
    parts.join(" ")
}

fn replacement_part(replacement: &str, suggestion: bool, line: i64, end: i64) -> String {
    if suggestion {
        return fence(replacement, "suggestion");
    }
    let lines = if end > line {
        format!("lines {line}-{end}")
    } else {
        format!("line {line}")
    };
    format!("Suggested replacement for {lines}:\n\n{}", fence(replacement, ""))
}

/// The inline comment of one finding, or none when its line cannot be placed on the diff.
pub fn plan_comment(
    finding: &EngineFinding,
    index: usize,
    ranges: Option<&[(i64, i64)]>,
    key: &str,
) -> Option<PlannedComment> {
    let placed = place_line(ranges, finding.line)?;
    let end = finding
        .end_line
        .filter(|end| *end > finding.line)
        .unwrap_or(finding.line);
    let span_in_hunk = !placed.relocated && end >= placed.range.0 && end <= placed.range.1;
    let multi = span_in_hunk && end > finding.line;
    let suggestion = finding.replacement.is_some() && span_in_hunk;
    let mut parts = vec![comment_text(finding)];
    if placed.relocated {
        parts.push(format!(
            "This is about line {}, which is not part of the diff.",
            finding.line
        ));
    }
    if let Some(also) = finding.also_at.as_ref().filter(|also| !also.is_empty()) {
        let named: Vec<String> = also.iter().take(6).map(|item| place(&item.file, item.line)).collect();
        parts.push(format!("Same at {}.", named.join(", ")));
    }
    if let Some(replacement) = &finding.replacement {
        parts.push(replacement_part(replacement, suggestion, finding.line, end));
    }
    let marker = comment_marker(key);
    parts.push(marker.clone());
    Some(PlannedComment {
        finding: index,
        marker,
        relocated: placed.relocated,
        suggestion,
        path: finding.file.clone(),
        line: if multi { end } else { placed.line },
        side: "RIGHT",
        start_line: multi.then_some(finding.line),
        start_side: multi.then_some("RIGHT"),
        body: parts.join("\n\n"),
    })
}

fn confirmed(finding: &EngineFinding) -> bool {
    finding.verification == "confirmed"
}

pub type FreshLines = OrderedMap<String, Vec<(i64, i64)>>;

/// Whether a finding (or another place of its root cause) is on lines that changed since the last review, or within
/// [`RELOCATE_WITHIN`] lines of them; always, when `fresh` is `None`.
pub fn is_fresh(finding: &EngineFinding, fresh: Option<&FreshLines>) -> bool {
    let Some(fresh) = fresh else { return true };
    let changed = |file: &str, line: i64| place_line(fresh.get(&file.to_string()).map(Vec::as_slice), line).is_some();
    changed(&finding.file, finding.line)
        || finding
            .also_at
            .iter()
            .flatten()
            .any(|place| changed(&place.file, place.line))
}

/// A finding at `block_at` or above blocks, unless a re-review found it on code the last review already read: a new
/// finding there moves the goalposts, so it blocks only when critical (boost-capital/aqua-parser#90 and #91 had 22
/// change requests, most for medium findings in lines no commit had touched since the review before).
fn blocks(finding: &EngineFinding, block_at: &str, fresh: Option<&FreshLines>) -> bool {
    at_or_above(finding.level(), block_at) && (finding.level() == "critical" || is_fresh(finding, fresh))
}

/// The verdict of a first review of an open pull request the reviewer did not author.
pub fn decide_verdict(result: &EngineResult, block_at: Option<&str>) -> Decision {
    decide_verdict_in(result, false, "open", block_at, None, None)
}

fn oversized(result: &EngineResult, max_pr_lines: Option<i64>) -> Option<String> {
    let limit = max_pr_lines.filter(|limit| *limit > 0)?;
    let changed = result.added + result.removed;
    (changed > limit).then(|| {
        format!(
            "{changed} changed lines across {} files, over the {limit} line limit; split this pull request",
            result.files
        )
    })
}

/// [`decide_verdict`] of a re-review: findings outside `fresh` block only when critical.
pub fn decide_verdict_in(
    result: &EngineResult,
    self_authored: bool,
    state: &str,
    block_at: Option<&str>,
    fresh: Option<&FreshLines>,
    max_pr_lines: Option<i64>,
) -> Decision {
    let block_at = block_at.unwrap_or(DEFAULT_BLOCK_AT);
    let blocking = result
        .findings
        .iter()
        .filter(|finding| confirmed(finding) && blocks(finding, block_at, fresh))
        .count();
    let late = result
        .findings
        .iter()
        .filter(|finding| confirmed(finding) && at_or_above(finding.level(), block_at))
        .count()
        - blocking;
    let still_open = result
        .earlier
        .iter()
        .filter(|item| {
            item.status == "still_present"
                && at_or_above(level_of(item.level.as_deref(), item.severity.as_deref()), block_at)
        })
        .count();
    let decision = |verdict, reason: String| Decision { verdict, reason };
    let plural = |count: usize| if count == 1 { "" } else { "s" };
    if self_authored {
        decision(Verdict::Comment, "this account opened the pull request".into())
    } else if state != "open" {
        decision(Verdict::Comment, format!("the pull request is {state}"))
    } else if let Some(reason) = oversized(result, max_pr_lines) {
        decision(Verdict::RequestChanges, reason)
    } else if blocking > 0 {
        decision(
            Verdict::RequestChanges,
            format!(
                "{blocking} confirmed finding{} at {block_at} or above",
                plural(blocking)
            ),
        )
    } else if still_open > 0 {
        decision(
            Verdict::RequestChanges,
            format!(
                "{still_open} finding{} from an earlier review still present",
                plural(still_open)
            ),
        )
    } else if !result.complete || !result.incomplete.is_empty() {
        decision(Verdict::Comment, "coverage was incomplete".into())
    } else if late > 0 {
        decision(
            Verdict::Comment,
            "nothing that changed since the last review blocks the merge".into(),
        )
    } else {
        decision(Verdict::Approve, format!("no confirmed finding at {block_at} or above"))
    }
}

/// Confirmed findings, the ones to post first: those that are serious (critical, high) or proven beyond the diff,
/// then the rest; within each by level, then by evidence strength. Indices into `result.findings`.
pub fn rank_findings(result: &EngineResult) -> Vec<usize> {
    let strength = |finding: &EngineFinding| {
        let name = finding.strength.as_deref().unwrap_or("diff");
        STRENGTHS
            .iter()
            .position(|item| *item == name)
            .map_or(-1, |position| position as i64)
    };
    let tier = |finding: &EngineFinding| {
        let level = finding.level();
        i32::from(
            !(level != "nit"
                && (at_or_above(level, "high") || finding.strength.as_deref().unwrap_or("diff") != "diff")),
        )
    };
    let mut ranked: Vec<usize> = (0..result.findings.len())
        .filter(|index| confirmed(&result.findings[*index]))
        .collect();
    ranked.sort_by_key(|index| {
        let finding = &result.findings[*index];
        (tier(finding), rank(finding.level()), strength(finding), *index)
    });
    ranked
}

fn counted(indices: &[usize], result: &EngineResult) -> String {
    LEVELS
        .iter()
        .filter_map(|level| {
            let count = indices
                .iter()
                .filter(|index| result.findings[**index].level() == *level)
                .count();
            (count > 0).then(|| format!("{count} {level}"))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map_or_else(Default::default, |first| format!("{}{}", first.to_uppercase(), chars.as_str()))
}

fn place_finding_comment(result: &EngineResult, index: usize, short_sha: &str) -> Option<PlannedComment> {
    let finding = &result.findings[index];
    let key = format!("{short_sha}-{}", index + 1);
    let ranges = |file: &str| result.diff_lines.get(&file.to_string()).map(Vec::as_slice);
    if let Some(comment) = plan_comment(finding, index, ranges(&finding.file), &key) {
        return Some(comment);
    }
    let also = finding.also_at.as_deref().unwrap_or(&[]);
    for (position, other) in also.iter().enumerate() {
        let mut also_at = vec![Place {
            file: finding.file.clone(),
            line: finding.line,
        }];
        also_at.extend(
            also.iter()
                .enumerate()
                .filter(|(i, _)| *i != position)
                .map(|(_, item)| item.clone()),
        );
        let moved = EngineFinding {
            file: other.file.clone(),
            line: other.line,
            end_line: None,
            replacement: None,
            also_at: Some(also_at),
            ..finding.clone()
        };
        if let Some(comment) = plan_comment(&moved, index, ranges(&other.file), &key) {
            return Some(comment);
        }
    }
    None
}

fn partition_findings(
    result: &EngineResult,
    ranked: &[usize],
    verdict: Verdict,
    block_at: &str,
    max_comments: usize,
    fresh: Option<&FreshLines>,
    short_sha: &str,
) -> (Vec<PlannedComment>, Vec<usize>, Vec<usize>) {
    let mut comments: Vec<PlannedComment> = Vec::new();
    let mut in_summary = Vec::new();
    let mut over_cap = Vec::new();
    for &index in ranked {
        let finding = &result.findings[index];
        let level = finding.level();
        if verdict == Verdict::RequestChanges && level == "nit" {
            over_cap.push(index);
            continue;
        }
        let blocking = blocks(finding, block_at, fresh);
        match place_finding_comment(result, index, short_sha) {
            Some(comment) if comments.len() < max_comments => comments.push(comment),
            ref other if blocking || (other.is_none() && level != "nit") => in_summary.push(index),
            _ => over_cap.push(index),
        }
    }
    (comments, in_summary, over_cap)
}

fn header_section(
    result: &EngineResult,
    options: &PlanOptions,
    verdict: Verdict,
    reason: &str,
    blockers: usize,
    short_sha: &str,
    promotion: Option<&PromotionNote>,
) -> String {
    let since = options.since_sha.as_deref().map(|sha| jsrt::utf16::head(sha, 7));
    let scope = format!(
        "{} file{}, +{} / -{}",
        result.files,
        if result.files == 1 { "" } else { "s" },
        result.added,
        result.removed
    );
    let rev_span = match since {
        None => format!("`{short_sha}`"),
        Some(sha) => format!("`{sha}`..`{short_sha}`"),
    };
    let mut header_lines = vec![format!("**{}** — {rev_span} ({scope})", verdict.title())];
    if let Some(note) = promotion {
        header_lines.push(promotion_lead(note));
    }
    if blockers > 0 && verdict == Verdict::RequestChanges {
        header_lines.push(format!(
            "{blockers} blocking finding{} to resolve before merge.",
            if blockers == 1 { "" } else { "s" }
        ));
    } else {
        header_lines.push(format!("{}.", capitalized(reason)));
    }
    header_lines.join("\n")
}

fn format_finding_bullet(num: usize, finding: &EngineFinding, tag: &str) -> String {
    format!(
        "{num}. **[{}]** {}{} — {}",
        capitalized(finding.level()),
        where_(finding),
        tag,
        sentence(&finding.claim)
    )
}

fn push_unique_findings(
    out: &mut Vec<String>,
    seen: &mut Vec<usize>,
    indices: impl Iterator<Item = usize>,
    result: &EngineResult,
    tag_of: impl Fn(usize) -> &'static str,
) {
    for index in indices {
        if seen.contains(&index) || out.len() >= MAX_FINDINGS_LISTED {
            continue;
        }
        out.push(format_finding_bullet(
            out.len() + 1,
            &result.findings[index],
            tag_of(index),
        ));
        seen.push(index);
    }
}

fn findings_section(
    result: &EngineResult,
    blockers: &[usize],
    comments: &[PlannedComment],
    in_summary: &[usize],
) -> Option<String> {
    let inline: Vec<usize> = comments.iter().map(|comment| comment.finding).collect();
    let mut listed: Vec<String> = Vec::new();
    let mut seen: Vec<usize> = Vec::new();
    push_unique_findings(&mut listed, &mut seen, blockers.iter().copied(), result, |i| {
        if inline.contains(&i) { " (inline)" } else { "" }
    });
    push_unique_findings(&mut listed, &mut seen, inline.iter().copied(), result, |_| " (inline)");
    push_unique_findings(
        &mut listed,
        &mut seen,
        in_summary.iter().copied(),
        result,
        |_| " (outside diff)",
    );
    for finding in &result.preexisting {
        if listed.len() >= MAX_FINDINGS_LISTED {
            break;
        }
        listed.push(format_finding_bullet(listed.len() + 1, finding, " (pre-existing)"));
    }
    if listed.is_empty() {
        return None;
    }
    let total_pool = blockers.len()
        + comments.iter().filter(|c| !blockers.contains(&c.finding)).count()
        + in_summary.iter().filter(|i| !blockers.contains(i)).count()
        + result.preexisting.len();
    let mut block = vec!["## Findings".to_string()];
    block.extend(listed);
    if total_pool > MAX_FINDINGS_LISTED {
        block.push(format!(
            "- *…and {} more finding(s).*",
            total_pool - MAX_FINDINGS_LISTED
        ));
    }
    Some(block.join("\n"))
}

fn earlier_section(result: &EngineResult) -> Option<String> {
    if result.earlier.is_empty() {
        return None;
    }
    let mut prev = vec!["## Previous findings".to_string()];
    for item in result.earlier.iter().take(MAX_BLOCKING_LISTED) {
        let status_label = match item.status.as_str() {
            "fixed" => "fixed",
            "still_present" => "still present",
            "not_applicable" => "not applicable",
            _ => "not re-checked",
        };
        let detail = if item.status == "still_present" && !item.evidence.is_empty() {
            format!(" — {} ({})", sentence(&item.claim), sentence(&item.evidence))
        } else if !item.claim.is_empty() {
            format!(" — {}", sentence(&item.claim))
        } else {
            String::new()
        };
        prev.push(format!(
            "- {} **[{status_label}]**{detail}",
            place(&item.file, item.line)
        ));
    }
    if result.earlier.len() > MAX_BLOCKING_LISTED {
        prev.push(format!(
            "- *…and {} more from earlier reviews.*",
            result.earlier.len() - MAX_BLOCKING_LISTED
        ));
    }
    Some(prev.join("\n"))
}

fn assurance_section(result: &EngineResult) -> Option<String> {
    let assurance: Vec<String> = result
        .assurance
        .iter()
        .flatten()
        .take(4)
        .map(|item| jsrt::string::flatten(item))
        .collect();
    if assurance.is_empty() {
        return None;
    }
    let mut checked = vec!["## Checked".to_string()];
    for item in &assurance {
        checked.push(format!("- {item}"));
    }
    Some(checked.join("\n"))
}

fn also_raised_note(result: &EngineResult) -> Option<String> {
    let raised = result.also_raised.len();
    if raised == 0 {
        return None;
    }
    let mut by: Vec<&str> = Vec::new();
    for name in result.also_raised.iter().flat_map(|item| &item.by) {
        if !by.contains(&name.as_str()) {
            by.push(name);
        }
    }
    let by: Vec<String> = by.iter().take(4).map(|name| format!("@{name}")).collect();
    Some(format!(
        "{raised} finding{} already raised by {} and {} not repeated.",
        if raised == 1 { " was" } else { "s were" },
        by.join(", "),
        if raised == 1 { "is" } else { "are" }
    ))
}

fn notes_section(result: &EngineResult, late: usize, over_cap: &[usize], block_at: &str) -> Option<String> {
    let mut notes = Vec::new();
    if late > 0 {
        let (plural, verb, pronoun) = if late == 1 {
            ("", "is", "it does")
        } else {
            ("s", "are", "they do")
        };
        notes.push(format!(
            "{late} finding{plural} at {block_at} or above {verb} on unchanged lines, \
             so {pronoun} not block."
        ));
    }
    if !over_cap.is_empty() {
        notes.push(format!(
            "Not posted: {} lower-ranked finding{} ({}).",
            over_cap.len(),
            if over_cap.len() == 1 { "" } else { "s" },
            counted(over_cap, result)
        ));
    }
    let lowered = result
        .findings
        .iter()
        .filter(|finding| non_empty(&finding.lesson).is_some())
        .count();
    if lowered > 0 {
        notes.push(format!(
            "{lowered} finding{} notes because this repository rarely accepted their kind.",
            if lowered == 1 { " is" } else { "s are" }
        ));
    }
    notes.extend(also_raised_note(result));
    (!notes.is_empty()).then(|| notes.join(" "))
}

fn not_checked_section(result: &EngineResult) -> Option<String> {
    let mut gaps: Vec<&String> = result.incomplete.iter().collect();
    for item in &result.not_checked {
        let is_accounting = PIPELINE_ACCOUNTING.iter().any(|lead| item.starts_with(lead));
        if !result.incomplete.contains(item) && !is_accounting {
            gaps.push(item);
        }
    }
    if gaps.is_empty() {
        return None;
    }
    let listed: Vec<String> = gaps
        .iter()
        .take(MAX_NOT_CHECKED)
        .map(|gap| {
            let gap = jsrt::string::flatten(gap);
            gap.strip_suffix('.').map(str::to_string).unwrap_or(gap)
        })
        .collect();
    let more = if gaps.len() > MAX_NOT_CHECKED {
        format!("; and {} more", gaps.len() - MAX_NOT_CHECKED)
    } else {
        String::new()
    };
    Some(format!("Not checked: {}{more}.", listed.join("; ")))
}

fn join_body_sections(sections: Vec<String>, signature: bool) -> String {
    let mut lines: Vec<String> = Vec::new();
    for (index, section) in sections.into_iter().enumerate() {
        if index > 0 {
            lines.push(String::new());
        }
        lines.extend(section.lines().map(str::to_string));
    }
    let tail: Vec<String> = if signature {
        vec![String::new(), SIGNATURE.into()]
    } else {
        Vec::new()
    };
    lines.truncate(MAX_BODY_LINES - tail.len());
    lines.extend(tail);
    lines.join("\n")
}

pub fn plan_review(result: &EngineResult, options: &PlanOptions) -> ReviewPlan {
    let block_at = options.block_at.as_deref().unwrap_or(DEFAULT_BLOCK_AT);
    let max_comments = options.max_comments.unwrap_or(DEFAULT_MAX_COMMENTS).max(0) as usize;
    let fresh = options.fresh_lines.as_ref();
    let Decision {
        verdict: raw_verdict,
        reason,
    } = decide_verdict_in(
        result,
        options.self_authored,
        &options.state,
        options.block_at.as_deref(),
        fresh,
        options.max_pr_lines,
    );
    let verdict = if options.never_request_changes && raw_verdict == Verdict::RequestChanges {
        Verdict::Comment
    } else {
        raw_verdict
    };
    let short_sha = jsrt::utf16::head(&options.head_sha, 7);
    let ranked = rank_findings(result);
    let (comments, in_summary, over_cap) =
        partition_findings(result, &ranked, verdict, block_at, max_comments, fresh, short_sha);
    let blockers: Vec<usize> = ranked
        .iter()
        .copied()
        .filter(|index| blocks(&result.findings[*index], block_at, fresh))
        .collect();
    let late = ranked
        .iter()
        .filter(|index| {
            let finding = &result.findings[**index];
            at_or_above(finding.level(), block_at) && !blocks(finding, block_at, fresh)
        })
        .count();
    let promotion = options.promotion.as_ref().filter(|note| !note.sources.is_empty());

    let mut sections = vec![header_section(
        result,
        options,
        verdict,
        &reason,
        blockers.len(),
        short_sha,
        promotion,
    )];
    sections.extend(findings_section(result, &blockers, &comments, &in_summary));
    sections.extend(earlier_section(result));
    sections.extend(assurance_section(result));
    sections.extend(notes_section(result, late, &over_cap, block_at));
    sections.extend(promotion.and_then(promotion_missing));
    sections.extend(not_checked_section(result));
    ReviewPlan {
        verdict,
        event: verdict.event(),
        body: join_body_sections(sections, options.signature),
        comments,
        in_summary,
        over_cap,
    }
}

/// The plan with every inline comment named in the body instead (when GitHub rejects the inline comments).
pub fn without_inline(plan: &ReviewPlan, result: &EngineResult) -> ReviewPlan {
    if plan.comments.is_empty() {
        return plan.clone();
    }
    let named: Vec<String> = plan
        .comments
        .iter()
        .map(|comment| {
            let finding = &result.findings[comment.finding];
            format!("{} {}", where_(finding), comment_text(finding))
        })
        .collect();
    let extra = format!("These could not be attached to the diff: {}", named.join(" "));
    let lines: Vec<&str> = plan.body.split('\n').collect();
    let signed = lines.last() == Some(&SIGNATURE);
    let head = if signed {
        &lines[..lines.len().saturating_sub(2)]
    } else {
        &lines[..]
    };
    let mut body: Vec<&str> = head.to_vec();
    body.extend(["", &extra]);
    if signed {
        body.extend(["", SIGNATURE]);
    }
    let mut in_summary = plan.in_summary.clone();
    in_summary.extend(plan.comments.iter().map(|comment| comment.finding));
    ReviewPlan {
        body: body.join("\n"),
        comments: Vec::new(),
        in_summary,
        ..plan.clone()
    }
}

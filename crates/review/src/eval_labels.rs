//! Head-pinned, blinded scoring of recorded reviews against adjudicated labels (`ultron autoreview eval --labels`).
//! Nothing here reviews or calls a model: it re-reads review records (`<agent dir>/autoreview/reviews/*.json`, one
//! engine result at one head each) and a labels file a person wrote.
//!
//! - **Head-pinned**: each case names the head commit; a record of another head is refused. With a repository,
//!   every defect's fixing commit must descend from the head, so a defect is a fact learnt later, not one the
//!   reviewed code already showed fixed.
//! - **Blinded**: [`packet`] gives the adjudicator each finding's claim, place and fix only, under an id derived from
//!   the head and the claim, in id order: no level, verification, confidence, source, reasoning, rank or posting.
//! - **Discovery and posting apart**: discovery is every finding the engine returned (confirmed or not); posting is
//!   what the record says went out on the pull request. A defect counts as caught only when a finding about it was
//!   labelled right on both its trigger and its consequence; one right on only one is `partial`, not a catch.
//! - Findings outside the defect list are `novel` (a real problem the labels did not hold) or `unsupported`; the
//!   suggested fix is judged on its own (`correct`, `partial`, `wrong`), never folded into the finding's verdict.

use std::collections::{BTreeMap, HashSet};

use ultron_json::{JsonEncode, JsonMap, JsonNumber, JsonValue, impl_json_struct};

use crate::plan::{EngineFinding, EngineResult};
use crate::runner::{Env, RunOptions, Runner, argv};
use crate::state::claim_hash;

#[derive(Debug, Clone)]
pub struct Labels {
    pub cases: Vec<LabelCase>,
}

impl_json_struct!(Labels {
    required cases: "cases",
});

#[derive(Debug, Clone)]
pub struct LabelCase {
    /// The full head commit the review read.
    pub head: String,
    /// The review record's path, relative to the labels file.
    pub record: String,
    pub defects: Vec<Defect>,
    /// Verdicts by blinded finding id ([`packet`]).
    pub findings: BTreeMap<String, FindingLabel>,
}

impl_json_struct!(LabelCase {
    required head: "head",
    required record: "record",
    default defects: "defects" = Vec::new(),
    default findings: "findings" = BTreeMap::new(),
});

/// A defect the head carried, as a later fix shows it.
#[derive(Debug, Clone)]
pub struct Defect {
    pub id: String,
    pub trigger: String,
    pub consequence: String,
    /// The commit that fixed it.
    pub fixed_by: String,
}

impl_json_struct!(Defect {
    required id: "id",
    required trigger: "trigger",
    required consequence: "consequence",
    required fixed_by: "fixedBy",
});

#[derive(Debug, Clone)]
pub struct FindingLabel {
    /// `defect` (it is about one of the case's defects), `novel` (a real problem the defects do not hold) or
    /// `unsupported`.
    pub verdict: String,
    /// `defect`: which one, and whether the finding names its trigger and its consequence.
    pub defect: Option<String>,
    pub trigger: bool,
    pub consequence: bool,
    /// `correct`, `partial` or `wrong`; absent when the finding offered no fix or it was not judged.
    pub fix: Option<String>,
}

impl_json_struct!(FindingLabel {
    required verdict: "verdict",
    optional defect: "defect",
    default trigger: "trigger" = false,
    default consequence: "consequence" = false,
    optional fix: "fix",
});

const VERDICTS: [&str; 3] = ["defect", "novel", "unsupported"];
const FIXES: [&str; 3] = ["correct", "partial", "wrong"];

/// One recorded review at its head: the engine result and the claim hashes that were posted.
pub struct Recorded {
    pub sha: String,
    pub result: EngineResult,
    pub posted: HashSet<String>,
}

/// A review record (`reviews/*.json`): `sha`, `result` and `posted[].claimHash`.
pub fn parse_record(record: &JsonValue) -> Result<Recorded, String> {
    let sha = record
        .get("sha")
        .and_then(JsonValue::as_str)
        .ok_or("the record names no head (sha)")?
        .to_string();
    let result = EngineResult::parse(record.get("result").unwrap_or(&JsonValue::Null))?;
    let posted = record
        .get("posted")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("claimHash").and_then(JsonValue::as_str).map(str::to_string))
        .collect();
    Ok(Recorded { sha, result, posted })
}

/// The blinded id of each finding, in the result's order: the head and the claim hashed, a suffix on a repeat.
pub fn blind_ids(head: &str, findings: &[EngineFinding]) -> Vec<String> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    findings
        .iter()
        .map(|finding| {
            let base = claim_hash(&format!("{head}\n{}:{}\n{}", finding.file, finding.line, finding.claim));
            let count = seen.entry(base.clone()).or_insert(0);
            *count += 1;
            if *count == 1 { base } else { format!("{base}-{count}") }
        })
        .collect()
}

/// What the adjudicator sees of one case: its head and each finding's place, claim and fix, in blinded-id order.
pub fn packet(recorded: &Recorded) -> JsonValue {
    let ids = blind_ids(&recorded.sha, &recorded.result.findings);
    let mut items: Vec<(String, JsonValue)> = ids
        .into_iter()
        .zip(&recorded.result.findings)
        .map(|(id, finding)| {
            let fix = finding.replacement.clone().or_else(|| finding.suggested_fix.clone());
            let mut item = JsonMap::new();
            item.insert("id".into(), id.to_json());
            item.insert("file".into(), finding.file.to_json());
            item.insert("line".into(), finding.line.to_json());
            item.insert("endLine".into(), finding.end_line.to_json());
            item.insert("claim".into(), finding.claim.to_json());
            item.insert("fix".into(), fix.to_json());
            (id, JsonValue::Object(item))
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = JsonMap::new();
    out.insert("head".into(), recorded.sha.to_json());
    out.insert(
        "findings".into(),
        JsonValue::Array(items.into_iter().map(|(_, item)| item).collect()),
    );
    JsonValue::Object(out)
}

/// The labels' own mistakes: an unknown verdict or fix, a match with no known defect, a label for no finding.
fn check_case(case: &LabelCase, ids: &[String]) -> Vec<String> {
    let defects: HashSet<&str> = case.defects.iter().map(|d| d.id.as_str()).collect();
    let known: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let mut problems = Vec::new();
    for (id, label) in &case.findings {
        if !known.contains(id.as_str()) {
            problems.push(format!("{id}: no finding of head {} has this id", case.head));
        }
        if !VERDICTS.contains(&label.verdict.as_str()) {
            problems.push(format!(
                "{id}: verdict {} is not one of {}",
                label.verdict,
                VERDICTS.join(", ")
            ));
        }
        if (label.verdict == "defect") != label.defect.as_deref().is_some_and(|d| defects.contains(d)) {
            problems.push(format!(
                "{id}: only a defect verdict names a defect, and it must be one of the case's"
            ));
        }
        if let Some(fix) = &label.fix
            && !FIXES.contains(&fix.as_str())
        {
            problems.push(format!("{id}: fix {fix} is not one of {}", FIXES.join(", ")));
        }
    }
    problems
}

/// The pin: the record's head is the case's head, and with a repository each fix descends from it.
pub fn check_pin(case: &LabelCase, recorded: &Recorded, repo: Option<(&dyn Runner, &str)>) -> Vec<String> {
    let mut problems = Vec::new();
    if recorded.sha != case.head {
        problems.push(format!("the record is of head {}, not {}", recorded.sha, case.head));
    }
    let Some((runner, repo)) = repo else {
        return problems;
    };
    let mut env = Env::new();
    env.insert("GIT_OPTIONAL_LOCKS".into(), "0".into());
    env.insert("GIT_NO_LAZY_FETCH".into(), "1".into());
    let options = RunOptions {
        env,
        timeout_ms: Some(60_000),
        ..RunOptions::default()
    };
    let ancestor = |older: &str, newer: &str| {
        let parts = ["git", "-C", repo, "merge-base", "--is-ancestor", older, newer];
        runner.run(&argv(&parts), &options).code == 0
    };
    for defect in &case.defects {
        if !ancestor(&case.head, &defect.fixed_by) || ancestor(&defect.fixed_by, &case.head) {
            problems.push(format!(
                "{}: fix {} does not come after head {}",
                defect.id, defect.fixed_by, case.head
            ));
        }
    }
    problems
}

#[derive(Default)]
struct Tally {
    findings: usize,
    labelled: usize,
    matched: usize,
    partial: usize,
    novel: usize,
    unsupported: usize,
    caught: HashSet<String>,
}

impl Tally {
    fn add(&mut self, case: usize, label: Option<&FindingLabel>) {
        self.findings += 1;
        let Some(label) = label else { return };
        self.labelled += 1;
        match label.verdict.as_str() {
            "defect" if label.trigger && label.consequence => {
                self.matched += 1;
                self.caught
                    .insert(format!("{case}/{}", label.defect.clone().unwrap_or_default()));
            }
            "defect" => self.partial += 1,
            "novel" => self.novel += 1,
            _ => self.unsupported += 1,
        }
    }

    fn json(&self, defects: usize) -> JsonValue {
        let valid = self.matched + self.novel;
        let mut map = JsonMap::new();
        map.insert("findings".into(), self.findings.to_json());
        map.insert("labelled".into(), self.labelled.to_json());
        map.insert("matched".into(), self.matched.to_json());
        map.insert("partial".into(), self.partial.to_json());
        map.insert("novel".into(), self.novel.to_json());
        map.insert("unsupported".into(), self.unsupported.to_json());
        map.insert("defectsCaught".into(), self.caught.len().to_json());
        map.insert("defects".into(), defects.to_json());
        map.insert("recall".into(), share(self.caught.len(), defects));
        map.insert("validShare".into(), share(valid, self.labelled));
        JsonValue::Object(map)
    }
}

fn share(part: usize, whole: usize) -> JsonValue {
    if whole == 0 {
        JsonValue::Null
    } else {
        let rounded = ((part as f64 / whole as f64) * 1000.0).round() / 1000.0;
        JsonNumber::from_f64(rounded).map_or(JsonValue::Null, JsonValue::Number)
    }
}

/// Scores every case: discovery (every finding) and posting (the posted ones) apart, fixes on their own.
/// `cases` pairs each labelled case with its record; any problem with the pin or the labels is an error.
pub fn score(cases: &[(LabelCase, Recorded)], repo: Option<(&dyn Runner, &str)>) -> Result<JsonValue, Vec<String>> {
    let mut problems = Vec::new();
    let (mut discovery, mut posting) = (Tally::default(), Tally::default());
    let mut fixes: BTreeMap<&str, usize> = BTreeMap::new();
    let mut defects = 0;
    let mut rows = Vec::new();
    for (index, (case, recorded)) in cases.iter().enumerate() {
        let ids = blind_ids(&recorded.sha, &recorded.result.findings);
        let mut case_problems = check_pin(case, recorded, repo);
        case_problems.extend(check_case(case, &ids));
        problems.extend(
            case_problems
                .into_iter()
                .map(|problem| format!("{}: {problem}", case.record)),
        );
        defects += case.defects.len();
        let (mut found, mut sent) = (Tally::default(), Tally::default());
        for (id, finding) in ids.iter().zip(&recorded.result.findings) {
            let label = case.findings.get(id);
            discovery.add(index, label);
            found.add(index, label);
            if recorded.posted.contains(&claim_hash(&finding.claim)) {
                posting.add(index, label);
                sent.add(index, label);
            }
            if let Some(fix) = label.and_then(|label| label.fix.as_deref()) {
                *fixes.entry(fix).or_default() += 1;
            }
        }
        let mut row = JsonMap::new();
        row.insert("head".into(), case.head.to_json());
        row.insert("record".into(), case.record.to_json());
        row.insert("discovery".into(), found.json(case.defects.len()));
        row.insert("posting".into(), sent.json(case.defects.len()));
        rows.push(JsonValue::Object(row));
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    let mut fixes_map = JsonMap::new();
    fixes_map.insert("correct".into(), fixes.get("correct").copied().unwrap_or(0).to_json());
    fixes_map.insert("partial".into(), fixes.get("partial").copied().unwrap_or(0).to_json());
    fixes_map.insert("wrong".into(), fixes.get("wrong").copied().unwrap_or(0).to_json());

    let mut out = JsonMap::new();
    out.insert("cases".into(), JsonValue::Array(rows));
    out.insert("discovery".into(), discovery.json(defects));
    out.insert("posting".into(), posting.json(defects));
    out.insert("fixes".into(), JsonValue::Object(fixes_map));
    Ok(JsonValue::Object(out))
}

pub fn summary_lines(scored: &JsonValue) -> Vec<String> {
    let line = |name: &str, part: Option<&JsonValue>| {
        let n = |key: &str| part.and_then(|p| p.get(key)).and_then(JsonValue::as_u64).unwrap_or(0);
        format!(
            "{name}: {} of {} defects caught; of {} findings ({} labelled), {} match, {} partial, {} novel, {} unsupported.",
            n("defectsCaught"),
            n("defects"),
            n("findings"),
            n("labelled"),
            n("matched"),
            n("partial"),
            n("novel"),
            n("unsupported")
        )
    };
    let fixes = scored.get("fixes");
    let fix_count = |key: &str| fixes.and_then(|f| f.get(key)).and_then(JsonValue::as_u64).unwrap_or(0);
    vec![
        format!(
            "{} case(s), head-pinned.",
            scored.get("cases").and_then(JsonValue::as_array).map_or(0, Vec::len)
        ),
        line("Discovery (every finding)", scored.get("discovery")),
        line("Posting (posted findings)", scored.get("posting")),
        format!(
            "Fixes judged: {} correct, {} partial, {} wrong.",
            fix_count("correct"),
            fix_count("partial"),
            fix_count("wrong")
        ),
    ]
}

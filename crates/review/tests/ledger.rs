//! Replays crates/review/fixtures/ledger.json, recorded from autoreview/lessons.ts (fixtures/generate.mjs).

use review::ledger::{
    AGREED_IN_REPLY, Fate, FateInput, FateKind, MERGED_OPEN, PostedFinding, ThreadState, fates_of, lessons_for,
    merge_fates, without_unposted_merges,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/ledger.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("fixture json")
}

fn from<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).expect("fixture shape")
}

#[test]
fn review_ledger_fates_of_matches_typescript() {
    for case in fixture()["fates"].as_array().expect("fates") {
        let input = &case["input"];
        let pairs = |key: &str| input[key].as_array().cloned().unwrap_or_default();
        let fate_input = FateInput {
            pull: from(&input["pull"]),
            now: from(&input["now"]),
            findings: from::<Vec<PostedFinding>>(&input["findings"]),
            statuses: pairs("statuses")
                .iter()
                .map(|pair| (from(&pair[0]), from(&pair[1])))
                .collect(),
            threads: pairs("threads")
                .iter()
                .map(|pair| (from(&pair[0]), from::<ThreadState>(&pair[1])))
                .collect(),
            resolved_by_us: pairs("resolvedByUs").iter().map(from).collect(),
            merged: input["merged"].as_bool().unwrap_or(false),
        };
        assert_eq!(
            serde_json::to_value(fates_of(&fate_input)).expect("json"),
            case["fates"],
            "{}",
            input["pull"]
        );
    }
}

#[test]
fn review_ledger_lessons_and_merge_match_typescript() {
    let fx = fixture();
    for case in fx["lessons"].as_array().expect("lessons") {
        let ledger: Vec<Fate> = from(&case["ledger"]);
        let lessons = lessons_for(&ledger, case["now"].as_str().expect("now"));
        assert_eq!(
            serde_json::to_value(lessons).expect("json"),
            case["lessons"],
            "{}",
            case["now"]
        );
    }
    for case in fx["merges"].as_array().expect("merges") {
        let merged = merge_fates(&from::<Vec<Fate>>(&case["ledger"]), &from::<Vec<Fate>>(&case["fates"]));
        assert_eq!(serde_json::to_value(merged).expect("json"), case["merged"]);
    }
}

#[test]
fn review_ledger_reads_fate_times_like_date_parse() {
    // `lessons_for` windows fates with `Date.parse`. Node 26.12.1 (TZ=UTC): `Date.parse("2026-10-01T12:00:00+0200")`
    // is 1790848800000 (a `±HHmm` offset), `Date.parse("2026-10-01 12:00Z")` is 1790856000000 (a space for the `T`),
    // `Date.parse("2026-10-10t00:00z")` is 1791590400000, and `Date.parse("2026-10-01T24:30:00Z")`,
    // `Date.parse("2026-10-01T12:00:00+25:00")` and `Date.parse("2026-10-10T24:30:00Z")` are NaN.
    let fate = |id: &str, at: &str| Fate {
        id: id.into(),
        pull: "github.com/o/r#1".into(),
        file: "a.rs".into(),
        line: 1,
        category: "bug".into(),
        kind: "fast".into(),
        level: "high".into(),
        claim: "claim".into(),
        fate: FateKind::Accepted,
        how: "thumbs".into(),
        at: at.into(),
    };
    let ledger = [
        fate("1", "2026-10-01T12:00:00+0200"),
        fate("2", "2026-10-01 12:00Z"),
        fate("3", "2026-10-01T12:00:00.000Z"),
        fate("4", "2026-10-01"),
        fate("5", "2026-10-01T24:30:00Z"),
        fate("6", "2026-10-01T12:00:00+25:00"),
    ];
    // Four readable times: one short of a lesson's MIN_SAMPLES.
    assert!(lessons_for(&ledger, "2026-10-10T00:00:00.000Z").is_empty());
    let mut five = ledger.to_vec();
    five.push(fate("7", "2026-10-02T00:00:00Z"));
    let lessons = lessons_for(&five, "2026-10-10T00:00:00.000Z");
    assert_eq!(lessons.len(), 1);
    assert_eq!(lessons[0].accepted, 5);
    // An unparsable `now` (NaN) admits nothing; `now` itself may use any form Date.parse reads.
    assert!(lessons_for(&five, "2026-10-10T24:30:00Z").is_empty());
    assert_eq!(lessons_for(&five, "2026-10-10t00:00z").len(), 1);
}

/// fisher-ki-saas#2945: 199 findings listed only in the review body were recorded "merged with the finding open"
/// and lowered whole categories. Those fates leave the ledger; a fix of an unposted finding and every fate of a
/// posted one stay.
#[test]
fn review_ledger_forgets_merge_rejections_of_findings_nobody_saw() {
    let fate = |id: &str, kind: FateKind, how: &str| Fate {
        id: id.into(),
        pull: "github.com/o/r#1".into(),
        file: "f.ts".into(),
        line: 1,
        category: "correctness".into(),
        kind: "fast".into(),
        level: "low".into(),
        claim: "c".into(),
        fate: kind,
        how: how.into(),
        at: "2026-10-01T00:00:00.000Z".into(),
    };
    let ledger = vec![
        fate("a-1", FateKind::Rejected, MERGED_OPEN),
        fate("a-2", FateKind::Rejected, MERGED_OPEN),
        fate("a-3", FateKind::Accepted, "fixed in a later commit"),
    ];
    let unposted = [
        ("github.com/o/r#1".to_string(), "a-1".to_string()),
        ("github.com/o/r#1".into(), "a-3".into()),
    ]
    .into_iter()
    .collect();
    let kept: Vec<String> = without_unposted_merges(&ledger, &unposted)
        .into_iter()
        .map(|f| f.id)
        .collect();
    assert_eq!(kept, ["a-2", "a-3"]);
}

#[test]
fn review_ledger_a_waved_off_nit_is_not_rejected() {
    let finding = |id: &str, severity: &str, comment_id: i64| PostedFinding {
        id: id.into(),
        file: "a.py".into(),
        line: 1,
        claim: "c".into(),
        severity: severity.into(),
        category: Some("maintainability".into()),
        kind: Some("fast".into()),
        comment_id: Some(comment_id),
        status: "open".into(),
    };
    let thread = |id: &str| ThreadState {
        id: id.into(),
        resolved: true,
        ..ThreadState::default()
    };
    let input = FateInput {
        pull: "o/r#1".into(),
        now: "2026-10-29T00:00:00.000Z".into(),
        findings: vec![finding("a-1", "nit", 1), finding("a-2", "low", 2)],
        threads: [(1, thread("t1")), (2, thread("t2"))].into_iter().collect(),
        merged: true,
        ..FateInput::default()
    };
    let ids: Vec<String> = fates_of(&input).into_iter().map(|f| f.id).collect();
    assert_eq!(ids, ["a-2"]);
}

#[test]
fn resolved_thread_agreement_is_accepted() {
    let finding = |id: &str, comment_id: i64| PostedFinding {
        id: id.into(),
        file: "gandalf/mcp/store.py".into(),
        line: 82,
        claim: "c".into(),
        severity: "low".into(),
        category: Some("tests".into()),
        kind: Some("deep:tests".into()),
        comment_id: Some(comment_id),
        status: "open".into(),
    };
    let thread = |id: &str, resolved: bool, replies: &[&str]| ThreadState {
        id: id.into(),
        resolved,
        replies: replies.iter().map(|s| (*s).into()).collect(),
        ..ThreadState::default()
    };

    let input = FateInput {
        pull: "github.com/AtticAIInc/gandalf#696".into(),
        now: "2026-11-28T00:00:00.000Z".into(),
        findings: vec![
            finding("agreed-deferred", 1),
            finding("agreed-mention", 2),
            finding("pushback-preexisting", 3),
            finding("pushback-impossible", 4),
            finding("silent-resolve", 5),
            finding("open-pr-agreed", 6),
        ],
        threads: [
            (
                1,
                thread(
                    "t1",
                    true,
                    &["Agreed. A push now drops the three approvals, so it goes on the follow-up list."],
                ),
            ),
            (
                2,
                thread("t2", true, &["@alfredosdpiii Good catch — queued for follow-up."]),
            ),
            (
                3,
                thread(
                    "t3",
                    true,
                    &["Correct. The gap predates this PR: every log line does this."],
                ),
            ),
            (
                4,
                thread(
                    "t4",
                    true,
                    &["Thanks. Under a budget, the mixed case cannot happen today."],
                ),
            ),
            (5, thread("t5", true, &[])),
            (6, thread("t6", false, &["Agreed, will fix in the next commit."])),
        ]
        .into_iter()
        .collect(),
        merged: false,
        ..FateInput::default()
    };

    let by_id: std::collections::HashMap<String, (FateKind, String)> =
        fates_of(&input).into_iter().map(|f| (f.id, (f.fate, f.how))).collect();

    assert_eq!(
        by_id.get("agreed-deferred"),
        Some(&(FateKind::Accepted, AGREED_IN_REPLY.into()))
    );
    assert_eq!(
        by_id.get("agreed-mention"),
        Some(&(FateKind::Accepted, AGREED_IN_REPLY.into()))
    );
    assert_eq!(
        by_id.get("pushback-preexisting").map(|(k, _)| *k),
        Some(FateKind::Rejected)
    );
    assert_eq!(
        by_id.get("pushback-impossible").map(|(k, _)| *k),
        Some(FateKind::Rejected)
    );
    assert_eq!(by_id.get("silent-resolve").map(|(k, _)| *k), Some(FateKind::Rejected));
    assert!(!by_id.contains_key("open-pr-agreed"));
}

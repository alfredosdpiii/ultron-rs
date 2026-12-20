//! Replays crates/review/fixtures/ledger.json, recorded from autoreview/lessons.ts (fixtures/generate.mjs).

use crate::common::JsonIndexExt;
use review::ledger::{
    AGREED_IN_REPLY, Fate, FateInput, FateKind, MERGED_OPEN, PostedFinding, ThreadState, fates_of, lessons_for,
    merge_fates, without_unposted_merges,
};
use ultron_json::JsonValue as Value;

fn fixture() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/ledger.json");
    ultron_json::parse(&std::fs::read_to_string(path).expect("fixture")).expect("fixture json")
}

fn from<T: ultron_json::JsonDecode>(value: &Value) -> T {
    T::from_json(value).expect("fixture shape")
}

#[test]
fn review_ledger_fates_of_matches_typescript() {
    for case in fixture().k("fates").as_array().expect("fates") {
        let input = &case.k("input");
        let pairs = |key: &str| input.k(key).as_array().cloned().unwrap_or_default();
        let fate_input = FateInput {
            pull: from(&input.k("pull")),
            now: from(&input.k("now")),
            findings: from::<Vec<PostedFinding>>(&input.k("findings")),
            statuses: pairs("statuses")
                .iter()
                .map(|pair| (from(&pair.i(0)), from(&pair.i(1))))
                .collect(),
            threads: pairs("threads")
                .iter()
                .map(|pair| (from(&pair.i(0)), from::<ThreadState>(&pair.i(1))))
                .collect(),
            resolved_by_us: pairs("resolvedByUs").iter().map(from).collect(),
            merged: input.k("merged").as_bool().unwrap_or(false),
        };
        assert_eq!(
            crate::common::to_value(fates_of(&fate_input)).expect("json"),
            case.k("fates"),
            "{}",
            input.k("pull")
        );
    }
}

#[test]
fn review_ledger_lessons_and_merge_match_typescript() {
    let fx = fixture();
    for case in fx.k("lessons").as_array().expect("lessons") {
        let ledger: Vec<Fate> = from(&case.k("ledger"));
        let lessons = lessons_for(&ledger, case.k("now").as_str().expect("now"));
        assert_eq!(
            ultron_json::JsonEncode::to_json(&(lessons)),
            case.k("lessons"),
            "{}",
            case.k("now")
        );
    }
    for case in fx.k("merges").as_array().expect("merges") {
        let merged = merge_fates(&from::<Vec<Fate>>(&case.k("ledger")), &from::<Vec<Fate>>(&case.k("fates")));
        assert_eq!(ultron_json::JsonEncode::to_json(&(merged)), case.k("merged"));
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
    let cases = [
        (
            "agreed-deferred",
            true,
            &["Agreed. A push now drops the three approvals, so it goes on the follow-up list."][..],
            Some((FateKind::Accepted, AGREED_IN_REPLY)),
        ),
        (
            "agreed-mention",
            true,
            &["@alfredosdpiii Good catch — queued for follow-up."],
            Some((FateKind::Accepted, AGREED_IN_REPLY)),
        ),
        (
            "pushback-preexisting",
            true,
            &["Correct. The gap predates this PR: every log line does this."],
            Some((FateKind::Rejected, "the thread was resolved without a fix")),
        ),
        (
            "pushback-impossible",
            true,
            &["Thanks. Under a budget, the mixed case cannot happen today."],
            Some((FateKind::Rejected, "the thread was resolved without a fix")),
        ),
        (
            "silent-resolve",
            true,
            &[],
            Some((FateKind::Rejected, "the thread was resolved without a fix")),
        ),
        ("open-pr-agreed", false, &["Agreed, will fix in the next commit."], None),
    ];

    let findings = cases
        .iter()
        .enumerate()
        .map(|(idx, (id, _, _, _))| PostedFinding {
            id: (*id).into(),
            file: "gandalf/mcp/store.py".into(),
            line: 82,
            claim: "c".into(),
            severity: "low".into(),
            category: Some("tests".into()),
            kind: Some("deep:tests".into()),
            comment_id: Some(idx as i64 + 1),
            status: "open".into(),
        })
        .collect();

    let threads = cases
        .iter()
        .enumerate()
        .map(|(idx, (_, resolved, replies, _))| {
            let state = ThreadState {
                id: format!("t{}", idx + 1),
                resolved: *resolved,
                replies: replies.iter().map(|s| (*s).into()).collect(),
                ..ThreadState::default()
            };
            (idx as i64 + 1, state)
        })
        .collect();

    let input = FateInput {
        pull: "github.com/AtticAIInc/gandalf#696".into(),
        now: "2026-11-28T00:00:00.000Z".into(),
        findings,
        threads,
        ..FateInput::default()
    };

    let by_id: std::collections::HashMap<String, (FateKind, String)> =
        fates_of(&input).into_iter().map(|f| (f.id, (f.fate, f.how))).collect();

    for (id, _, _, expected) in cases {
        let actual = by_id.get(id).map(|(k, h)| (*k, h.as_str()));
        assert_eq!(actual, expected, "{id}");
    }
}

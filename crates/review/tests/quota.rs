//! A provider quota outage posts one COMMENT saying so, never a change request or a leaked credential hint.

use review::plan::{
    EngineFinding, EngineResult, PlanOptions, QUOTA_EXHAUSTED_BODY, Verdict, decide_verdict, is_quota_exhausted,
    plan_review,
};
use serde_json::json;

const LEAK: [&str; 3] = ["ANTHROPIC_API_KEY", "auth.json", "weekly limit"];
const QUOTA_GAPS: [&str; 9] = [
    "provider failed with status 429",
    "HTTP 429 from upstream",
    "You have hit your weekly limit (resets 9am Europe/Berlin). (To continue on API credits, set ANTHROPIC_API_KEY or auth.json)",
    "out of usage credits",
    "Usage limit reached",
    "credits are exhausted",
    "Rate limit hit",
    "Quota exceeded",
    "Too Many Requests",
];

fn options() -> PlanOptions {
    serde_json::from_value(json!({
        "selfAuthored": false, "state": "open", "headSha": "abcdef0123", "sinceSha": null,
        "signature": true, "blockAt": null, "maxComments": null,
    }))
    .expect("options")
}

fn finding(level: &str, verification: &str) -> EngineFinding {
    serde_json::from_value(json!({
        "file": "a.rs", "line": 3, "level": level, "claim": "claim", "verification": verification,
    }))
    .expect("finding")
}

fn exhausted(gap: &str) -> EngineResult {
    EngineResult {
        complete: false,
        incomplete: vec![gap.into()],
        ..EngineResult::default()
    }
}

fn assert_dead(result: &EngineResult) {
    let plan = plan_review(result, &options());
    assert_eq!(plan.verdict, Verdict::Comment, "{result:?}");
    assert_eq!(plan.event, Verdict::Comment.event());
    assert_eq!(plan.body, QUOTA_EXHAUSTED_BODY);
    assert!(plan.comments.is_empty() && plan.in_summary.is_empty() && plan.over_cap.is_empty());
    assert!(LEAK.iter().all(|hint| !plan.body.contains(hint)));
}

#[test]
fn quota_with_no_findings_is_a_bare_comment() {
    assert_eq!(QUOTA_EXHAUSTED_BODY, "ultron is dead");
    for gap in QUOTA_GAPS {
        assert_dead(&exhausted(gap));
    }
}

#[test]
fn quota_with_partial_findings_and_earlier_blocks_is_still_a_comment() {
    let mut result = exhausted(QUOTA_GAPS[2]);
    result.findings = vec![finding("critical", "confirmed"), finding("high", "uncertain")];
    result.earlier = vec![
        serde_json::from_value(json!({
            "file": "a.rs", "line": 1, "level": "high", "status": "still_present",
        }))
        .expect("earlier"),
    ];
    assert_dead(&result);
    assert_eq!(decide_verdict(&result, None).verdict, Verdict::Comment);
}

#[test]
fn non_quota_incomplete_coverage_still_requests_changes() {
    let result = exhausted("2 reviewer passes failed");
    assert!(!is_quota_exhausted(&result));
    assert_eq!(decide_verdict(&result, None).verdict, Verdict::RequestChanges);
    assert_eq!(plan_review(&result, &options()).verdict, Verdict::RequestChanges);
}

#[test]
fn complete_result_is_not_an_outage() {
    let result = EngineResult {
        complete: true,
        ..EngineResult::default()
    };
    assert!(!is_quota_exhausted(&result));
}

#[test]
fn not_checked_strips_the_local_credential_hint() {
    let result = exhausted("the verifier crashed (To continue on API credits, set ANTHROPIC_API_KEY or auth.json)");
    let plan = plan_review(&result, &options());
    assert!(plan.body.contains("Not checked: the verifier crashed"), "{}", plan.body);
    assert!(LEAK.iter().all(|hint| !plan.body.contains(hint)), "{}", plan.body);
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

#[test]
fn quota_exhausted_plans_never_block_comment_or_leak() {
    const LEVELS: [&str; 5] = ["critical", "high", "medium", "low", "nit"];
    let mut cases = 0;
    for seed in 0..64u64 {
        let mut rng = Rng(seed.wrapping_mul(0xA24B_AED4_963E_E407) ^ 0x1234_5678);
        for _ in 0..200 {
            let mut result = EngineResult {
                complete: rng.below(2) == 0,
                files: rng.below(50) as i64,
                added: rng.below(5000) as i64,
                removed: rng.below(5000) as i64,
                ..EngineResult::default()
            };
            for _ in 0..rng.below(4) {
                result.incomplete.push(format!("pass {} failed", rng.below(9)));
            }
            let at = rng.below(QUOTA_GAPS.len());
            let slot = rng.below(result.incomplete.len() + 1);
            result.incomplete.insert(slot, QUOTA_GAPS[at].to_uppercase());
            result.not_checked = vec!["see ANTHROPIC_API_KEY auth.json weekly limit".into()];
            for _ in 0..rng.below(8) {
                result
                    .findings
                    .push(finding(LEVELS[rng.below(5)], ["confirmed", "uncertain"][rng.below(2)]));
            }
            for _ in 0..rng.below(3) {
                let level = LEVELS[rng.below(5)];
                let status = ["still_present", "fixed", "unknown"][rng.below(3)];
                result.earlier.push(
                    serde_json::from_value(json!({
                        "file": "b.rs", "line": 2, "level": level, "status": status,
                    }))
                    .expect("earlier"),
                );
            }
            let mut opts = options();
            opts.max_pr_lines = Some(rng.below(100) as i64);
            opts.max_comments = Some(rng.below(10) as i64);
            let plan = plan_review(&result, &opts);
            assert_ne!(plan.verdict, Verdict::RequestChanges, "seed {seed}: {result:?}");
            assert!(plan.comments.is_empty(), "seed {seed}");
            assert!(
                LEAK.iter().all(|hint| !plan.body.contains(hint)),
                "seed {seed}: {}",
                plan.body
            );
            cases += 1;
        }
    }
    assert!(cases >= 10_000);
}

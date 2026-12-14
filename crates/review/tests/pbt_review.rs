//! Seeded property tests for review ledger fate classification (human-agreed resolved threads,
//! merge-fates deduplication/idempotence) and pull target parsing.

use std::collections::{HashMap, HashSet};

use review::github::{parse_pull_target, pull_key};
use review::ledger::{
    AGREED_IN_REPLY, FateInput, FateKind, PostedFinding, ThreadState, fates_of, lessons_for, merge_fates,
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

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
fn pbt_review_fates_ledger_and_unicode() {
    const AGREE_REPLIES: &[&str] = &[
        "Good catch, fixed!",
        "Thanks, fixing this now.",
        "Agreed, will fix.",
        "Fixed in next commit.",
    ];
    const DISMISS_REPLIES: &[&str] = &[
        "False positive, this is intentional.",
        "Working as intended.",
        "Not a bug here.",
    ];

    for seed in 0..150_u64 {
        let mut rng = Rng::new(seed);
        let mut findings = Vec::new();
        let mut threads = HashMap::new();
        let n = 1 + rng.below(8);

        for i in 0..n {
            let cid = 100 + i as i64;
            let agreed = rng.below(2) == 0;
            findings.push(PostedFinding {
                id: format!("f-{seed}-{i}"),
                file: format!("src/mod_{i}.rs"),
                line: 10 + i as i64,
                claim: format!("claim {i} \u{2028} line2 \u{2029} end"),
                severity: "medium".into(),
                category: Some("bug".into()),
                kind: Some("fast".into()),
                comment_id: Some(cid),
                status: "open".into(),
            });
            let reply = if agreed {
                AGREE_REPLIES[rng.below(AGREE_REPLIES.len())]
            } else {
                DISMISS_REPLIES[rng.below(DISMISS_REPLIES.len())]
            };
            threads.insert(
                cid,
                ThreadState {
                    id: format!("t-{i}"),
                    resolved: true,
                    thumbs_up: 0,
                    thumbs_down: 0,
                    replies: vec![reply.to_string()],
                },
            );
        }

        let input = FateInput {
            pull: format!("github.com/org/repo#{}", 1 + seed),
            now: "2026-12-10T00:00:00Z".into(),
            findings,
            statuses: HashMap::new(),
            threads,
            resolved_by_us: HashSet::new(),
            merged: rng.below(2) == 0,
        };
        let fates = fates_of(&input);
        for f in &fates {
            if f.how == AGREED_IN_REPLY {
                assert_eq!(f.fate, FateKind::Accepted, "seed {seed}: agreed reply not Accepted");
            }
            assert!(f.claim.contains('\u{2028}') && f.claim.contains('\u{2029}'));
        }

        // merge_fates is idempotent when merging the same fates twice.
        let merged_once = merge_fates(&[], &fates);
        let merged_twice = merge_fates(&merged_once, &fates);
        assert_eq!(merged_once, merged_twice, "seed {seed}: merge_fates not idempotent");

        let _ = lessons_for(&merged_once, "2026-12-10T00:00:00Z");

        let target = format!(
            "https://github.com/org{}/repo{}/pull/{}",
            rng.below(9),
            rng.below(9),
            1 + seed
        );
        let pr = parse_pull_target(&target, "github.com").expect("valid PR URL");
        assert!(pull_key(&pr).ends_with(&format!("#{}", 1 + seed)));
    }
}

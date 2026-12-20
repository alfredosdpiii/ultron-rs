//! Seeded stateful property tests for SessionManager tree/branching integrity and corrupt JSONL.

use std::collections::HashSet;

use session_file::{SessionManager, SystemEnv, parse_session_entries};
use ultron_json::JsonValue;

use crate::common::{TempDir, json_obj};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

fn user_msg(step: usize) -> JsonValue {
    json_obj([
        ("role", "user".into()),
        ("content", format!("prompt-{step}").into()),
        ("timestamp", (1_700_000_000_000_i64 + step as i64).into()),
    ])
}

fn assistant_msg(step: usize) -> JsonValue {
    let cost = json_obj([
        ("input", 0.0.into()),
        ("output", 0.0.into()),
        ("cacheRead", 0.0.into()),
        ("cacheWrite", 0.0.into()),
        ("total", 0.0.into()),
    ]);

    let usage = json_obj([
        ("input", 10.into()),
        ("output", 5.into()),
        ("cacheRead", 0.into()),
        ("cacheWrite", 0.into()),
        ("totalTokens", 15.into()),
        ("cost", cost),
    ]);

    let block = json_obj([
        ("type", "text".into()),
        ("text", format!("reply-{step}").into()),
    ]);

    json_obj([
        ("role", "assistant".into()),
        ("content", JsonValue::Array(vec![block])),
        ("api", "anthropic-messages".into()),
        ("provider", "anthropic".into()),
        ("model", "claude-sonnet-4-5".into()),
        ("usage", usage),
        ("stopReason", "stop".into()),
        ("timestamp", (1_700_000_000_000_i64 + step as i64).into()),
    ])
}

fn verify_tree_invariants(mgr: &SessionManager, seed: u64, step: usize) {
    let entries = mgr.entries();
    let mut ids = HashSet::new();

    for entry in &entries {
        if let Some(id) = entry.get("id").and_then(JsonValue::as_str) {
            assert!(
                ids.insert(id.to_string()),
                "seed {seed} step {step}: duplicate entry id {id}"
            );
        }
    }
    for entry in &entries {
        if let Some(parent) = entry.get("parentId").and_then(JsonValue::as_str) {
            assert!(
                ids.contains(parent),
                "seed {seed} step {step}: dangling parentId {parent}"
            );
        }
    }
    if let Some(leaf) = mgr.leaf_id().and_then(JsonValue::as_str) {
        assert!(
            ids.contains(leaf),
            "seed {seed} step {step}: leaf_id {leaf} not in entries"
        );
    }

    let mut seen = HashSet::new();
    for entry in mgr.branch_entries(None) {
        if let Some(id) = entry.get("id").and_then(JsonValue::as_str) {
            assert!(
                seen.insert(id.to_string()),
                "seed {seed} step {step}: cycle in branch_entries"
            );
        }
    }
    let _ = mgr.tree();
    let _ = mgr.build_session_context();
}

fn verify_corrupt_tail(mgr: &SessionManager, dir_str: &str, rng: &mut Rng, seed: u64) {
    let Some(file_path) = mgr.session_file().map(str::to_string) else {
        return;
    };
    let valid_content = std::fs::read_to_string(&file_path).unwrap();
    let valid_count = parse_session_entries(&valid_content).len();
    let corrupt_tails = [
        "\n{\"type\":\"message\",\"id\":\"trunc",
        "\nnot-json-at-all\n",
        "\n{\"incomplete\": [1, 2",
        "\n   \n",
    ];

    let tail = corrupt_tails[rng.below(corrupt_tails.len())];
    let combined = format!("{valid_content}{tail}");
    let parsed = parse_session_entries(&combined);
    assert!(
        parsed.len() >= valid_count,
        "seed {seed}: corrupt tail dropped valid entries ({} < {valid_count})",
        parsed.len()
    );

    std::fs::write(&file_path, &combined).unwrap();
    let reopened =
        SessionManager::open(Box::new(SystemEnv), &file_path, Some(dir_str), None).unwrap();
    verify_tree_invariants(&reopened, seed, 999);
}

fn apply_step(
    mgr: &mut SessionManager,
    known_ids: &mut Vec<String>,
    rng: &mut Rng,
    step: usize,
) {
    match rng.below(5) {
        0..=2 => {
            let msg = if step.is_multiple_of(2) {
                user_msg(step)
            } else {
                assistant_msg(step)
            };
            known_ids.push(mgr.append_message(msg).unwrap());
        }
        3 if !known_ids.is_empty() => {
            let target = known_ids[rng.below(known_ids.len())].clone();
            mgr.branch(&target).unwrap();
        }
        _ => {
            mgr.reset_leaf();
        }
    }
}

fn run_seed(seed: u64) {
    let mut rng = Rng::new(seed);
    let dir = TempDir::new("pbt");
    let dir_str = dir.path().to_string_lossy().into_owned();
    let mut mgr =
        SessionManager::create(Box::new(SystemEnv), "/work", Some(&dir_str), None).unwrap();
    let mut known_ids: Vec<String> = Vec::new();

    for step in 0..45 {
        apply_step(&mut mgr, &mut known_ids, &mut rng, step);
        verify_tree_invariants(&mgr, seed, step);
    }

    verify_corrupt_tail(&mgr, &dir_str, &mut rng, seed);
}

#[test]
fn pbt_session_tree_and_corrupt_jsonl() {
    for seed in 0..50_u64 {
        run_seed(seed);
    }
}

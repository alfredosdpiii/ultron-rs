use roam_server::git::{
    AnchorSide, AnchorStatus, CreateCommentInput, HandoffInput, ReviewCommentStore, hash_line_content, remap_anchor,
};
use std::collections::{BTreeMap, HashSet};

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    fn range(&mut self, bound: usize) -> usize {
        usize::try_from(self.next_u64() % u64::try_from(bound.max(1)).unwrap_or(1)).unwrap_or(0)
    }
}

fn verify_remapped_anchors(store: &ReviewCommentStore, files: &BTreeMap<String, Vec<String>>) {
    let remapped = store
        .list_comments_remapped("fuzz-repo", |path| files.get(path).cloned())
        .expect("remap");
    for comment in &remapped {
        let current_lines = files.get(&comment.anchor.file_path);
        let direct = remap_anchor(&comment.anchor, current_lines.map(Vec::as_slice));
        assert_eq!(comment.anchor.status, direct.status);
        let idx = usize::try_from(comment.anchor.line.saturating_sub(1)).unwrap_or(usize::MAX);
        let exact_hit = current_lines
            .and_then(|ls| ls.get(idx))
            .is_some_and(|l| hash_line_content(l) == comment.anchor.line_hash);
        let unique_hit = current_lines.map_or(0, |ls| {
            ls.iter()
                .filter(|l| hash_line_content(l) == comment.anchor.line_hash)
                .count()
        }) == 1;
        let expected = if exact_hit || unique_hit {
            AnchorStatus::Current
        } else {
            AnchorStatus::Outdated
        };
        assert_eq!(comment.anchor.status, expected);
    }
}

fn mutate_file(rng: &mut Lcg, files: &mut BTreeMap<String, Vec<String>>, seed: u64, step_version: u64) {
    let keys: Vec<String> = files.keys().cloned().collect();
    if keys.is_empty() {
        return;
    }
    let file = keys[rng.range(keys.len())].clone();
    let Some(lines) = files.get_mut(&file) else {
        return;
    };
    match rng.range(3) {
        0 if !lines.is_empty() => {
            let idx = rng.range(lines.len());
            lines[idx] = format!("seed{seed}_mutated_{step_version}_{idx}");
        }
        1 => {
            let idx = rng.range(lines.len() + 1);
            lines.insert(idx, format!("seed{seed}_inserted_{step_version}_{idx}"));
        }
        _ if !lines.is_empty() => {
            let idx = rng.range(lines.len());
            lines.remove(idx);
        }
        _ => {}
    }
}

#[test]
fn git_review_stateful_fuzzer_enforces_all_invariants_across_64_seeds() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260;
    let mut total_ops = 0usize;

    for seed in 0..SEEDS {
        let mut rng = Lcg::new(seed);
        let store = ReviewCommentStore::new();
        let mut grants: BTreeMap<&str, bool> = BTreeMap::from([("alice", true), ("bob", false)]);
        store.set_read_grant("alice", true).expect("grant");
        store.set_read_grant("bob", false).expect("revoke");

        let mut files: BTreeMap<String, Vec<String>> = BTreeMap::from([
            (
                "src/a.rs".to_owned(),
                (0..12).map(|i| format!("seed{seed}_a_line_{i}_v0")).collect(),
            ),
            (
                "src/b.rs".to_owned(),
                (0..12).map(|i| format!("seed{seed}_b_line_{i}_v0")).collect(),
            ),
        ]);
        let mut commit_stack: Vec<u64> = Vec::new();
        let mut next_commit: u64 = 1;
        let mut comment_ids: Vec<String> = Vec::new();
        let mut delivered_keys: HashSet<String> = HashSet::new();
        let mut step_version: u64 = 1;

        for op_idx in 0..OPS_PER_SEED {
            total_ops += 1;
            match rng.range(7) {
                0 => {
                    let user = if rng.range(2) == 0 { "alice" } else { "bob" };
                    let allow = rng.range(2) == 0;
                    grants.insert(user, allow);
                    store.set_read_grant(user, allow).expect("set grant");
                    assert_eq!(store.has_read_grant(user, false).expect("check"), allow);
                }
                1 => {
                    commit_stack.push(next_commit);
                    next_commit += 1;
                    assert!(commit_stack.windows(2).all(|w| w[0] < w[1]));
                }
                2 => {
                    let user = if rng.range(2) == 0 { "alice" } else { "bob" };
                    let allowed = store.has_read_grant(user, false).expect("grant");
                    assert_eq!(allowed, *grants.get(user).expect("user"));
                    if !allowed || files.is_empty() {
                        continue;
                    }
                    let keys: Vec<String> = files.keys().cloned().collect();
                    let file = &keys[rng.range(keys.len())];
                    let lines = &files[file];
                    if lines.is_empty() {
                        continue;
                    }
                    let line_idx = rng.range(lines.len());
                    let comment = store
                        .create_comment(CreateCommentInput {
                            repo_id: "fuzz-repo".to_owned(),
                            author_id: user.to_owned(),
                            file_path: file.clone(),
                            line: u32::try_from(line_idx + 1).expect("u32"),
                            side: AnchorSide::New,
                            line_content: lines[line_idx].clone(),
                            revision_id: format!("rev-{next_commit}"),
                            body: format!("note-{op_idx}"),
                            now_ms: u64::try_from(op_idx).unwrap_or(0),
                        })
                        .expect("create comment");
                    comment_ids.push(comment.id);
                }
                3 => {
                    step_version += 1;
                    mutate_file(&mut rng, &mut files, seed, step_version);
                }
                4 => {
                    if let Some(lines) = files.remove("src/b.rs") {
                        files.insert("src/b_renamed.rs".to_owned(), lines);
                    } else if let Some(lines) = files.remove("src/b_renamed.rs") {
                        files.insert("src/b.rs".to_owned(), lines);
                    }
                }
                5 => verify_remapped_anchors(&store, &files),
                _ => {
                    if comment_ids.is_empty() {
                        continue;
                    }
                    let cid = comment_ids[rng.range(comment_ids.len())].clone();
                    let key = format!("key-{cid}");
                    let delivery = store
                        .handoff_to_conversation(HandoffInput {
                            repo_id: "fuzz-repo".to_owned(),
                            conversation_id: "conv-fuzz".to_owned(),
                            comment_ids: vec![cid],
                            idempotency_key: Some(key.clone()),
                            now_ms: u64::try_from(op_idx).unwrap_or(0),
                        })
                        .expect("handoff");
                    let was_new = delivered_keys.insert(key);
                    assert_eq!(delivery.duplicate, !was_new);
                    assert_eq!(
                        store.list_deliveries("conv-fuzz").expect("deliveries").len(),
                        delivered_keys.len()
                    );
                }
            }
        }
    }

    assert!(total_ops >= 16_000, "expected >= 16,000 fuzz ops, ran {total_ops}");
}

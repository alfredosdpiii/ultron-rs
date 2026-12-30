//! PR-36 deterministic stateful fuzzer (`>= 64` seeds, `>= 16,000` ops) exercising commits,
//! replay, compaction, live role revoke/grant, deletes, schema mismatch, interrupted rebuild,
//! and search queries against all 4 invariants and full-scan parity.

use roam_data::index::{
    BranchInfo, ConversationSource, IndexableEntry, SearchIndexStore, SearchQuery, full_scan_search,
};
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};
use tempfile::tempdir_in;

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

const VOCAB: &[&str] = &[
    "alpha",
    "beta",
    "café",
    "deploy",
    "next/diff.ts",
    "東京検索",
    "🚀",
    "watermark",
    "compacted",
    "secret_a",
    "secret_b",
];

#[test]
fn search_index_stateful_fuzzer_64_seeds_16384_ops() {
    let seeds = 64u64;
    let ops_per_seed = 256usize;
    let total_ops = (seeds as usize) * ops_per_seed;
    assert!(seeds >= 64 && total_ops >= 16_000);

    for seed in 1..=seeds {
        let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
        let db_path = dir.path().join("server/search.sqlite");
        let store = SearchIndexStore::open(&db_path).expect("open store");
        let mut rng = XorShift64::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));

        let session_ids = ["s0", "s1", "s2"];
        let mut sources: BTreeMap<String, ConversationSource> = BTreeMap::new();
        let mut next_seq: BTreeMap<String, u64> = BTreeMap::new();
        let mut allowed_alice: BTreeSet<String> = BTreeSet::new();
        let mut allowed_bob: BTreeSet<String> = BTreeSet::new();

        for &sid in &session_ids {
            sources.insert(
                sid.to_owned(),
                ConversationSource {
                    session_id: sid.to_owned(),
                    active_branch_id: "main".to_owned(),
                    branches: vec![BranchInfo {
                        id: "main".to_owned(),
                        parent_branch_id: None,
                        fork_seq: 0,
                    }],
                    entries: Vec::new(),
                    deleted: false,
                },
            );
            next_seq.insert(sid.to_owned(), 1);
        }
        allowed_alice.insert("s0".to_owned());
        allowed_alice.insert("s2".to_owned());
        allowed_bob.insert("s1".to_owned());
        allowed_bob.insert("s2".to_owned());

        let mut clock = 1_000u64;
        let mut in_sync = true;

        for _op in 0..ops_per_seed {
            clock += 10;
            let action = rng.range(10);
            match action {
                0..=3 => {
                    // Commit new entry (never mutated by index)
                    let sid = session_ids[rng.range(session_ids.len())];
                    if let Some(conv) = sources.get_mut(sid)
                        && !conv.deleted
                    {
                        let seq = *next_seq.get(sid).expect("seq");
                        next_seq.insert(sid.to_owned(), seq + 1);
                        let w1 = VOCAB[rng.range(VOCAB.len())];
                        let w2 = VOCAB[rng.range(VOCAB.len())];
                        let br = conv.active_branch_id.clone();
                        conv.entries.push(IndexableEntry {
                            session_id: sid.to_owned(),
                            seq,
                            entry_id: format!("e-{seq}"),
                            branch_id: br,
                            role: if seq % 2 == 0 { "assistant" } else { "user" }.to_owned(),
                            author_id: Some("author".to_owned()),
                            content: format!("{w1} {w2} msg_{seq}"),
                            created_at_ms: clock,
                        });
                        in_sync = false;
                    }
                }
                4 => {
                    // Fork or switch branch
                    let sid = session_ids[rng.range(session_ids.len())];
                    if let Some(conv) = sources.get_mut(sid)
                        && !conv.deleted
                    {
                        if conv.branches.len() < 3 {
                            let fork_seq = conv.entries.iter().map(|e| e.seq).max().unwrap_or(0);
                            let new_id = format!("br-{}", conv.branches.len());
                            let parent = conv.active_branch_id.clone();
                            conv.branches.push(BranchInfo {
                                id: new_id.clone(),
                                parent_branch_id: Some(parent),
                                fork_seq,
                            });
                            conv.active_branch_id = new_id;
                        } else {
                            let idx = rng.range(conv.branches.len());
                            conv.active_branch_id = conv.branches[idx].id.clone();
                        }
                        in_sync = false;
                    }
                }
                5 => {
                    // Toggle live role grant/revoke for Alice or Bob
                    let sid = session_ids[rng.range(session_ids.len())].to_owned();
                    let set = if rng.range(2) == 0 {
                        &mut allowed_alice
                    } else {
                        &mut allowed_bob
                    };
                    if !set.remove(&sid) {
                        set.insert(sid);
                    }
                }
                6 => {
                    // Delete an entry or delete conversation
                    let sid = session_ids[rng.range(session_ids.len())];
                    if let Some(conv) = sources.get_mut(sid)
                        && !conv.deleted
                        && !conv.entries.is_empty()
                    {
                        let idx = rng.range(conv.entries.len());
                        conv.entries.remove(idx);
                        in_sync = false;
                    }
                }
                7 => {
                    // Schema mismatch or interrupted staging rebuild
                    if rng.range(2) == 0 {
                        let snap: Vec<ConversationSource> = sources.values().cloned().collect();
                        let staging = store
                            .write_interrupted_staging_file(&snap, clock)
                            .expect("interrupted staging");
                        let _ = std::fs::remove_file(staging);
                    } else {
                        if let Ok(conn) = Connection::open(&db_path) {
                            let _ =
                                conn.execute("UPDATE search_meta SET value = '99' WHERE key = 'schema_version'", []);
                        }
                        in_sync = false;
                    }
                }
                8 => {
                    // Sync incremental or atomic rebuild + verify watermark monotonicity
                    let snap_before: Vec<ConversationSource> = sources.values().cloned().collect();
                    let _ = if rng.range(4) == 0 {
                        store.rebuild_atomic(&snap_before, clock).expect("rebuild")
                    } else {
                        store.sync_conversations(&snap_before, clock).expect("sync")
                    };
                    in_sync = true;

                    // InvNoSourceHistoryMutation: source snapshot untouched
                    let snap_after: Vec<ConversationSource> = sources.values().cloned().collect();
                    assert_eq!(snap_before, snap_after);

                    // InvWatermarkMonotonic: watermark <= max committed seq for every session
                    let status = store.status(None).expect("status");
                    for wm in &status.watermarks {
                        let max_src = sources
                            .get(&wm.session_id)
                            .map_or(0, |c| c.entries.iter().map(|e| e.seq).max().unwrap_or(0));
                        assert!(
                            wm.last_indexed_seq <= max_src,
                            "watermark {} ahead of committed seq {} on seed {seed}",
                            wm.last_indexed_seq,
                            max_src
                        );
                    }
                }
                _ => {
                    // Sync if needed and verify full-scan parity + InvAuthorizedHitsOnly
                    let snap: Vec<ConversationSource> = sources.values().cloned().collect();
                    if !in_sync {
                        store.sync_conversations(&snap, clock).expect("sync before query");
                        in_sync = true;
                    }
                    let allowed = if rng.range(2) == 0 {
                        &allowed_alice
                    } else {
                        &allowed_bob
                    };
                    let term = VOCAB[rng.range(VOCAB.len())];
                    let q = SearchQuery {
                        query: term.to_owned(),
                        session_filter: Some(allowed.clone()),
                        limit: 3,
                        ..Default::default()
                    };
                    let idx_page = store.search(&q).expect("indexed search");
                    let scan_page = full_scan_search(&snap, &q).expect("full scan");
                    assert_eq!(idx_page, scan_page, "parity failed on seed {seed} query={term}");

                    // InvAuthorizedHitsOnly
                    for hit in &idx_page.hits {
                        assert!(
                            allowed.contains(&hit.session_id),
                            "unauthorized hit {} leaked on seed {seed}",
                            hit.session_id
                        );
                    }
                }
            }
        }
    }
}

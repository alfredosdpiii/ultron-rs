use roam_server::{ChildDelegationManager, ChildLimits, ChildResultRef, ChildState, StartChildRequest};
use std::collections::{BTreeMap, BTreeSet};
use tempfile::TempDir;

fn test_tempdir() -> TempDir {
    let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&base).expect("mkdir target tmpdir");
    TempDir::new_in(&base).expect("tempdir")
}

const PARENTS: [&str; 3] = ["p-alpha", "p-beta", "p-gamma"];
const CAPS: [&str; 4] = ["read", "search", "edit", "net"];

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }
}

fn grant_subset(rng: &mut Rng, pool: &[&str]) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for item in pool {
        if rng.usize(2) == 1 {
            set.insert((*item).to_owned());
        }
    }
    set
}

struct FuzzState {
    child_ids: Vec<String>,
    collected_refs: BTreeMap<String, ChildResultRef>,
    parent_epochs: BTreeMap<String, u64>,
    cancelled_parents: BTreeSet<String>,
    sim_now_ms: u64,
}

fn try_collect(mgr: &ChildDelegationManager, state: &mut FuzzState, rng: &mut Rng, seed: u64, op: usize) {
    if state.child_ids.is_empty() {
        return;
    }
    let cid = state.child_ids[rng.usize(state.child_ids.len())].clone();
    let Ok(resp) = mgr.collect(&cid) else {
        return;
    };
    if let Some(prev) = state.collected_refs.get(&cid) {
        assert_eq!(
            prev, &resp.result_ref,
            "InvCollectIdempotent violated for {cid} on seed {seed} op {op}"
        );
    } else {
        state.collected_refs.insert(cid, resp.result_ref);
    }
}

fn step_fuzzer(
    mgr: &ChildDelegationManager,
    limits: ChildLimits,
    state: &mut FuzzState,
    rng: &mut Rng,
    seed: u64,
    op: usize,
) {
    match rng.usize(8) {
        0 | 1 => {
            let parent = PARENTS[rng.usize(PARENTS.len())];
            let req = StartChildRequest {
                parent_session_id: parent.to_owned(),
                name: format!("c-{seed}-{op}"),
                task: format!("task-{op}"),
                parent_grants: grant_subset(rng, &CAPS[..3]),
                scope_grants: grant_subset(rng, &CAPS),
                lease_epoch: Some(*state.parent_epochs.get(parent).unwrap_or(&1)),
                max_depth: None,
                timeout_ms: Some(100 + (rng.usize(400) as u64)),
                forked_from_entry_id: Some(format!("e-{op}")),
                root_session_id: None,
                ancestors: Vec::new(),
                parent_depth: rng.usize(4) as u32,
                child_id: None,
            };
            if let Ok(handle) = mgr.start_child(req) {
                assert!(handle.scope_grants.is_subset(&handle.parent_grants));
                assert!(handle.depth <= limits.max_depth);
                state.child_ids.push(handle.child_id);
            }
        }
        2 if !state.child_ids.is_empty() => {
            let cid = &state.child_ids[rng.usize(state.child_ids.len())];
            let _ = mgr.complete_child(cid, format!("done-{op}"), Some(format!("ref://{cid}")));
        }
        3 if !state.child_ids.is_empty() => {
            let cid = &state.child_ids[rng.usize(state.child_ids.len())];
            let _ = mgr.fail_child(cid, format!("err-{op}"));
        }
        4 => {
            state.sim_now_ms = state.sim_now_ms.saturating_add(150);
            let _ = mgr.check_timeouts(state.sim_now_ms);
        }
        5 => try_collect(mgr, state, rng, seed, op),
        6 if !state.child_ids.is_empty() => {
            let cid = &state.child_ids[rng.usize(state.child_ids.len())];
            let _ = mgr.cancel_child(cid, Some("fuzz cancel".to_owned()));
        }
        _ => {
            let parent = PARENTS[rng.usize(PARENTS.len())];
            if rng.usize(2) == 0 {
                let report = mgr
                    .cancel_parent(parent, Some("fuzz parent cancel".to_owned()))
                    .expect("cancel parent");
                assert_eq!(report.remaining_running, 0);
                state.cancelled_parents.insert(parent.to_owned());
            } else {
                let next_epoch = state.parent_epochs.get(parent).copied().unwrap_or(1) + 1;
                let report = mgr.reconcile_parent_restart(parent, next_epoch).expect("reconcile");
                assert_eq!(report.remaining_running, 0);
                state.parent_epochs.insert(parent.to_owned(), report.lease_epoch);
                state.cancelled_parents.remove(parent);
            }
        }
    }
}

fn assert_invariants(mgr: &ChildDelegationManager, limits: ChildLimits, cancelled_parents: &BTreeSet<String>) {
    let all = mgr.list_children(None).expect("list all");
    let mut running_per_parent: BTreeMap<String, usize> = BTreeMap::new();
    for h in &all {
        assert!(h.scope_grants.is_subset(&h.parent_grants), "InvAuthorityNeverEscalates");
        assert!(h.depth <= limits.max_depth, "InvDepthAndConcurrencyBounded depth");
        if h.state == ChildState::Running {
            *running_per_parent.entry(h.parent_session_id.clone()).or_insert(0) += 1;
            assert!(
                !cancelled_parents.contains(&h.parent_session_id),
                "InvParentCancelStopsChildren violated for {}",
                h.parent_session_id
            );
        }
    }
    for (parent, count) in running_per_parent {
        assert!(
            count <= limits.max_concurrent_per_parent,
            "InvDepthAndConcurrencyBounded concurrency violated for {parent}: {count}"
        );
    }
}

#[test]
fn children_subagents_stateful_fuzzer_64_seeds_19200_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 300;
    let mut total_ops = 0usize;

    for seed in 0..SEEDS {
        let tmp = test_tempdir();
        let limits = ChildLimits {
            max_depth: 3,
            max_concurrent_per_parent: 3,
            default_timeout_ms: 500,
        };
        let mgr = ChildDelegationManager::open_with_limits(tmp.path(), None, limits).expect("open manager");
        let mut rng = Rng::new(seed);
        let mut state = FuzzState {
            child_ids: Vec::new(),
            collected_refs: BTreeMap::new(),
            parent_epochs: PARENTS.iter().map(|p| ((*p).to_owned(), 1)).collect(),
            cancelled_parents: BTreeSet::new(),
            sim_now_ms: roam_server::identity::wall_now_ms(),
        };

        for op in 0..OPS_PER_SEED {
            total_ops += 1;
            step_fuzzer(&mgr, limits, &mut state, &mut rng, seed, op);
            assert_invariants(&mgr, limits, &state.cancelled_parents);
        }

        let status = mgr.status().expect("status");
        assert_eq!(
            status.orphan_running, 0,
            "seed {seed} ended with orphan running children"
        );
    }

    assert!(total_ops >= 16_000, "expected >= 16000 ops, ran {total_ops}");
    println!("children_subagents_stateful_fuzzer passed: {SEEDS} seeds, {total_ops} ops, 0 invariant violations");
}

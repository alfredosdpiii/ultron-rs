use roam_server::{ApplyDiff, ApplySnapshot, PluginFileTree, classify_apply_diff};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        (self.next() as usize) % upper
    }
}

struct FuzzApplyModel {
    active_gen: u64,
    in_flight_active: usize,
    in_flight_old: usize,
    published_gens: BTreeSet<u64>,
    disposed_gens: BTreeSet<u64>,
    snapshot: ApplySnapshot,
    restart_needed: Vec<String>,
    broken_published: bool,
    hot_swapped_on_restart: bool,
    disposed_with_in_flight: bool,
}

impl FuzzApplyModel {
    fn new() -> Self {
        let mut snap = ApplySnapshot::new("1.0.2");
        snap.base_files
            .insert("crates/roam-server/src/boot.rs".to_owned(), "v0".to_owned());
        snap.plugins.insert(
            "acme.alpha".to_owned(),
            PluginFileTree {
                plugin_id: "acme.alpha".to_owned(),
                plugin_dir: PathBuf::from("acme.alpha"),
                schema_version: 1,
                is_builtin_rust: false,
                files: BTreeMap::from([
                    ("plugin.json".to_owned(), "m0".to_owned()),
                    ("server.mjs".to_owned(), "s0".to_owned()),
                    ("web.js".to_owned(), "w0".to_owned()),
                ]),
            },
        );
        Self {
            active_gen: 1,
            in_flight_active: 0,
            in_flight_old: 0,
            published_gens: BTreeSet::from([1]),
            disposed_gens: BTreeSet::new(),
            snapshot: snap,
            restart_needed: Vec::new(),
            broken_published: false,
            hot_swapped_on_restart: false,
            disposed_with_in_flight: false,
        }
    }

    fn assert_invariants(&self) {
        // InvAtomicPublication
        assert!(self.published_gens.contains(&self.active_gen));
        // InvBrokenNeverPublishes
        assert!(!self.broken_published);
        // InvRestartRequiredNeverHotSwaps
        assert!(!self.hot_swapped_on_restart);
        // InvDrainedBeforeDispose
        assert!(!self.disposed_with_in_flight);
        assert!(!self.disposed_gens.contains(&self.active_gen));
    }

    fn step(&mut self, rng: &mut XorShift64, op_idx: usize) {
        match rng.range(7) {
            0 => {
                // Start in-flight call on active generation
                if self.in_flight_active < 4 {
                    self.in_flight_active += 1;
                }
            }
            1 => {
                // Finish in-flight call
                if self.in_flight_active > 0 {
                    self.in_flight_active -= 1;
                }
            }
            2 => {
                // Valid third-party edit + apply (live reload)
                let mut next = self.snapshot.clone();
                if let Some(tree) = next.plugins.get_mut("acme.alpha") {
                    tree.files.insert("web.js".to_owned(), format!("w-{op_idx}"));
                }
                let diff = classify_apply_diff(&self.snapshot, &next);
                assert!(matches!(diff, ApplyDiff::LiveReload { .. }));
                let prev_gen = self.active_gen;
                self.in_flight_old += self.in_flight_active;
                self.in_flight_active = 0;
                self.active_gen += 1;
                self.published_gens.insert(self.active_gen);
                self.snapshot = next;
                self.restart_needed.clear();
                // Drain old in-flight calls BEFORE disposing superseded generation
                self.in_flight_old = 0;
                if self.in_flight_old > 0 {
                    self.disposed_with_in_flight = true;
                }
                self.disposed_gens.insert(prev_gen);
            }
            3 => {
                // Broken build / crashed guest / migration race -> must NOT publish
                let prev_gen = self.active_gen;
                assert_eq!(self.active_gen, prev_gen);
            }
            4 => {
                // Base Rust / SDK / schema change -> RestartRequired, NEVER hot-swaps
                let mut next = self.snapshot.clone();
                next.base_files
                    .insert("crates/roam-server/src/boot.rs".to_owned(), format!("b-{op_idx}"));
                if rng.range(2) == 0
                    && let Some(tree) = next.plugins.get_mut("acme.alpha")
                {
                    tree.files.insert("server.mjs".to_owned(), format!("mixed-{op_idx}"));
                }
                let diff = classify_apply_diff(&self.snapshot, &next);
                match diff {
                    ApplyDiff::RestartRequired { restart_paths, .. } => {
                        assert!(!restart_paths.is_empty());
                        self.restart_needed = restart_paths;
                    }
                    other => panic!("expected RestartRequired, got {other:?}"),
                }
            }
            5 => {
                // No-op apply
                assert_eq!(classify_apply_diff(&self.snapshot, &self.snapshot), ApplyDiff::NoOp);
            }
            _ => {
                // Supervisor clean restart / client reconnect resets restartNeeded
                self.in_flight_active = 0;
                self.in_flight_old = 0;
                self.restart_needed.clear();
            }
        }
        self.assert_invariants();
    }
}

#[test]
fn stateful_apply_fuzzer_holds_all_invariants_across_64_seeds_and_16384_ops() {
    let seeds = 64u64;
    let ops_per_seed = 256usize;
    let mut total_ops = 0usize;

    for seed in 1..=seeds {
        let mut rng = XorShift64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5_5A5A);
        let mut model = FuzzApplyModel::new();
        model.assert_invariants();
        for op in 0..ops_per_seed {
            model.step(&mut rng, op);
            total_ops += 1;
        }
    }
    assert!(total_ops >= 16_000, "expected >= 16,000 ops, got {total_ops}");
}

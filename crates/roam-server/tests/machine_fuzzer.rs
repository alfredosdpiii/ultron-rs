use roam_core::access::Audience;
use roam_core::machine::{MachineRule, ProtectedPaths, access_of_ticks};
use roam_core::ports::machine::MachineAccess;
use roam_server::machine::fs_ops::resolve_safe_path;
use roam_server::machine::process::ProcessRegistry;
use roam_server::machine::watch::WatchManager;
use roam_server::machine::{MachineLeaseId, WatchId};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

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

#[derive(Clone)]
struct ModelLease {
    audience: Audience,
    ticks: Vec<&'static str>,
    live: bool,
}

struct FuzzEnv<'a> {
    root: &'a Path,
    protected: &'a ProtectedPaths,
    processes: ProcessRegistry,
    watches: WatchManager,
    leases: HashMap<MachineLeaseId, ModelLease>,
    watch_ids: Vec<(MachineLeaseId, WatchId)>,
    next_pgid: i32,
}

impl<'a> FuzzEnv<'a> {
    fn new(root: &'a Path, protected: &'a ProtectedPaths) -> Self {
        Self {
            root,
            protected,
            processes: ProcessRegistry::new(),
            watches: WatchManager::new(),
            leases: HashMap::new(),
            watch_ids: Vec::new(),
            next_pgid: 10_000,
        }
    }

    fn revoke_resources(&mut self, lease_id: &MachineLeaseId) {
        self.processes.kill_lease_processes(lease_id);
        self.watches.revoke_lease(lease_id);
        self.watch_ids.retain(|(lid, _)| lid != lease_id);
    }

    fn step_grant(&mut self, rng: &mut XorShift64, lease_id: MachineLeaseId) {
        let tick_sets: [&[&str]; 5] = [&[], &["read"], &["use"], &["work"], &["read", "use"]];
        let audience = if rng.range(2) == 0 {
            Audience::Agents
        } else {
            Audience::People
        };
        let ticks = tick_sets[rng.range(tick_sets.len())].to_vec();
        if self.leases.get(&lease_id).is_some_and(|l| l.live) {
            self.revoke_resources(&lease_id);
        }
        self.leases.insert(
            lease_id,
            ModelLease {
                audience,
                ticks,
                live: true,
            },
        );
    }

    fn step_exec(&mut self, lease_id: &MachineLeaseId) {
        let Some(lease) = self.leases.get(lease_id) else {
            return;
        };
        if !lease.live {
            assert_eq!(self.processes.active_count(lease_id), 0);
            return;
        }
        let expected = access_of_ticks(lease.audience, Some(&lease.ticks));
        let auth = MachineRule::authorize_exec(lease.audience, Some(&lease.ticks));
        if expected == MachineAccess::Use {
            assert!(auth.is_ok(), "InvWorkRequiredForExec: Use access must authorize exec");
            self.next_pgid += 1;
            self.processes.register(lease_id, -self.next_pgid);
        } else {
            assert!(auth.is_err(), "InvWorkRequiredForExec: non-Use access must deny exec");
        }
    }

    fn step_watch_register(&mut self, lease_id: &MachineLeaseId, path: &str) {
        let Some(lease) = self.leases.get(lease_id) else {
            return;
        };
        if !lease.live {
            return;
        }
        let auth = MachineRule::authorize_read(lease.audience, Some(&lease.ticks));
        let resolved = resolve_safe_path(self.root, self.protected, path);
        if path.contains(".pi-data") || path.contains(".pi-state") {
            assert!(
                resolved.is_err(),
                "InvProtectedPathsHidden: protected path {path} must fail"
            );
            return;
        }
        if auth.is_ok() {
            let wid = self
                .watches
                .register(lease_id, resolved.unwrap(), self.protected)
                .unwrap();
            self.watch_ids.push((lease_id.clone(), wid));
        }
    }

    fn step_watch_poll_or_close(&mut self, rng: &mut XorShift64) {
        if self.watch_ids.is_empty() {
            return;
        }
        let idx = rng.range(self.watch_ids.len());
        let (lid, wid) = self.watch_ids[idx].clone();
        if rng.range(2) == 0 {
            let _ = self.watches.poll(&lid, wid, self.protected).unwrap();
        } else {
            let _ = self.watches.close(&lid, wid).unwrap();
            self.watch_ids.swap_remove(idx);
        }
    }

    fn assert_invariants(&self, seed: u64) {
        for (lid, model) in &self.leases {
            if !model.live {
                assert_eq!(
                    self.processes.active_count(lid),
                    0,
                    "InvRevokeKillsProcesses violated for {lid} on seed {seed}"
                );
                assert_eq!(
                    self.watches.active_count(lid),
                    0,
                    "InvWatchOwnedByLiveLease violated for {lid} on seed {seed}"
                );
            } else if access_of_ticks(model.audience, Some(&model.ticks)) != MachineAccess::Use {
                assert_eq!(
                    self.processes.active_count(lid),
                    0,
                    "InvWorkRequiredForExec violated for {lid} on seed {seed}"
                );
            }
        }
    }
}

#[test]
fn stateful_property_fuzzer_machine_leases_watches_processes_and_protected_paths() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let root = tmp.path().join("workspace");
    let data_dir = root.join(".pi-data");
    let state_dir = root.join(".pi-state");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(root.join("ok.txt"), "hello").unwrap();
    fs::write(data_dir.join("secret.key"), "secret").unwrap();
    fs::write(state_dir.join("state.log"), "state").unwrap();
    let protected = ProtectedPaths::new(data_dir, state_dir);

    let lease_names = ["l0", "l1", "l2", "l3"];
    let candidate_paths = [
        "ok.txt",
        ".",
        ".pi-data/secret.key",
        ".pi-state/state.log",
        "sub/../.pi-data/secret.key",
    ];

    let seeds: u64 = 64;
    let ops_per_seed: usize = 250;
    let mut total_ops: usize = 0;

    for seed in 1..=seeds {
        let mut rng = XorShift64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5_5A5A);
        let mut env = FuzzEnv::new(&root, &protected);

        for _ in 0..ops_per_seed {
            total_ops += 1;
            let lease_id = MachineLeaseId(lease_names[rng.range(lease_names.len())].to_owned());
            let path = candidate_paths[rng.range(candidate_paths.len())];
            match rng.range(6) {
                0 => env.step_grant(&mut rng, lease_id),
                1 => {
                    if let Some(lease) = env.leases.get_mut(&lease_id) {
                        lease.live = false;
                    }
                    env.revoke_resources(&lease_id);
                }
                2 => env.step_exec(&lease_id),
                3 => env.step_watch_register(&lease_id, path),
                4 => env.step_watch_poll_or_close(&mut rng),
                _ => {
                    let res = resolve_safe_path(&root, &protected, path);
                    let expect_err = path.contains(".pi-data") || path.contains(".pi-state");
                    assert_eq!(res.is_err(), expect_err, "InvProtectedPathsHidden mismatch for {path}");
                }
            }
            env.assert_invariants(seed);
        }
    }

    assert!(total_ops >= 15_000, "expected >= 15,000 fuzzer ops, ran {total_ops}");
    println!(
        "{{\"fuzzer\":\"pr23_machine_stateful\",\"seeds\":{seeds},\"total_ops\":{total_ops},\"status\":\"pass\"}}"
    );
}

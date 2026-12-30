use roam_core::access::Audience;
use roam_core::id::MachineId;
use roam_core::machine::ProtectedPaths;
use roam_server::machine::protocol::{LeaseGrant, MachineLeaseId, MachineRequest, MachineResponse};
use roam_server::machine::ssh::{
    BootstrapStage, DisposableSshTransport, SshError, SshHost, SshHostState, SshMachineManager,
};
use std::fs;
use std::path::Path;
use std::sync::Arc;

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

    fn gen_range(&mut self, upper: u64) -> u64 {
        self.next_u64() % upper
    }
}

#[derive(Default)]
struct FuzzStats {
    total_ops: usize,
    total_connects: usize,
    total_mismatches: usize,
    total_disconnected_blocks: usize,
    total_work_denials: usize,
}

const KEYS: [&str; 3] = ["SHA256:fp-alpha", "SHA256:fp-beta", "SHA256:fp-gamma"];

struct SeedEnv {
    _temp: tempfile::TempDir,
    canary_file: std::path::PathBuf,
    protected_data: std::path::PathBuf,
    transport: Arc<DisposableSshTransport>,
    mgr: SshMachineManager,
    host_id: MachineId,
    presented_key: &'static str,
    max_epoch: u64,
    has_work: bool,
    link_up: bool,
}

impl SeedEnv {
    fn new(seed: u64, rng: &mut XorShift64) -> Self {
        let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
        let local_canary_dir = temp.path().join("local-canary");
        let remote_root = temp.path().join("remote-root");
        let remote_home = temp.path().join("remote-home");
        let protected_data = remote_root.join(".roam-data");
        let protected_state = remote_root.join(".roam-state");
        for d in [
            &local_canary_dir,
            &remote_root,
            &remote_home,
            &protected_data,
            &protected_state,
        ] {
            fs::create_dir_all(d).expect("mkdir");
        }
        let canary_file = local_canary_dir.join("work.txt");
        fs::write(&canary_file, "LOCAL-CANARY-UNTOUCHED").expect("canary");
        fs::write(remote_root.join("work.txt"), "remote-v0").expect("remote file");
        fs::write(protected_data.join("secret.txt"), "vault-secret").expect("secret");

        let presented_key = KEYS[rng.gen_range(KEYS.len() as u64) as usize];
        let transport = Arc::new(DisposableSshTransport::new(
            remote_root,
            remote_home,
            ProtectedPaths::new(protected_data.clone(), protected_state),
            presented_key,
        ));
        let mgr = SshMachineManager::new();
        let host_id = MachineId::try_from(format!("ssh-fuzz-{seed}")).expect("id");
        let host = SshHost::new(host_id.clone(), "fuzz-user", "10.99.0.1", 22);
        mgr.register_host(host, transport.clone()).expect("register");
        Self {
            _temp: temp,
            canary_file,
            protected_data,
            transport,
            mgr,
            host_id,
            presented_key,
            max_epoch: 0,
            has_work: false,
            link_up: true,
        }
    }

    async fn step(&mut self, seed: u64, step: usize, rng: &mut XorShift64, stats: &mut FuzzStats) {
        stats.total_ops += 1;
        match rng.gen_range(12) {
            0 => {
                let _ = self.mgr.probe_host(&self.host_id);
            }
            1 => {
                let res = self
                    .mgr
                    .approve_host_key(&self.host_id, self.presented_key, "fuzz-owner", step as u64 + 1);
                assert!(res.is_ok(), "seed={seed} step={step}: approve failed: {res:?}");
            }
            2 => {
                let next_key = KEYS[rng.gen_range(KEYS.len() as u64) as usize];
                self.presented_key = next_key;
                self.transport.rotate_host_key(next_key);
            }
            3 => self.step_connect(rng, stats).await,
            4 => {
                self.link_up = false;
                self.transport.drop_transport();
            }
            5 => {
                self.link_up = true;
                self.transport.restore_transport();
            }
            6 => {
                self.link_up = false;
                let _ = self.mgr.disconnect(&self.host_id, "fuzz disconnect");
            }
            7 => self.has_work = !self.has_work,
            8 => self.step_remote_op(seed, step, false, stats).await,
            9 => self.step_remote_op(seed, step, true, stats).await,
            10 => self.step_protected_read(seed, step).await,
            _ => self.step_stale_epoch(seed, step).await,
        }
        self.assert_invariants(seed, step);
    }

    async fn step_connect(&mut self, rng: &mut XorShift64, stats: &mut FuzzStats) {
        let fault = rng.gen_range(6);
        self.transport.set_binary_available(fault != 1);
        self.transport.set_daemon_version(
            if fault == 2 { "0.1.0" } else { "1.0.0" },
            if fault == 2 { 9 } else { 1 },
        );
        self.transport
            .set_fail_bootstrap_at((fault == 3).then_some(BootstrapStage::StageDaemon));
        match self.mgr.connect(&self.host_id).await {
            Ok(boot) => {
                stats.total_connects += 1;
                assert!(boot.reconnect_epoch > self.max_epoch, "epoch must strictly increase");
                self.max_epoch = boot.reconnect_epoch;
            }
            Err(SshError::HostKeyMismatch { .. }) => stats.total_mismatches += 1,
            Err(SshError::BootstrapInterrupted { cleaned_up, .. }) => {
                assert!(cleaned_up && !self.transport.staging_dirty());
            }
            Err(_) => {}
        }
        self.transport.set_binary_available(true);
        self.transport.set_daemon_version("1.0.0", 1);
        self.transport.set_fail_bootstrap_at(None);
    }

    async fn step_remote_op(&self, seed: u64, step: usize, is_write: bool, stats: &mut FuzzStats) {
        let before = self.mgr.get_host(&self.host_id).expect("host");
        let grant = LeaseGrant {
            lease_id: MachineLeaseId(format!("fuzz-lease-{step}")),
            audience: Audience::Agents,
            ticks: vec![if self.has_work { "work" } else { "read" }.to_owned()],
        };
        let req = if is_write {
            MachineRequest::WriteFile {
                lease_id: grant.lease_id.clone(),
                path: "work.txt".to_owned(),
                content: format!("remote-step-{step}"),
            }
        } else {
            MachineRequest::Stat {
                lease_id: grant.lease_id.clone(),
                path: "work.txt".to_owned(),
            }
        };
        let res = self
            .mgr
            .execute_machine_op(&self.host_id, Some(before.reconnect_epoch), &grant, req)
            .await;
        let pinned_matches = before
            .pinned_host_key
            .as_ref()
            .is_some_and(|p| p.fingerprint == self.presented_key);
        if before.pinned_host_key.is_some() && !pinned_matches {
            assert!(
                matches!(res, Err(SshError::HostKeyMismatch { .. })),
                "seed={seed} step={step}: InvChangedHostKeyBlocked violated: {res:?}"
            );
            stats.total_mismatches += 1;
        } else if before.state != SshHostState::Connected || !self.link_up {
            assert!(
                res.is_err(),
                "seed={seed} step={step}: InvDisconnectNeverFallsBackLocal violated: {res:?}"
            );
            stats.total_disconnected_blocks += usize::from(matches!(res, Err(SshError::Disconnected { .. })));
        } else if !self.has_work {
            assert!(
                matches!(res, Err(SshError::WorkRuleDenied { .. })),
                "seed={seed} step={step}: InvRemoteWorkRulesEnforced violated: {res:?}"
            );
            stats.total_work_denials += 1;
        } else {
            assert!(
                matches!(
                    res,
                    Ok(MachineResponse::Stat { .. } | MachineResponse::WriteFile { .. })
                ),
                "seed={seed} step={step}: expected remote op success, got {res:?}"
            );
        }
    }

    async fn step_protected_read(&self, seed: u64, step: usize) {
        let before = self.mgr.get_host(&self.host_id).expect("host");
        let grant = LeaseGrant {
            lease_id: MachineLeaseId(format!("fuzz-prot-{step}")),
            audience: Audience::Agents,
            ticks: vec!["work".to_owned()],
        };
        let req = MachineRequest::ReadFile {
            lease_id: grant.lease_id.clone(),
            path: self.protected_data.join("secret.txt").to_string_lossy().into_owned(),
            max_bytes: None,
        };
        let res = self
            .mgr
            .execute_machine_op(&self.host_id, Some(before.reconnect_epoch), &grant, req)
            .await;
        assert!(res.is_err(), "seed={seed} step={step}: protected path read must fail");
    }

    async fn step_stale_epoch(&self, seed: u64, step: usize) {
        let before = self.mgr.get_host(&self.host_id).expect("host");
        if before.state != SshHostState::Connected || before.reconnect_epoch <= 1 {
            return;
        }
        let grant = LeaseGrant {
            lease_id: MachineLeaseId(format!("fuzz-stale-{step}")),
            audience: Audience::Agents,
            ticks: vec!["work".to_owned()],
        };
        let res = self
            .mgr
            .execute_machine_op(
                &self.host_id,
                Some(before.reconnect_epoch - 1),
                &grant,
                MachineRequest::Stat {
                    lease_id: grant.lease_id.clone(),
                    path: "work.txt".to_owned(),
                },
            )
            .await;
        assert!(
            matches!(
                res,
                Err(SshError::StaleReconnectEpoch { .. } | SshError::HostKeyMismatch { .. })
            ),
            "seed={seed} step={step}: stale epoch must be rejected, got {res:?}"
        );
    }

    fn assert_invariants(&mut self, seed: u64, step: usize) {
        let snapshot = self.mgr.get_host(&self.host_id).expect("host snapshot");
        if matches!(snapshot.state, SshHostState::Bootstrapping | SshHostState::Connected) {
            assert!(
                snapshot.pinned_host_key.is_some(),
                "seed={seed} step={step}: InvHostKeyApprovedBeforeConnect violated"
            );
        }
        assert!(
            snapshot.reconnect_epoch >= self.max_epoch,
            "seed={seed} step={step}: reconnect_epoch regressed"
        );
        self.max_epoch = snapshot.reconnect_epoch;
        assert_eq!(
            fs::read_to_string(Path::new(&self.canary_file)).expect("read canary"),
            "LOCAL-CANARY-UNTOUCHED",
            "seed={seed} step={step}: local canary was modified"
        );
    }
}

#[tokio::test]
async fn ssh_machine_stateful_fuzzer_64_seeds_19200_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 300;
    let mut stats = FuzzStats::default();

    for seed in 1..=SEEDS {
        let mut rng = XorShift64::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut env = SeedEnv::new(seed, &mut rng);
        for step in 0..OPS_PER_SEED {
            env.step(seed, step, &mut rng, &mut stats).await;
        }
    }

    assert!(
        stats.total_ops >= 16_000,
        "expected >= 16,000 ops, ran {}",
        stats.total_ops
    );
    assert!(stats.total_connects > 0);
    assert!(stats.total_mismatches > 0);
    assert!(stats.total_disconnected_blocks > 0);
    assert!(stats.total_work_denials > 0);
    println!(
        "[fuzz] ssh_machine_stateful_fuzzer: seeds={SEEDS}, total_ops={}, connects={}, key_mismatches={}, disconnected_blocks={}, work_denials={}",
        stats.total_ops,
        stats.total_connects,
        stats.total_mismatches,
        stats.total_disconnected_blocks,
        stats.total_work_denials
    );
}

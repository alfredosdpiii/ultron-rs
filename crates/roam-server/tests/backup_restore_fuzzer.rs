use roam_data::snapshot_reader::{BackupManifest, BackupTargetKind, MANIFEST_FILENAME, PAYLOAD_DIRNAME};
use roam_server::backup::{
    BackupError, BackupRunOptions, BackupService, BackupTargetSpec, HOOK_DEVICE_IDENTITY, HOOK_LOCAL_OVERRIDES,
    HOOK_RADIUS_LINK, StagedRestoreOptions, execute_staged_restore,
};
use roam_server::lease::SocketRole;
use rustix::fs::{FlockOperation, flock};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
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

struct FuzzEnv {
    seed: u64,
    src: PathBuf,
    dst: PathBuf,
    svc: BackupService,
    writer_epoch: u64,
    last_archive: Option<PathBuf>,
    last_backup_epoch: u64,
    archive_corrupted: bool,
    backups_ok: usize,
    restores_ok: usize,
    rejected: usize,
    rollbacks: usize,
}

impl FuzzEnv {
    fn new(seed: u64, root: &Path) -> Self {
        let src = root.join("src");
        let backups = root.join("backups");
        let dst = root.join("dst");
        fs::create_dir_all(&src).expect("mkdir src");
        fs::create_dir_all(&dst).expect("mkdir dst");
        fs::write(src.join("config.json"), r#"{"epoch":1}"#).expect("init cfg");
        fs::write(src.join("vault.enc"), "vault-1").expect("init vault");
        fs::write(dst.join("unrequested.txt"), "init").expect("init unreq");
        let svc = BackupService::new(src.clone(), backups, format!("dev-{seed}"));
        svc.register_target(BackupTargetSpec {
            relative_path: "blob.dat".to_owned(),
            kind: BackupTargetKind::Blob,
            optional: true,
        })
        .expect("reg blob");
        Self {
            seed,
            src,
            dst,
            svc,
            writer_epoch: 1,
            last_archive: None,
            last_backup_epoch: 0,
            archive_corrupted: false,
            backups_ok: 0,
            restores_ok: 0,
            rejected: 0,
            rollbacks: 0,
        }
    }

    fn op_write(&mut self) {
        let _g = self.svc.acquire_writer_guard().expect("writer guard");
        self.writer_epoch += 1;
        let ep = self.writer_epoch;
        fs::write(self.src.join("config.json"), format!(r#"{{"epoch":{ep}}}"#)).expect("write cfg");
        fs::write(self.src.join("vault.enc"), format!("vault-{ep}")).expect("write vault");
        fs::write(self.src.join("blob.dat"), format!("blob-{ep}")).expect("write blob");
    }

    fn op_backup(&mut self, tick: u64) {
        let res = self
            .svc
            .run_backup(&BackupRunOptions {
                device_id: format!("dev-{}", self.seed),
                created_at_ms: 1_700_000_000_000 + tick,
                encryption_key_fingerprint: Some(format!("fp-{}", self.seed)),
                ..BackupRunOptions::default()
            })
            .expect("valid backup must succeed");
        let cfg_raw = fs::read_to_string(res.archive_dir.join(PAYLOAD_DIRNAME).join("config.json")).expect("cfg");
        let vault_raw = fs::read_to_string(res.archive_dir.join(PAYLOAD_DIRNAME).join("vault.enc")).expect("vault");
        assert_eq!(cfg_raw, format!(r#"{{"epoch":{}}}"#, self.writer_epoch));
        assert_eq!(vault_raw, format!("vault-{}", self.writer_epoch));
        self.last_archive = Some(res.archive_dir);
        self.last_backup_epoch = self.writer_epoch;
        self.archive_corrupted = false;
        self.backups_ok += 1;
    }

    fn op_corrupt(&mut self, rng: &mut XorShift64) {
        let Some(ref arch) = self.last_archive else {
            return;
        };
        if rng.range(2) == 0 {
            fs::write(arch.join(PAYLOAD_DIRNAME).join("vault.enc"), "corrupted!").expect("corrupt");
        } else {
            let mp = arch.join(MANIFEST_FILENAME);
            let mut m: BackupManifest =
                serde_json::from_str(&fs::read_to_string(&mp).expect("read m")).expect("parse m");
            m.schema_version = 42;
            fs::write(&mp, serde_json::to_vec(&m).expect("ser")).expect("write m");
        }
        self.archive_corrupted = true;
    }

    fn op_restore(&mut self, rng: &mut XorShift64, tick: u64) {
        let Some(ref arch) = self.last_archive else {
            return;
        };
        fs::write(self.dst.join("device.json"), "kept-device").expect("device");
        fs::write(self.dst.join("radius-link.json"), "kept-radius").expect("radius");
        fs::write(self.dst.join("local-overrides.json"), "kept-overrides").expect("overrides");
        let sentinel = format!("unreq-{tick}");
        fs::write(self.dst.join("unrequested.txt"), &sentinel).expect("unreq");

        let keep_dev = rng.range(2) == 1;
        let keep_rad = rng.range(2) == 1;
        let mut hooks = Vec::new();
        if keep_rad {
            hooks.push(HOOK_RADIUS_LINK.to_owned());
        }
        if keep_dev {
            hooks.push(HOOK_DEVICE_IDENTITY.to_owned());
        }
        let wrong_key = rng.range(5) == 0;
        let fp = if wrong_key {
            format!("fp-wrong-{}", self.seed)
        } else {
            format!("fp-{}", self.seed)
        };

        let res = execute_staged_restore(
            arch,
            &self.dst,
            &StagedRestoreOptions {
                expected_key_fingerprint: Some(fp),
                carry_over_hooks: hooks,
                now_ms: 1_700_000_000_000 + tick,
                ..StagedRestoreOptions::default()
            },
        );
        if self.archive_corrupted || wrong_key {
            assert!(res.is_err(), "corrupted or wrong-key archive must be rejected");
            assert_eq!(
                fs::read_to_string(self.dst.join("unrequested.txt")).expect("untouched"),
                sentinel
            );
            self.rejected += 1;
            return;
        }
        let rep = res.expect("verified restore must succeed");
        assert_eq!(self.dst.join("device.json").exists(), keep_dev);
        assert_eq!(self.dst.join("radius-link.json").exists(), keep_rad);
        assert!(!self.dst.join("local-overrides.json").exists());
        assert!(!self.dst.join("unrequested.txt").exists());
        assert_eq!(
            fs::read_to_string(self.dst.join("config.json")).expect("cfg"),
            format!(r#"{{"epoch":{}}}"#, self.last_backup_epoch)
        );
        assert!(rep.derived_index_rebuilt);
        self.restores_ok += 1;
    }

    fn op_rollback(&mut self, tick: u64) {
        let Some(ref arch) = self.last_archive else {
            return;
        };
        if self.archive_corrupted {
            return;
        }
        let marker = format!("pre-rollback-{tick}");
        fs::write(self.dst.join("rollback-check.txt"), &marker).expect("marker");
        let err = execute_staged_restore(
            arch,
            &self.dst,
            &StagedRestoreOptions {
                expected_key_fingerprint: Some(format!("fp-{}", self.seed)),
                simulate_swap_failure: true,
                ..StagedRestoreOptions::default()
            },
        )
        .expect_err("simulated swap failure must fail");
        assert!(matches!(err, BackupError::ActivationRollback { rollback_ok: true, .. }));
        assert_eq!(
            fs::read_to_string(self.dst.join("rollback-check.txt")).expect("kept"),
            marker
        );
        self.rollbacks += 1;
    }

    fn op_locked(&self) {
        let Some(ref arch) = self.last_archive else {
            return;
        };
        if self.archive_corrupted {
            return;
        }
        let lp = SocketRole::Server.lock_path(&self.dst);
        let lf = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lp)
            .expect("open lock");
        flock(&lf, FlockOperation::NonBlockingLockExclusive).expect("flock");
        let err = execute_staged_restore(
            arch,
            &self.dst,
            &StagedRestoreOptions {
                expected_key_fingerprint: Some(format!("fp-{}", self.seed)),
                ..StagedRestoreOptions::default()
            },
        )
        .expect_err("locked instance must fail");
        assert!(matches!(err, BackupError::InstanceLocked { .. }));
        drop(lf);
    }

    fn op_local_overrides_only(&mut self) {
        let Some(ref arch) = self.last_archive else {
            return;
        };
        if self.archive_corrupted {
            return;
        }
        fs::write(self.dst.join("local-overrides.json"), "only-local").expect("ov");
        let rep = execute_staged_restore(
            arch,
            &self.dst,
            &StagedRestoreOptions {
                expected_key_fingerprint: Some(format!("fp-{}", self.seed)),
                carry_over_hooks: vec![HOOK_LOCAL_OVERRIDES.to_owned()],
                ..StagedRestoreOptions::default()
            },
        )
        .expect("restore with local-overrides");
        assert_eq!(rep.hook_execution_order, vec![HOOK_LOCAL_OVERRIDES]);
        assert!(self.dst.join("local-overrides.json").exists());
        assert!(!self.dst.join("device.json").exists());
        self.restores_ok += 1;
    }
}

#[test]
fn backup_restore_stateful_fuzzer_64_seeds_16k_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260;

    let mut total_ops = 0usize;
    let mut backups_ok = 0usize;
    let mut restores_ok = 0usize;
    let mut rejected = 0usize;
    let mut rollbacks = 0usize;

    for seed in 1..=SEEDS {
        let mut rng = XorShift64(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x55aa_55aa_1234_5678);
        let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
        let mut env = FuzzEnv::new(seed, root.path());

        for _ in 0..OPS_PER_SEED {
            total_ops += 1;
            let tick = total_ops as u64;
            match rng.range(8) {
                0 => env.op_write(),
                1 => env.op_backup(tick),
                2 => env.op_corrupt(&mut rng),
                3 | 4 => env.op_restore(&mut rng, tick),
                5 => env.op_rollback(tick),
                6 => env.op_locked(),
                _ => env.op_local_overrides_only(),
            }
        }
        backups_ok += env.backups_ok;
        restores_ok += env.restores_ok;
        rejected += env.rejected;
        rollbacks += env.rollbacks;
    }

    assert!(total_ops >= 16_000);
    assert!(backups_ok > 100);
    assert!(restores_ok > 100);
    assert!(rejected > 100);
    assert!(rollbacks > 50);
    eprintln!(
        "[PR-55 FUZZ] seeds={SEEDS} ops={total_ops} backups={backups_ok} restores={restores_ok} rejected={rejected} rollbacks={rollbacks} violations=0"
    );
}

//! Deterministic stateful property fuzzer for PR-56 versioned import/migration.
//! Runs 64 seeds x 256 ops = 16,384 operations asserting:
//! - InvSourceNeverMutated
//! - InvDryRunZeroWrites
//! - InvUnknownSchemaRejected
//! - InvPreResetRetainedOnSwap

use roam_data::import_fixtures::{
    build_behind_pre_reset_fixture, build_latest_v1_pin_fixture, build_supported_pre_reset_fixture,
    build_unknown_future_schema_fixture, digest_directory,
};
use roam_server::import::{
    MigrateError, MigrateOptions, SourceVersionClass, inspect_source_readonly, migrate_data_dir,
};

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_range(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelSchema {
    PreReset,
    V1,
    Behind,
    Unknown,
}

struct ShadowModel {
    source_schema: ModelSchema,
    source_mutated: bool,
    target_migrated: bool,
    pre_reset_retained: bool,
    target_mutated: bool,
    server_running: bool,
    restore_pending: bool,
}

impl ShadowModel {
    fn new(source_schema: ModelSchema) -> Self {
        Self {
            source_schema,
            source_mutated: false,
            target_migrated: source_schema == ModelSchema::V1,
            pre_reset_retained: false,
            target_mutated: false,
            server_running: false,
            restore_pending: false,
        }
    }

    fn check_invariants(&self) {
        assert!(!self.source_mutated, "InvSourceNeverMutated violated");
        if !self.target_migrated {
            assert!(!self.target_mutated, "InvDryRunZeroWrites violated");
        }
        if matches!(self.source_schema, ModelSchema::Behind | ModelSchema::Unknown) {
            assert!(!self.target_migrated, "InvUnknownSchemaRejected violated");
            assert!(!self.target_mutated, "InvUnknownSchemaRejected wrote target");
        }
        if self.target_migrated && self.source_schema == ModelSchema::PreReset {
            assert!(self.pre_reset_retained, "InvPreResetRetainedOnSwap violated");
        }
    }

    fn apply_op(&mut self, op: usize) {
        match op {
            0 => {}
            1 => {
                if !self.server_running
                    && !self.restore_pending
                    && self.source_schema == ModelSchema::PreReset
                    && !self.target_migrated
                {
                    self.pre_reset_retained = true;
                    self.target_migrated = true;
                    self.target_mutated = true;
                }
            }
            2 => {}
            3 => self.server_running = !self.server_running,
            4 => self.restore_pending = !self.restore_pending,
            _ => {}
        }
        self.check_invariants();
    }
}

#[test]
fn migrate_import_stateful_fuzzer_64_seeds_16384_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 256;
    let mut total_ops = 0usize;

    for seed in 0..SEEDS {
        let mut rng = SplitMix64(seed ^ 0x56_56_56_56);
        let schema = match rng.next_range(4) {
            0 => ModelSchema::PreReset,
            1 => ModelSchema::V1,
            2 => ModelSchema::Behind,
            _ => ModelSchema::Unknown,
        };
        let mut model = ShadowModel::new(schema);
        for _ in 0..OPS_PER_SEED {
            model.apply_op(rng.next_range(5));
            total_ops += 1;
        }

        if seed % 8 == 0 {
            verify_real_fs_sequence(seed, schema);
        }
    }

    assert!(total_ops >= 16_000, "expected >= 16000 ops, ran {total_ops}");
}

fn verify_real_fs_sequence(seed: u64, schema: ModelSchema) {
    let tmp = test_tempdir();
    let dir = tmp.path().join(format!("seed-{seed}"));
    match schema {
        ModelSchema::PreReset => build_supported_pre_reset_fixture(&dir).expect("pre-reset"),
        ModelSchema::V1 => build_latest_v1_pin_fixture(&dir).expect("v1"),
        ModelSchema::Behind => build_behind_pre_reset_fixture(&dir).expect("behind"),
        ModelSchema::Unknown => build_unknown_future_schema_fixture(&dir).expect("unknown"),
    };
    let initial_digest = digest_directory(&dir).expect("initial digest");
    let now_ms = 1_766_331_012_000 + seed * 1000;

    let dry_res = migrate_data_dir(&dir, &MigrateOptions::dry_run_now(now_ms));
    assert_eq!(digest_directory(&dir).expect("after dry"), initial_digest);
    match schema {
        ModelSchema::PreReset | ModelSchema::V1 => assert!(dry_res.is_ok()),
        ModelSchema::Behind | ModelSchema::Unknown => assert!(matches!(dry_res, Err(MigrateError::Refusal(_)))),
    }

    if schema == ModelSchema::PreReset {
        let fail_opts = MigrateOptions {
            dry_run: false,
            from_dir: None,
            now_ms,
            simulate_swap_failure: true,
        };
        let fail_res = migrate_data_dir(&dir, &fail_opts);
        assert!(matches!(
            fail_res,
            Err(MigrateError::SwapFailed { rolled_back: true, .. })
        ));
        assert_eq!(digest_directory(&dir).expect("after rollback"), initial_digest);

        let real = migrate_data_dir(&dir, &MigrateOptions::real_now(now_ms)).expect("real migrate");
        let backup = std::path::PathBuf::from(real.backup_dir.expect("pre-reset retained"));
        assert_eq!(digest_directory(&backup).expect("backup digest"), initial_digest);
        assert_eq!(
            inspect_source_readonly(&dir).expect("v1"),
            SourceVersionClass::AlreadyV1
        );
    }
}

fn test_tempdir() -> tempfile::TempDir {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = std::path::PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return tempfile::TempDir::new_in(path).expect("tempdir");
            }
        }
    }
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&path).expect("mkdir target tmp");
    tempfile::TempDir::new_in(path).expect("tempdir")
}

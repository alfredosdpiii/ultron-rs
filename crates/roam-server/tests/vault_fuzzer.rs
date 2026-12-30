use roam_core::id::{SecretId, ThingId};
use roam_core::vault::{SecretKey, VaultErrorCode, recovery_key_bytes, recovery_key_text};
use roam_server::vault::{
    FileVaultBackend, InMemoryKeychainDriver, MigrationFaultHook, OsKeychainBackend, SecretVault, VaultBackend,
    VaultBackendKind, VaultHealthSnapshot,
};
use rustix::fs::{Mode, chmod};
use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

#[derive(Default)]
struct FuzzStats {
    total_ops: usize,
    migrations_ok: usize,
    migrations_aborted: usize,
    tamper_checks: usize,
}

struct FuzzRun {
    seed: u64,
    rng: Rng,
    vault: SecretVault,
    file_backend: Arc<FileVaultBackend>,
    kc_driver: Arc<InMemoryKeychainDriver>,
    model: BTreeMap<SecretId, (ThingId, Vec<u8>)>,
    locked: bool,
    vault_seq: usize,
}

fn thing_id(s: &str) -> ThingId {
    ThingId::try_from(s).expect("valid thing id")
}

fn assert_no_plaintext_leak(snap: &VaultHealthSnapshot, model: &BTreeMap<SecretId, (ThingId, Vec<u8>)>) {
    let snap_json = serde_json::to_string(snap).expect("json");
    for (_, val) in model.values() {
        if val.len() < 12 {
            continue;
        }
        if let Ok(s) = std::str::from_utf8(val) {
            assert!(!snap_json.contains(s), "plaintext leaked in snapshot");
        }
    }
}

fn fuzz_migrate(run: &mut FuzzRun, stats: &mut FuzzStats) {
    let (before_vlt, before_kind, _) = run.vault.active_vault().expect("active");
    let target_kind = if before_kind == VaultBackendKind::File {
        VaultBackendKind::OsKeychain
    } else {
        VaultBackendKind::File
    };
    run.vault_seq += 1;
    let target_vlt = thing_id(&format!("vlt_f_{}_{}", run.seed, run.vault_seq));
    let fault_mode = run.rng.gen_range(4);
    let hook = match fault_mode {
        1 => MigrationFaultHook::FailAfterCopyBeforeVerify,
        2 => MigrationFaultHook::FailAfterVerifyBeforeFlip,
        _ => MigrationFaultHook::None,
    };
    let unavail = fault_mode == 3 && target_kind == VaultBackendKind::OsKeychain;
    run.kc_driver.set_available(!unavail);
    run.vault.set_fault_hook(hook).expect("set hook");

    let res = run.vault.migrate(target_kind, &target_vlt);
    run.vault.set_fault_hook(MigrationFaultHook::None).expect("clear hook");
    run.kc_driver.set_available(true);

    if run.locked {
        assert_eq!(res.expect_err("locked migrate").code, VaultErrorCode::Locked);
    } else if hook != MigrationFaultHook::None || unavail {
        assert!(res.is_err(), "faulted/unavail migration must fail");
        stats.migrations_aborted += 1;
        let (after_vlt, after_kind, _) = run.vault.active_vault().expect("active");
        assert_eq!(after_vlt, before_vlt, "failed migration must keep source vault");
        assert_eq!(after_kind, before_kind, "failed migration must keep source kind");
    } else {
        let rep = res.expect("clean migration must succeed");
        stats.migrations_ok += 1;
        assert_eq!(rep.rows_migrated, run.model.len());
        assert_eq!(rep.to_vault, target_vlt);
    }
}

fn run_fuzz_step(run: &mut FuzzRun, step: usize, stats: &mut FuzzStats) {
    stats.total_ops += 1;
    match run.rng.gen_range(10) {
        0..=2 => {
            let thg = thing_id(&format!("thg_fuzz_{}", run.rng.gen_range(5)));
            let len = run.rng.gen_range(64);
            let mut val = vec![0u8; len];
            for b in &mut val {
                *b = (run.rng.next_u64() & 0x7f) as u8 | 0x20;
            }
            let res = run.vault.put(&thg, &val);
            if run.locked {
                assert_eq!(res.expect_err("locked put").code, VaultErrorCode::Locked);
            } else {
                run.model.insert(res.expect("put"), (thg, val));
            }
        }
        3..=4 => {
            let Some((tok, (thg, expected))) = run.model.iter().nth(run.rng.gen_range(run.model.len().max(1))) else {
                return;
            };
            let res = run.vault.lease(thg, tok);
            if run.locked {
                assert_eq!(res.expect_err("locked lease").code, VaultErrorCode::Locked);
            } else {
                assert_eq!(res.expect("lease").expose(), expected.as_slice());
            }
        }
        5 => {
            let Some(tok) = run.model.keys().nth(run.rng.gen_range(run.model.len().max(1))).cloned() else {
                return;
            };
            let thg = run.model[&tok].0.clone();
            let res = run.vault.delete(&thg, &tok);
            if run.locked {
                assert_eq!(res.expect_err("locked delete").code, VaultErrorCode::Locked);
            } else {
                res.expect("delete");
                run.model.remove(&tok);
            }
        }
        6 => fuzz_migrate(run, stats),
        7 => {
            if run.locked {
                run.vault.unlock().expect("unlock");
                run.locked = false;
            } else {
                run.vault.lock().expect("lock");
                run.locked = true;
            }
        }
        8 => {
            let (active_vlt, active_kind, active_fp) = run.vault.active_vault().expect("active");
            if active_kind != VaultBackendKind::File || run.locked {
                return;
            }
            let key_path = run.file_backend.key_path(&active_vlt);
            let saved_key = run.file_backend.load_key(&active_vlt, &active_fp).expect("load");
            let rec_text = recovery_key_text(&saved_key);

            chmod(&key_path, Mode::from_raw_mode(0o644)).expect("chmod 644");
            assert_eq!(
                run.file_backend
                    .load_key(&active_vlt, &active_fp)
                    .expect_err("tamper")
                    .code,
                VaultErrorCode::PermissionsChanged
            );
            chmod(&key_path, Mode::from_raw_mode(0o600)).expect("restore 600");

            let wrong = SecretKey::generate().expect("wrong key");
            assert_eq!(
                run.file_backend
                    .restore_key(&active_vlt, &active_fp, &wrong)
                    .expect_err("wrong")
                    .code,
                VaultErrorCode::RecoveryKeyWrong
            );
            let decoded = recovery_key_bytes(&rec_text).expect("decode");
            assert!(decoded.ct_eq(&saved_key));
            stats.tamper_checks += 1;
        }
        _ => {
            let snap = run.vault.health_snapshot().expect("snapshot");
            assert_eq!(snap.secret_refs.len(), run.model.len());
            if step % 25 == 0 {
                assert_no_plaintext_leak(&snap, &run.model);
            }
        }
    }
}

#[test]
fn stateful_property_fuzzer_64_seeds_16000_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 250;
    let mut stats = FuzzStats::default();

    for seed in 1..=SEEDS {
        let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
        let data_dir = tmp.path().join("fuzz-data");
        fs::create_dir_all(&data_dir).expect("mkdir");
        let file_backend = Arc::new(FileVaultBackend::new(&data_dir));
        let kc_driver = Arc::new(InMemoryKeychainDriver::new(true));
        let kc_backend = Arc::new(OsKeychainBackend::with_driver(kc_driver.clone()));

        let initial_vault = thing_id(&format!("vlt_f_{seed}_0"));
        let vault = SecretVault::open_in_memory(file_backend.clone(), &initial_vault).expect("open");
        vault.register_backend(kc_backend).expect("register kc");

        let mut run = FuzzRun {
            seed,
            rng: Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5_5A5A),
            vault,
            file_backend,
            kc_driver,
            model: BTreeMap::new(),
            locked: false,
            vault_seq: 0,
        };

        for step in 0..OPS_PER_SEED {
            run_fuzz_step(&mut run, step, &mut stats);
        }

        if run.locked {
            run.vault.unlock().expect("final unlock");
        }
        for (tok, (thg, expected)) in &run.model {
            let lease = run.vault.lease(thg, tok).expect("final lease");
            assert_eq!(lease.expose(), expected.as_slice());
        }
    }

    assert!(stats.total_ops >= 15_000, "fuzzer must run >= 15,000 ops");
    println!(
        "VAULT_FUZZER_SUMMARY={}",
        serde_json::json!({
            "seeds": SEEDS,
            "total_ops": stats.total_ops,
            "migrations_ok": stats.migrations_ok,
            "migrations_aborted": stats.migrations_aborted,
            "tamper_and_recovery_checks": stats.tamper_checks,
        })
    );
}

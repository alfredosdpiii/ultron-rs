use roam_core::id::{SecretId, ThingId};
use roam_core::ports::secrets::MAX_SECRET_VALUE_BYTES;
use roam_core::vault::{
    EncryptedPayload, SealedPayload, SecretKey, ValueBinding, VaultErrorCode, decrypt_row, encrypt_row,
    recovery_key_bytes, recovery_key_text, seal_value, unseal_value,
};
use roam_server::vault::{
    FileVaultBackend, InMemoryKeychainDriver, MigrationFaultHook, OsKeychainBackend, SecretVault, VaultBackend,
    VaultBackendKind, VaultHealthState, is_backup_excluded,
};
use rustix::fs::{Mode, chmod};
use serde::Deserialize;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Instant;
use tempfile::TempDir;

#[derive(Deserialize)]
struct UpstreamVectors {
    recovery_keys: Vec<RecoveryVector>,
    row_vectors: Vec<RowVector>,
    sealed_vectors: Vec<SealedVector>,
}

#[derive(Deserialize)]
struct RecoveryVector {
    key_hex: String,
    fingerprint: String,
    recovery_text: String,
}

#[derive(Deserialize)]
struct RowVector {
    key_hex: String,
    token: String,
    thing: String,
    vault: String,
    plaintext_utf8: String,
    nonce: String,
    ciphertext: String,
    tag: String,
}

#[derive(Deserialize)]
struct SealedVector {
    key_hex: String,
    vault: String,
    plaintext_utf8: String,
    nonce: String,
    ciphertext: String,
    tag: String,
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0);
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn thing_id(s: &str) -> ThingId {
    ThingId::try_from(s).expect("valid thing id")
}

fn temp_data_dir(name: &str) -> (TempDir, PathBuf) {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let data_dir = tmp.path().join(name);
    fs::create_dir_all(&data_dir).expect("mkdir");
    (tmp, data_dir)
}

fn load_upstream_vectors() -> UpstreamVectors {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("../roam-core/testdata/vault/upstream_vectors.json");
    let raw = fs::read_to_string(&path).expect("read upstream_vectors.json");
    serde_json::from_str(&raw).expect("parse upstream_vectors.json")
}

#[test]
fn node_aes_256_gcm_and_crockford_recovery_vectors_match_upstream() {
    let vectors = load_upstream_vectors();

    for rv in &vectors.recovery_keys {
        let key_bytes = hex_to_bytes(&rv.key_hex);
        let key = SecretKey::from_slice(&key_bytes).expect("32-byte key");
        assert_eq!(key.fingerprint(), rv.fingerprint, "SHA-256 fingerprint must match Node");
        assert_eq!(
            recovery_key_text(&key),
            rv.recovery_text,
            "Crockford Base32 text must match upstream recovery-key.ts"
        );
        let decoded = recovery_key_bytes(&rv.recovery_text).expect("decode canonical text");
        assert!(decoded.ct_eq(&key), "decoded key bytes must match original");

        let noisy = rv
            .recovery_text
            .to_lowercase()
            .replace('1', "i")
            .replace('0', "O")
            .replace(
                '-', " 
 ",
            );
        let decoded_noisy = recovery_key_bytes(&noisy).expect("decode look-alike text");
        assert!(
            decoded_noisy.ct_eq(&key),
            "Crockford look-alikes must decode identically"
        );
    }

    let mut bad_trailing = vectors.recovery_keys[0].recovery_text.clone();
    bad_trailing.pop();
    bad_trailing.push('1');
    let err = recovery_key_bytes(&bad_trailing).expect_err("non-zero trailing 4 bits must fail");
    assert_eq!(err.code, VaultErrorCode::RecoveryKeyWrong);

    for row in &vectors.row_vectors {
        let key = SecretKey::from_slice(&hex_to_bytes(&row.key_hex)).expect("key");
        let binding = ValueBinding {
            token: row.token.clone(),
            thing: thing_id(&row.thing),
            vault: thing_id(&row.vault),
        };
        let payload = EncryptedPayload {
            nonce: row.nonce.clone(),
            ciphertext: row.ciphertext.clone(),
            tag: row.tag.clone(),
        };
        let lease = decrypt_row(&binding, &payload, &key).expect("decrypt Node row vector");
        assert_eq!(lease.expose_str().expect("utf8"), row.plaintext_utf8);

        let wrong_binding = ValueBinding {
            vault: thing_id("vlt_other99"),
            ..binding.clone()
        };
        let err = decrypt_row(&wrong_binding, &payload, &key).expect_err("wrong AAD must fail");
        assert_eq!(err.code, VaultErrorCode::ItemUnreadable);

        let nonce_raw = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, row.nonce.as_bytes())
            .expect("decode nonce");
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&nonce_raw);
        let re_enc = encrypt_row(&binding, row.plaintext_utf8.as_bytes(), &key, Some(nonce))
            .expect("re-encrypt with fixed nonce");
        assert_eq!(re_enc.ciphertext, row.ciphertext);
        assert_eq!(re_enc.tag, row.tag);
    }

    for sv in &vectors.sealed_vectors {
        let key = SecretKey::from_slice(&hex_to_bytes(&sv.key_hex)).expect("key");
        let sealed = SealedPayload {
            vault: thing_id(&sv.vault),
            nonce: sv.nonce.clone(),
            ciphertext: sv.ciphertext.clone(),
            tag: sv.tag.clone(),
        };
        let lease = unseal_value(&sealed, &key).expect("unseal Node sealed vector");
        assert_eq!(lease.expose_str().expect("utf8"), sv.plaintext_utf8);

        let nonce_raw = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, sv.nonce.as_bytes())
            .expect("decode nonce");
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&nonce_raw);
        let re_sealed = seal_value(&sealed.vault, sv.plaintext_utf8.as_bytes(), &key, Some(nonce))
            .expect("re-seal with fixed nonce");
        assert_eq!(re_sealed.ciphertext, sv.ciphertext);
        assert_eq!(re_sealed.tag, sv.tag);
    }
}

#[test]
fn secret_value_size_limit_enforced_at_exact_boundary() {
    let (_tmp, data_dir) = temp_data_dir("size-data");
    let file_backend = Arc::new(FileVaultBackend::new(&data_dir));
    let vault = SecretVault::open_in_memory(file_backend, &thing_id("vlt_size")).expect("open");
    let thing = thing_id("thg_size");

    let max_val = vec![0x5Au8; MAX_SECRET_VALUE_BYTES];
    let token = vault
        .put(&thing, &max_val)
        .expect("exact MAX_SECRET_VALUE_BYTES must succeed");
    assert_eq!(vault.lease(&thing, &token).expect("lease").expose(), max_val.as_slice());

    let too_big = vec![0x5Au8; MAX_SECRET_VALUE_BYTES + 1];
    let err = vault.put(&thing, &too_big).expect_err("MAX+1 must be rejected");
    assert_eq!(err.code, VaultErrorCode::TooLarge);
}

#[test]
fn crash_between_copy_and_verify_or_before_flip_keeps_source_authoritative() {
    let (_tmp, data_dir) = temp_data_dir("crash-data");
    let db_path = data_dir.join("secrets.sqlite3");

    let file_backend = Arc::new(FileVaultBackend::new(&data_dir));
    let keychain_backend = Arc::new(OsKeychainBackend::with_driver(Arc::new(InMemoryKeychainDriver::new(
        true,
    ))));

    let src_vault = thing_id("vlt_file_src");
    let dst_vault = thing_id("vlt_kc_dst");
    let thing = thing_id("thg_canary");

    let vault = SecretVault::open(&db_path, file_backend.clone(), &src_vault).expect("open");
    vault.register_backend(keychain_backend.clone()).expect("register kc");
    let tok1 = vault.put(&thing, b"canary-one").expect("put1");
    let tok2 = vault.put(&thing, b"canary-two").expect("put2");

    vault
        .set_fault_hook(MigrationFaultHook::FailAfterCopyBeforeVerify)
        .expect("arm copy-verify fault hook");
    let err = vault
        .migrate(VaultBackendKind::OsKeychain, &dst_vault)
        .expect_err("injected crash between copy and verify must fail migration");
    assert_eq!(err.code, VaultErrorCode::VaultFailed);

    assert_eq!(
        vault.active_vault().expect("active").0,
        src_vault,
        "source vault must remain authoritative after copy-verify fault"
    );
    assert_eq!(vault.lease(&thing, &tok1).expect("lease1").expose(), b"canary-one");
    assert_eq!(vault.lease(&thing, &tok2).expect("lease2").expose(), b"canary-two");
    drop(vault);

    let reopened = SecretVault::open(&db_path, file_backend, &src_vault).expect("reopen after crash");
    reopened
        .register_backend(keychain_backend)
        .expect("re-register kc after crash");
    let snap = reopened.health_snapshot().expect("snapshot after restart");
    assert_eq!(snap.active_vault, src_vault);
    assert_eq!(snap.active_kind, VaultBackendKind::File);
    assert!(snap.pending_migration.is_none(), "restart must clear aborted staging");
    assert_eq!(
        reopened.lease(&thing, &tok1).expect("lease1 after restart").expose(),
        b"canary-one"
    );

    reopened
        .set_fault_hook(MigrationFaultHook::FailAfterVerifyBeforeFlip)
        .expect("arm verify-flip fault hook");
    assert!(
        reopened.migrate(VaultBackendKind::OsKeychain, &dst_vault).is_err(),
        "injected crash before flip must fail migration"
    );
    let (active_after, kind_after, _) = reopened.active_vault().expect("active after second fault");
    assert_eq!(active_after, src_vault);
    assert_eq!(kind_after, VaultBackendKind::File);
    assert_eq!(reopened.lease(&thing, &tok2).expect("lease2").expose(), b"canary-two");
}

#[test]
fn unavailable_keychain_leaves_file_vault_authoritative() {
    let (_tmp, data_dir) = temp_data_dir("unavail-data");
    let file_backend = Arc::new(FileVaultBackend::new(&data_dir));
    let unavailable_kc = Arc::new(OsKeychainBackend::with_driver(Arc::new(InMemoryKeychainDriver::new(
        false,
    ))));

    let src_vault = thing_id("vlt_file_only");
    let dst_vault = thing_id("vlt_kc_unavail");
    let thing = thing_id("thg_unavail");

    let vault = SecretVault::open_in_memory(file_backend, &src_vault).expect("open");
    vault.register_backend(unavailable_kc).expect("register");
    let tok = vault.put(&thing, b"stay-on-file").expect("put");

    let err = vault
        .migrate(VaultBackendKind::OsKeychain, &dst_vault)
        .expect_err("unavailable keychain must refuse migration");
    assert_eq!(err.code, VaultErrorCode::Unavailable);

    let (active_id, active_kind, _) = vault.active_vault().expect("active");
    assert_eq!(active_id, src_vault);
    assert_eq!(active_kind, VaultBackendKind::File);
    assert_eq!(vault.lease(&thing, &tok).expect("lease").expose(), b"stay-on-file");
}

#[test]
fn posix_permission_tampering_locked_startup_and_recovery_restore() {
    let (tmp, data_dir) = temp_data_dir("posix-data");
    let db_path = data_dir.join("secrets.sqlite3");
    let vault_id = thing_id("vlt_posix");
    let thing = thing_id("thg_posix");

    let file_backend = Arc::new(FileVaultBackend::new(&data_dir));
    let vault = SecretVault::open(&db_path, file_backend.clone(), &vault_id).expect("open");
    let (_, _, fp) = vault.active_vault().expect("active");
    let tok = vault.put(&thing, b"posix-protected-secret").expect("put");

    let key = file_backend.load_key(&vault_id, &fp).expect("load key");
    let recovery = recovery_key_text(&key);
    let key_path = file_backend.key_path(&vault_id);
    let key_dir = key_path.parent().expect("key dir").to_path_buf();
    drop(vault);

    chmod(&key_path, Mode::from_raw_mode(0o644)).expect("chmod 644");
    let err = file_backend
        .load_key(&vault_id, &fp)
        .expect_err("0644 key file must be refused");
    assert_eq!(err.code, VaultErrorCode::PermissionsChanged);

    let locked_vault = SecretVault::open(&db_path, file_backend.clone(), &vault_id).expect("open locked");
    let snap = locked_vault.health_snapshot().expect("snapshot");
    assert!(snap.locked, "vault must boot locked when key permissions are tampered");
    assert_eq!(snap.health, VaultHealthState::PermissionsChanged);
    assert_eq!(
        locked_vault.lease(&thing, &tok).expect_err("locked lease").code,
        VaultErrorCode::Locked
    );

    chmod(&key_path, Mode::from_raw_mode(0o600)).expect("chmod 600");
    chmod(&key_dir, Mode::from_raw_mode(0o755)).expect("chmod 755");
    assert_eq!(
        file_backend.load_key(&vault_id, &fp).expect_err("0755 dir").code,
        VaultErrorCode::PermissionsChanged
    );
    chmod(&key_dir, Mode::from_raw_mode(0o700)).expect("chmod 700");

    fs::remove_file(&key_path).expect("rm key");
    let decoy = tmp.path().join("decoy");
    fs::write(&decoy, b"decoy").expect("write decoy");
    symlink(&decoy, &key_path).expect("symlink");
    assert_eq!(
        file_backend.load_key(&vault_id, &fp).expect_err("symlink key").code,
        VaultErrorCode::PermissionsChanged
    );
    fs::remove_file(&key_path).expect("rm symlink");

    let wrong_key = SecretKey::generate().expect("random wrong key");
    let wrong_err = file_backend
        .restore_key(&vault_id, &fp, &wrong_key)
        .expect_err("wrong recovery key must fail");
    assert_eq!(wrong_err.code, VaultErrorCode::RecoveryKeyWrong);
    assert!(!key_path.exists(), "wrong recovery key must not write key file");

    let restored = recovery_key_bytes(&recovery).expect("decode recovery");
    file_backend
        .restore_key(&vault_id, &fp, &restored)
        .expect("restore valid key");
    locked_vault.unlock().expect("unlock after restore");
    assert_eq!(
        locked_vault.lease(&thing, &tok).expect("lease after restore").expose(),
        b"posix-protected-secret"
    );
}

#[test]
fn concurrent_reads_redaction_and_backup_exclusion() {
    let (_tmp, data_dir) = temp_data_dir("conc-data");
    let file_backend = Arc::new(FileVaultBackend::new(&data_dir));
    let vault_id = thing_id("vlt_conc");
    let thing = thing_id("thg_conc");
    let secret_str = "ultra-sensitive-canary-do-not-leak-9911";

    let vault = Arc::new(SecretVault::open_in_memory(file_backend.clone(), &vault_id).expect("open"));
    let tok = vault.put(&thing, secret_str.as_bytes()).expect("put");

    let lease = vault.lease(&thing, &tok).expect("lease");
    let lease_dbg = format!("{lease:?}");
    let lease_disp = format!("{lease}");
    assert!(!lease_dbg.contains(secret_str), "Debug must redact plaintext");
    assert!(lease_dbg.contains("[REDACTED]"));
    assert_eq!(lease_disp, "[REDACTED]");

    let (_, _, fp) = vault.active_vault().expect("active");
    let raw_key = file_backend.load_key(&vault_id, &fp).expect("load key");
    assert_eq!(format!("{raw_key:?}"), "SecretKey([REDACTED])");

    let snap = vault.health_snapshot().expect("snapshot");
    let snap_json = serde_json::to_string(&snap).expect("serialize snapshot");
    assert!(
        !snap_json.contains(secret_str),
        "health snapshot must never contain plaintext"
    );
    assert_eq!(snap.secret_refs.len(), 1);
    assert_eq!(snap.secret_refs[0].token, tok);

    let key_path = file_backend.key_path(&vault_id);
    assert!(
        is_backup_excluded(&data_dir, &key_path),
        "key file must be excluded from backups"
    );
    assert!(is_backup_excluded(&data_dir, key_path.parent().expect("dir")));
    assert!(is_backup_excluded(&data_dir, &data_dir.join(".key-abcdef012345")));
    assert!(!is_backup_excluded(&data_dir, &data_dir.join("secrets.sqlite3")));

    let mut handles = Vec::new();
    for _ in 0..8 {
        let v = vault.clone();
        let th = thing.clone();
        let tk: SecretId = tok.clone();
        handles.push(thread::spawn(move || {
            for _ in 0..50 {
                let l = v.lease(&th, &tk).expect("concurrent lease");
                assert_eq!(l.expose_str().expect("utf8"), secret_str);
            }
        }));
    }
    for h in handles {
        h.join().expect("thread join");
    }
}

#[test]
fn live_canary_migrate_round_trip_restart_and_lease_benchmark() {
    let (_tmp, data_dir) = temp_data_dir("roam-live");
    let db_path = data_dir.join("secrets.sqlite3");

    let file_backend = Arc::new(FileVaultBackend::new(&data_dir));
    let keychain_backend = Arc::new(OsKeychainBackend::with_driver(Arc::new(InMemoryKeychainDriver::new(
        true,
    ))));

    let vlt_file_1 = thing_id("vlt_live_file1");
    let vlt_kc = thing_id("vlt_live_kc");
    let vlt_file_2 = thing_id("vlt_live_file2");
    let thing = thing_id("thg_live_consumer");
    let canary = b"live-synthetic-canary-token-pr21";

    let vault = SecretVault::open(&db_path, file_backend.clone(), &vlt_file_1).expect("open");
    vault.register_backend(keychain_backend.clone()).expect("register kc");
    let tok = vault.put(&thing, canary).expect("save canary");
    let sealed = vault.seal(b"external-sealed-canary").expect("seal");

    let rep1 = vault
        .migrate(VaultBackendKind::OsKeychain, &vlt_kc)
        .expect("migrate file -> keychain");
    assert_eq!(rep1.rows_migrated, 1);
    assert_eq!(rep1.to_kind, VaultBackendKind::OsKeychain);
    assert_eq!(vault.lease(&thing, &tok).expect("lease on kc").expose(), canary);

    let rep2 = vault
        .migrate(VaultBackendKind::File, &vlt_file_2)
        .expect("migrate keychain -> file");
    assert_eq!(rep2.rows_migrated, 1);
    assert_eq!(rep2.to_kind, VaultBackendKind::File);
    drop(vault);

    let restarted = SecretVault::open(&db_path, file_backend, &vlt_file_1).expect("restart");
    restarted
        .register_backend(keychain_backend)
        .expect("register kc on restart");
    let (active_id, active_kind, active_fp) = restarted.active_vault().expect("active");
    assert_eq!(active_id, vlt_file_2);
    assert_eq!(active_kind, VaultBackendKind::File);
    assert_eq!(
        restarted.lease(&thing, &tok).expect("lease after restart").expose(),
        canary
    );
    assert_eq!(
        restarted
            .unseal(&sealed)
            .expect("retired key still unseals external backup")
            .expose(),
        b"external-sealed-canary"
    );

    for _ in 0..10 {
        let _ = restarted.lease(&thing, &tok).expect("warmup lease");
    }
    let mut latencies_ms = Vec::with_capacity(100);
    for _ in 0..100 {
        let start = Instant::now();
        let lease = restarted.lease(&thing, &tok).expect("bench lease");
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(lease.expose(), canary);
        latencies_ms.push(elapsed_ms);
    }
    latencies_ms.sort_by(f64::total_cmp);
    let min_ms = latencies_ms[0];
    let p50_ms = latencies_ms[49];
    let p95_ms = latencies_ms[94];
    let p99_ms = latencies_ms[98];
    let max_ms = latencies_ms[99];

    let metrics = serde_json::json!({
        "benchmark": "warm_secret_lease_100",
        "samples": latencies_ms.len(),
        "min_ms": min_ms,
        "p50_ms": p50_ms,
        "p95_ms": p95_ms,
        "p99_ms": p99_ms,
        "max_ms": max_ms,
        "cap_p95_ms": 100.0,
        "active_fingerprint_prefix": &active_fp[..12]
    });
    println!("VAULT_BENCH_METRICS={metrics}");
    assert!(
        p95_ms <= 100.0,
        "warm secret lease p95 {p95_ms:.3} ms exceeded 100.0 ms cap"
    );
}

use crate::vault::backend::{
    PendingMigrationSummary, SecretReference, VaultBackend, VaultBackendKind, VaultHealthSnapshot, VaultHealthState,
};
use roam_core::id::{SecretId, ThingId};
use roam_core::vault::{
    EncryptedPayload, SealedPayload, SecretKey, SecretLease, ValueBinding, VaultError, VaultErrorCode, decrypt_row,
    encrypt_row, seal_value, unseal_value, vault_sha256_hex,
};
use roam_data::sqlite::{SqliteOpenOptions, open_connection, open_memory_connection};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

const VAULT_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS vault_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    active_vault TEXT NOT NULL,
    active_kind TEXT NOT NULL,
    active_fingerprint TEXT NOT NULL,
    pending_target_vault TEXT,
    pending_target_kind TEXT,
    pending_target_fingerprint TEXT,
    migration_stage TEXT
);
CREATE TABLE IF NOT EXISTS vault_keys (
    vault TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    retired INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS secret_values (
    token TEXT PRIMARY KEY,
    thing TEXT NOT NULL,
    vault TEXT NOT NULL,
    nonce TEXT NOT NULL,
    ciphertext TEXT NOT NULL,
    tag TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS secret_migration_staging (
    token TEXT PRIMARY KEY,
    thing TEXT NOT NULL,
    vault TEXT NOT NULL,
    nonce TEXT NOT NULL,
    ciphertext TEXT NOT NULL,
    tag TEXT NOT NULL,
    plaintext_digest TEXT NOT NULL
);
";

/// Deterministic crash-point hook for testing atomic migration safety.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationFaultHook {
    None,
    FailAfterCopyBeforeVerify,
    FailAfterVerifyBeforeFlip,
}

/// Summary returned after an atomic `copy -> verify -> flip -> retire` migration completes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    pub from_vault: ThingId,
    pub to_vault: ThingId,
    pub from_kind: VaultBackendKind,
    pub to_kind: VaultBackendKind,
    pub rows_migrated: usize,
    pub to_fingerprint: String,
}

#[derive(Clone, Debug)]
struct ActiveState {
    vault: ThingId,
    kind: VaultBackendKind,
    fingerprint: String,
    pending: Option<PendingMigrationSummary>,
}

struct StoredRow {
    token: String,
    thing: ThingId,
    vault: ThingId,
    payload: EncryptedPayload,
}

struct StagedRow {
    row: StoredRow,
    plaintext_digest: String,
}

struct MigrationTarget<'a> {
    vault: &'a ThingId,
    kind: &'a VaultBackendKind,
    fingerprint: &'a str,
    key: &'a SecretKey,
}

struct CopiedMigration {
    source: ActiveState,
    dst_backend: Arc<dyn VaultBackend>,
    dst_fp: String,
    expected_rows: usize,
}

struct VaultInner {
    conn: Connection,
    backends: BTreeMap<VaultBackendKind, Arc<dyn VaultBackend>>,
    locked: bool,
    fault_hook: MigrationFaultHook,
}

/// SQLite-backed authenticated secret vault with bounded leases and atomic crash-safe migration.
pub struct SecretVault {
    inner: Mutex<VaultInner>,
}

impl SecretVault {
    /// Opens or initializes a persistent SQLite secret vault at `db_path`.
    /// If the active vault's key is missing or has tampered permissions on boot, opens locked.
    pub fn open(
        db_path: &Path,
        primary_backend: Arc<dyn VaultBackend>,
        initial_vault: &ThingId,
    ) -> Result<Self, VaultError> {
        let conn = open_connection(db_path, &SqliteOpenOptions::default())
            .map_err(|err| VaultError::new(VaultErrorCode::VaultFailed, format!("open db failed: {err}")))?;
        Self::init_with_conn(conn, primary_backend, initial_vault)
    }

    /// Opens an in-memory SQLite secret vault for deterministic testing.
    pub fn open_in_memory(primary_backend: Arc<dyn VaultBackend>, initial_vault: &ThingId) -> Result<Self, VaultError> {
        let conn = open_memory_connection(&SqliteOpenOptions::default())
            .map_err(|err| VaultError::new(VaultErrorCode::VaultFailed, format!("open memory db failed: {err}")))?;
        Self::init_with_conn(conn, primary_backend, initial_vault)
    }

    fn init_with_conn(
        conn: Connection,
        primary_backend: Arc<dyn VaultBackend>,
        initial_vault: &ThingId,
    ) -> Result<Self, VaultError> {
        conn.execute_batch(VAULT_SCHEMA_SQL).map_err(sql_err)?;
        // Discard leftover staging rows from any interrupted migration; source remains authoritative.
        conn.execute("DELETE FROM secret_migration_staging", [])
            .map_err(sql_err)?;

        let mut backends = BTreeMap::new();
        backends.insert(primary_backend.kind(), primary_backend.clone());

        let locked = match load_active_state(&conn)? {
            Some(active) => {
                clear_pending_migration(&conn)?;
                match backends.get(&active.kind) {
                    Some(backend) => backend.load_key(&active.vault, &active.fingerprint).is_err(),
                    None => true,
                }
            }
            None => {
                let fp = primary_backend.provision_key(initial_vault)?;
                let _verified = primary_backend.load_key(initial_vault, &fp)?;
                let kind_name = primary_backend.kind().as_kind_name();
                conn.execute(
                    "INSERT INTO vault_state (id, active_vault, active_kind, active_fingerprint)
                     VALUES (1, ?1, ?2, ?3)",
                    params![initial_vault.as_str(), kind_name, fp],
                )
                .map_err(sql_err)?;
                conn.execute(
                    "INSERT OR REPLACE INTO vault_keys (vault, kind, fingerprint, retired)
                     VALUES (?1, ?2, ?3, 0)",
                    params![initial_vault.as_str(), kind_name, fp],
                )
                .map_err(sql_err)?;
                false
            }
        };

        Ok(Self {
            inner: Mutex::new(VaultInner {
                conn,
                backends,
                locked,
                fault_hook: MigrationFaultHook::None,
            }),
        })
    }

    /// Registers an additional key custody backend (e.g. `OsKeychainBackend` or a plugin vault).
    pub fn register_backend(&self, backend: Arc<dyn VaultBackend>) -> Result<(), VaultError> {
        let mut inner = self.lock_inner()?;
        inner.backends.insert(backend.kind(), backend);
        Ok(())
    }

    /// Configures a deterministic crash point for migration fault-injection testing.
    pub fn set_fault_hook(&self, hook: MigrationFaultHook) -> Result<(), VaultError> {
        let mut inner = self.lock_inner()?;
        inner.fault_hook = hook;
        Ok(())
    }

    /// Seals the vault in memory so all reads/writes are refused until `unlock()` succeeds.
    pub fn lock(&self) -> Result<(), VaultError> {
        let mut inner = self.lock_inner()?;
        inner.locked = true;
        Ok(())
    }

    /// Verifies the active vault key can be loaded and unseals the vault for operations.
    pub fn unlock(&self) -> Result<(), VaultError> {
        let mut inner = self.lock_inner()?;
        let active = require_active_state(&inner.conn)?;
        let backend = require_backend(&inner.backends, &active.kind)?;
        let _key = backend.load_key(&active.vault, &active.fingerprint)?;
        inner.locked = false;
        Ok(())
    }

    /// Returns `(active_vault, active_kind, active_fingerprint)`.
    pub fn active_vault(&self) -> Result<(ThingId, VaultBackendKind, String), VaultError> {
        let inner = self.lock_inner()?;
        let active = require_active_state(&inner.conn)?;
        Ok((active.vault, active.kind, active.fingerprint))
    }

    /// Encrypts and persists `value` for `thing`, returning its fresh opaque `SecretId`.
    pub fn put(&self, thing: &ThingId, value: &[u8]) -> Result<SecretId, VaultError> {
        let inner = self.lock_unlocked()?;
        let active = require_active_state(&inner.conn)?;
        let key = load_key_for(&inner.backends, &active.kind, &active.vault, &active.fingerprint)?;
        let token = generate_secret_id()?;
        let binding = ValueBinding {
            token: token.as_str().to_owned(),
            thing: thing.clone(),
            vault: active.vault.clone(),
        };
        let payload = encrypt_row(&binding, value, &key, None)?;
        inner
            .conn
            .execute(
                "INSERT INTO secret_values (token, thing, vault, nonce, ciphertext, tag)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    token.as_str(),
                    thing.as_str(),
                    active.vault.as_str(),
                    payload.nonce,
                    payload.ciphertext,
                    payload.tag
                ],
            )
            .map_err(sql_err)?;
        Ok(token)
    }

    /// Opens a bounded zeroizing `SecretLease` for `(thing, token)`.
    pub fn lease(&self, thing: &ThingId, token: &SecretId) -> Result<SecretLease, VaultError> {
        let inner = self.lock_unlocked()?;
        let raw = inner
            .conn
            .query_row(
                "SELECT token, thing, vault, nonce, ciphertext, tag
                 FROM secret_values WHERE token = ?1 AND thing = ?2",
                params![token.as_str(), thing.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_err)?
            .ok_or_else(|| VaultError::new(VaultErrorCode::ItemMissing, "secret value is missing"))?;
        let row = parse_stored_row(raw)?;
        let (kind, fp) = lookup_vault_key_meta(&inner.conn, &row.vault)?;
        let key = load_key_for(&inner.backends, &kind, &row.vault, &fp)?;
        let binding = ValueBinding {
            token: row.token,
            thing: row.thing,
            vault: row.vault,
        };
        decrypt_row(&binding, &row.payload, &key)
    }

    /// Deletes the encrypted row for `(thing, token)`.
    pub fn delete(&self, thing: &ThingId, token: &SecretId) -> Result<(), VaultError> {
        let inner = self.lock_unlocked()?;
        let changed = inner
            .conn
            .execute(
                "DELETE FROM secret_values WHERE token = ?1 AND thing = ?2",
                params![token.as_str(), thing.as_str()],
            )
            .map_err(sql_err)?;
        if changed == 0 {
            return Err(VaultError::new(
                VaultErrorCode::ItemMissing,
                "secret value does not exist",
            ));
        }
        Ok(())
    }

    /// Seals an external payload under the active vault key (`["pi.secrets.sealed.v1", vault]`).
    pub fn seal(&self, value: &[u8]) -> Result<SealedPayload, VaultError> {
        let inner = self.lock_unlocked()?;
        let active = require_active_state(&inner.conn)?;
        let key = load_key_for(&inner.backends, &active.kind, &active.vault, &active.fingerprint)?;
        seal_value(&active.vault, value, &key, None)
    }

    /// Unseals an external payload using its registered vault key into a bounded `SecretLease`.
    pub fn unseal(&self, sealed: &SealedPayload) -> Result<SecretLease, VaultError> {
        let inner = self.lock_unlocked()?;
        let (kind, fp) = lookup_vault_key_meta(&inner.conn, &sealed.vault)?;
        let key = load_key_for(&inner.backends, &kind, &sealed.vault, &fp)?;
        unseal_value(sealed, &key)
    }

    /// Publishes vault references, active backend kind, and health ONLY (never plaintext).
    pub fn health_snapshot(&self) -> Result<VaultHealthSnapshot, VaultError> {
        let inner = self.lock_inner()?;
        let active = require_active_state(&inner.conn)?;
        let backend_health = inner
            .backends
            .get(&active.kind)
            .map_or(VaultHealthState::Unavailable, |b| {
                b.health(Some(&active.vault), Some(&active.fingerprint))
            });
        let health = if inner.locked {
            match backend_health {
                VaultHealthState::PermissionsChanged => VaultHealthState::PermissionsChanged,
                VaultHealthState::KeyMissing => VaultHealthState::KeyMissing,
                _ => VaultHealthState::Locked,
            }
        } else if active.pending.is_some() {
            VaultHealthState::MigrationInProgress
        } else {
            backend_health
        };
        let secret_refs = list_secret_refs(&inner.conn)?;
        Ok(VaultHealthSnapshot {
            active_vault: active.vault,
            active_kind: active.kind,
            active_fingerprint: active.fingerprint,
            health,
            locked: inner.locked,
            secret_refs,
            pending_migration: active.pending,
        })
    }

    /// Atomically migrates all secret rows from the active vault to `(target_kind, target_vault)`
    /// via `copy -> verify -> flip -> retire`. Any failure before `flip` leaves source authoritative.
    pub fn migrate(
        &self,
        target_kind: VaultBackendKind,
        target_vault: &ThingId,
    ) -> Result<MigrationReport, VaultError> {
        let mut inner = self.lock_unlocked()?;
        let copied = copy_migration_stage(&mut inner, &target_kind, target_vault)?;
        check_fault_hook(inner.fault_hook, MigrationFaultHook::FailAfterCopyBeforeVerify)?;

        let staged = verify_migration_stage(&inner.conn, &copied, target_vault)?;
        check_fault_hook(inner.fault_hook, MigrationFaultHook::FailAfterVerifyBeforeFlip)?;

        commit_flip_and_retire(
            &mut inner.conn,
            &copied.source.vault,
            target_vault,
            &target_kind,
            &copied.dst_fp,
            &staged,
        )?;
        Ok(MigrationReport {
            from_vault: copied.source.vault,
            to_vault: target_vault.clone(),
            from_kind: copied.source.kind,
            to_kind: target_kind,
            rows_migrated: staged.len(),
            to_fingerprint: copied.dst_fp,
        })
    }

    fn lock_inner(&self) -> Result<MutexGuard<'_, VaultInner>, VaultError> {
        self.inner
            .lock()
            .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "vault mutex poisoned"))
    }

    fn lock_unlocked(&self) -> Result<MutexGuard<'_, VaultInner>, VaultError> {
        let inner = self.lock_inner()?;
        if inner.locked {
            return Err(VaultError::new(VaultErrorCode::Locked, "secret vault is locked"));
        }
        Ok(inner)
    }
}

fn copy_migration_stage(
    inner: &mut VaultInner,
    target_kind: &VaultBackendKind,
    target_vault: &ThingId,
) -> Result<CopiedMigration, VaultError> {
    let source = require_active_state(&inner.conn)?;
    let dst_backend = require_backend(&inner.backends, target_kind)?.clone();
    if dst_backend.health(None, None) == VaultHealthState::Unavailable {
        return Err(VaultError::new(
            VaultErrorCode::Unavailable,
            "destination vault backend is unavailable",
        ));
    }
    let src_key = load_key_for(&inner.backends, &source.kind, &source.vault, &source.fingerprint)?;
    let dst_fp = dst_backend.provision_key(target_vault)?;
    let dst_key = dst_backend.load_key(target_vault, &dst_fp)?;
    let rows = load_all_rows(&inner.conn)?;
    stage_copied_rows(
        &mut inner.conn,
        &rows,
        &src_key,
        &MigrationTarget {
            vault: target_vault,
            kind: target_kind,
            fingerprint: &dst_fp,
            key: &dst_key,
        },
    )?;
    Ok(CopiedMigration {
        source,
        dst_backend,
        dst_fp,
        expected_rows: rows.len(),
    })
}

fn verify_migration_stage(
    conn: &Connection,
    copied: &CopiedMigration,
    target_vault: &ThingId,
) -> Result<Vec<StagedRow>, VaultError> {
    let fresh_dst_key = copied.dst_backend.load_key(target_vault, &copied.dst_fp)?;
    let staged = load_staged_rows(conn)?;
    if staged.len() != copied.expected_rows {
        return Err(VaultError::new(
            VaultErrorCode::VaultFailed,
            "staged row count does not match source row count",
        ));
    }
    for item in &staged {
        if &item.row.vault != target_vault {
            return Err(VaultError::new(
                VaultErrorCode::VaultFailed,
                "staged row vault does not match destination vault",
            ));
        }
        let binding = ValueBinding {
            token: item.row.token.clone(),
            thing: item.row.thing.clone(),
            vault: item.row.vault.clone(),
        };
        let lease = decrypt_row(&binding, &item.row.payload, &fresh_dst_key)?;
        if vault_sha256_hex(lease.expose()) != item.plaintext_digest {
            return Err(VaultError::new(
                VaultErrorCode::ItemUnreadable,
                "verified destination plaintext digest mismatch",
            ));
        }
    }
    Ok(staged)
}

fn check_fault_hook(active: MigrationFaultHook, point: MigrationFaultHook) -> Result<(), VaultError> {
    if active == point {
        return Err(VaultError::new(
            VaultErrorCode::VaultFailed,
            "injected migration fault before flip; source remains authoritative",
        ));
    }
    Ok(())
}

fn sql_err(err: rusqlite::Error) -> VaultError {
    VaultError::new(VaultErrorCode::VaultFailed, format!("sqlite error: {err}"))
}

fn require_backend<'a>(
    backends: &'a BTreeMap<VaultBackendKind, Arc<dyn VaultBackend>>,
    kind: &VaultBackendKind,
) -> Result<&'a Arc<dyn VaultBackend>, VaultError> {
    backends.get(kind).ok_or_else(|| {
        VaultError::new(
            VaultErrorCode::Unavailable,
            format!("vault backend {} is not registered", kind.as_kind_name()),
        )
    })
}

fn load_key_for(
    backends: &BTreeMap<VaultBackendKind, Arc<dyn VaultBackend>>,
    kind: &VaultBackendKind,
    vault: &ThingId,
    fingerprint: &str,
) -> Result<SecretKey, VaultError> {
    let backend = require_backend(backends, kind)?;
    backend.load_key(vault, fingerprint)
}

fn load_active_state(conn: &Connection) -> Result<Option<ActiveState>, VaultError> {
    let row = conn
        .query_row(
            "SELECT active_vault, active_kind, active_fingerprint,
                    pending_target_vault, pending_target_kind, migration_stage
             FROM vault_state WHERE id = 1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()
        .map_err(sql_err)?;

    let Some(r) = row else {
        return Ok(None);
    };
    let vault = ThingId::try_from(r.0.as_str())
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "corrupted active vault id"))?;
    let pending = match (r.3, r.4, r.5) {
        (Some(pv), Some(pk), Some(stage)) => Some(PendingMigrationSummary {
            target_vault: ThingId::try_from(pv.as_str())
                .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "corrupted pending vault id"))?,
            target_kind: VaultBackendKind::from_kind_name(&pk),
            stage,
        }),
        _ => None,
    };
    Ok(Some(ActiveState {
        vault,
        kind: VaultBackendKind::from_kind_name(&r.1),
        fingerprint: r.2,
        pending,
    }))
}

fn require_active_state(conn: &Connection) -> Result<ActiveState, VaultError> {
    load_active_state(conn)?
        .ok_or_else(|| VaultError::new(VaultErrorCode::VaultFailed, "vault state is not initialized"))
}

fn clear_pending_migration(conn: &Connection) -> Result<(), VaultError> {
    conn.execute(
        "UPDATE vault_state
         SET pending_target_vault = NULL, pending_target_kind = NULL,
             pending_target_fingerprint = NULL, migration_stage = NULL
         WHERE id = 1",
        [],
    )
    .map_err(sql_err)?;
    Ok(())
}

fn lookup_vault_key_meta(conn: &Connection, vault: &ThingId) -> Result<(VaultBackendKind, String), VaultError> {
    let row = conn
        .query_row(
            "SELECT kind, fingerprint FROM vault_keys WHERE vault = ?1",
            params![vault.as_str()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(sql_err)?;
    let Some((kind_s, fp)) = row else {
        return Err(VaultError::new(
            VaultErrorCode::KeyMissing,
            "vault key registration not found",
        ));
    };
    Ok((VaultBackendKind::from_kind_name(&kind_s), fp))
}

fn parse_stored_row(raw: (String, String, String, String, String, String)) -> Result<StoredRow, VaultError> {
    Ok(StoredRow {
        token: raw.0,
        thing: ThingId::try_from(raw.1.as_str())
            .map_err(|_| VaultError::new(VaultErrorCode::ItemUnreadable, "invalid thing id"))?,
        vault: ThingId::try_from(raw.2.as_str())
            .map_err(|_| VaultError::new(VaultErrorCode::ItemUnreadable, "invalid vault id"))?,
        payload: EncryptedPayload {
            nonce: raw.3,
            ciphertext: raw.4,
            tag: raw.5,
        },
    })
}

fn load_all_rows(conn: &Connection) -> Result<Vec<StoredRow>, VaultError> {
    let mut stmt = conn
        .prepare("SELECT token, thing, vault, nonce, ciphertext, tag FROM secret_values ORDER BY token")
        .map_err(sql_err)?;
    let iter = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })
        .map_err(sql_err)?;

    let mut out = Vec::new();
    for item in iter {
        out.push(parse_stored_row(item.map_err(sql_err)?)?);
    }
    Ok(out)
}

fn list_secret_refs(conn: &Connection) -> Result<Vec<SecretReference>, VaultError> {
    let mut stmt = conn
        .prepare("SELECT token, thing, vault FROM secret_values ORDER BY token")
        .map_err(sql_err)?;
    let iter = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })
        .map_err(sql_err)?;
    let mut refs = Vec::new();
    for item in iter {
        let (tok_s, thg_s, vlt_s) = item.map_err(sql_err)?;
        refs.push(SecretReference {
            token: SecretId::try_from(tok_s.as_str())
                .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "invalid secret id"))?,
            thing: ThingId::try_from(thg_s.as_str())
                .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "invalid thing id"))?,
            vault: ThingId::try_from(vlt_s.as_str())
                .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "invalid vault id"))?,
        });
    }
    Ok(refs)
}

fn stage_copied_rows(
    conn: &mut Connection,
    rows: &[StoredRow],
    src_key: &SecretKey,
    target: &MigrationTarget<'_>,
) -> Result<(), VaultError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_err)?;
    tx.execute("DELETE FROM secret_migration_staging", [])
        .map_err(sql_err)?;
    tx.execute(
        "UPDATE vault_state
         SET pending_target_vault = ?1, pending_target_kind = ?2,
             pending_target_fingerprint = ?3, migration_stage = 'copied'
         WHERE id = 1",
        params![target.vault.as_str(), target.kind.as_kind_name(), target.fingerprint],
    )
    .map_err(sql_err)?;

    for row in rows {
        let lease = decrypt_row(
            &ValueBinding {
                token: row.token.clone(),
                thing: row.thing.clone(),
                vault: row.vault.clone(),
            },
            &row.payload,
            src_key,
        )?;
        let re_enc = encrypt_row(
            &ValueBinding {
                token: row.token.clone(),
                thing: row.thing.clone(),
                vault: target.vault.clone(),
            },
            lease.expose(),
            target.key,
            None,
        )?;
        tx.execute(
            "INSERT INTO secret_migration_staging
             (token, thing, vault, nonce, ciphertext, tag, plaintext_digest)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                row.token,
                row.thing.as_str(),
                target.vault.as_str(),
                re_enc.nonce,
                re_enc.ciphertext,
                re_enc.tag,
                vault_sha256_hex(lease.expose())
            ],
        )
        .map_err(sql_err)?;
    }
    tx.commit().map_err(sql_err)
}

fn load_staged_rows(conn: &Connection) -> Result<Vec<StagedRow>, VaultError> {
    let mut stmt = conn
        .prepare(
            "SELECT token, thing, vault, nonce, ciphertext, tag, plaintext_digest
             FROM secret_migration_staging ORDER BY token",
        )
        .map_err(sql_err)?;
    let iter = stmt
        .query_map([], |r| {
            Ok((
                (
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ),
                r.get::<_, String>(6)?,
            ))
        })
        .map_err(sql_err)?;
    let mut out = Vec::new();
    for item in iter {
        let (raw, digest) = item.map_err(sql_err)?;
        out.push(StagedRow {
            row: parse_stored_row(raw)?,
            plaintext_digest: digest,
        });
    }
    Ok(out)
}

fn commit_flip_and_retire(
    conn: &mut Connection,
    source_vault: &ThingId,
    target_vault: &ThingId,
    target_kind: &VaultBackendKind,
    target_fp: &str,
    staged: &[StagedRow],
) -> Result<(), VaultError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_err)?;
    tx.execute("DELETE FROM secret_values", []).map_err(sql_err)?;
    for item in staged {
        tx.execute(
            "INSERT INTO secret_values (token, thing, vault, nonce, ciphertext, tag)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                item.row.token,
                item.row.thing.as_str(),
                item.row.vault.as_str(),
                item.row.payload.nonce,
                item.row.payload.ciphertext,
                item.row.payload.tag
            ],
        )
        .map_err(sql_err)?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO vault_keys (vault, kind, fingerprint, retired)
         VALUES (?1, ?2, ?3, 0)",
        params![target_vault.as_str(), target_kind.as_kind_name(), target_fp],
    )
    .map_err(sql_err)?;
    if source_vault != target_vault {
        tx.execute(
            "UPDATE vault_keys SET retired = 1 WHERE vault = ?1",
            params![source_vault.as_str()],
        )
        .map_err(sql_err)?;
    }
    tx.execute(
        "UPDATE vault_state
         SET active_vault = ?1, active_kind = ?2, active_fingerprint = ?3,
             pending_target_vault = NULL, pending_target_kind = NULL,
             pending_target_fingerprint = NULL, migration_stage = NULL
         WHERE id = 1",
        params![target_vault.as_str(), target_kind.as_kind_name(), target_fp],
    )
    .map_err(sql_err)?;
    tx.execute("DELETE FROM secret_migration_staging", [])
        .map_err(sql_err)?;
    tx.commit().map_err(sql_err)
}

fn generate_secret_id() -> Result<SecretId, VaultError> {
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes)
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to generate secret id"))?;
    let mut id = String::with_capacity(28);
    id.push_str("sec_");
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for b in bytes {
        id.push(HEX[(b >> 4) as usize] as char);
        id.push(HEX[(b & 0x0f) as usize] as char);
    }
    SecretId::try_from(id.as_str())
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "generated invalid secret id"))
}

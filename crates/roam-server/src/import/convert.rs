//! Store-level conversion and post-conversion validation on staged SQLite copies.

use super::convert_sql::{
    PROVIDERS_TABLE, RECORDS_TABLE, SecretRow, THINGS_TABLE, count_rows_if_exists, delete_empty_secret_providers,
    drop_sql_and_catalog_table, ensure_records_table, load_catalog, migrate_single_document, read_doc_meta_rows,
    read_secret_rows, read_thing_sources, reset_row_version_column, resolve_record_id, rewrite_provider_json,
    table_exists, update_reshaped_column_fingerprints, upsert_records_catalog,
};
use super::manifest::{
    RESET_SCHEMA_VERSION, is_obsolete_dropped_table, is_user_plugin_table, owner_from_table, redact_gap_reason,
};
use super::types::{MigrateError, OwnerGap, OwnerGapKind, StoreMigrationSummary};
use roam_data::schema::apply_chord_store_schema;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const SECRETS_TABLE: &str = "pi.things.store:pi.things.secrets";
const PENDING_SECRETS_TABLE: &str = "pi.things.store:pi.things.pending-secrets";
const ROLES_TABLE: &str = "pi.things.store:pi.things.roles";

struct StoreConversionCtx<'a> {
    conn: &'a Connection,
    summary: StoreMigrationSummary,
    gaps: Vec<OwnerGap>,
}

/// Converts a staged pre-reset SQLite store in place and advances its schema to v4.
pub fn convert_staged_store(
    conn: &Connection,
    store_rel: &str,
) -> Result<(StoreMigrationSummary, Vec<OwnerGap>), MigrateError> {
    let mut ctx = StoreConversionCtx {
        conn,
        summary: StoreMigrationSummary {
            store: store_rel.to_owned(),
            ..StoreMigrationSummary::default()
        },
        gaps: Vec::new(),
    };

    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    let body_res = (|| {
        ctx.run_pre_reset_data_steps()?;
        ctx.migrate_secrets_to_records()?;
        ctx.rewrite_provider_sources()?;
        ctx.drop_obsolete_tables()?;
        ctx.migrate_legacy_documents()?;
        ctx.clear_outbox()?;
        ctx.renumber_builtin_catalog()?;
        Ok(())
    })();
    if let Err(err) = body_res {
        let _ = conn.execute_batch("ROLLBACK");
        return Err(err);
    }
    conn.execute_batch("COMMIT")
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;

    apply_chord_store_schema(conn).map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    validate_converted_store(conn, store_rel)?;
    Ok((ctx.summary, ctx.gaps))
}

/// Validates a converted store before atomic activation.
pub fn validate_converted_store(conn: &Connection, store_rel: &str) -> Result<(), MigrateError> {
    let mut problems = Vec::new();
    let version: i64 = conn
        .query_row("SELECT version FROM chord_store_schema WHERE singleton = 1", [], |r| {
            r.get(0)
        })
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    if version != i64::from(RESET_SCHEMA_VERSION) {
        problems.push(format!(
            "{store_rel}: expected chord_store_schema version {RESET_SCHEMA_VERSION}, got {version}"
        ));
    }
    let outbox_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM chord_outbox", [], |r| r.get(0))
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    if outbox_count != 0 {
        problems.push(format!("{store_rel}: chord_outbox still has {outbox_count} rows"));
    }
    for (name, raw_def) in load_catalog(conn)? {
        let parsed: Option<Value> = serde_json::from_str(&raw_def).ok();
        if is_user_plugin_table(&name, parsed.as_ref()) {
            continue;
        }
        if is_obsolete_dropped_table(&name) || name == SECRETS_TABLE || name == PENDING_SECRETS_TABLE {
            problems.push(format!("{store_rel}: obsolete/renamed table `{name}` still in catalog"));
        }
        if parsed.as_ref().and_then(|v| v.get("version")).and_then(Value::as_u64) != Some(1) {
            problems.push(format!("{store_rel}: built-in table `{name}` not reset to version 1"));
        }
    }
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    if integrity != "ok" {
        problems.push(format!("{store_rel}: sqlite integrity_check failed: {integrity}"));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(MigrateError::ValidationFailed(problems))
    }
}

#[derive(Default)]
struct SecretMergeCounts {
    locked_by_owner: BTreeMap<String, usize>,
    collisions_by_owner: BTreeMap<String, usize>,
}

impl StoreConversionCtx<'_> {
    fn run_pre_reset_data_steps(&mut self) -> Result<(), MigrateError> {
        if table_exists(self.conn, PROVIDERS_TABLE)? {
            let removed = delete_empty_secret_providers(self.conn)?;
            if removed > 0 {
                self.summary
                    .lines
                    .push(format!("deleted {removed} empty-token secret model provider row(s)"));
            }
        }
        if table_exists(self.conn, ROLES_TABLE)? {
            let sql =
                format!(r#"DELETE FROM "{ROLES_TABLE}" WHERE sourceKey = 'system/maker' AND partyKey LIKE 'agent/%'"#);
            let removed = self
                .conn
                .execute(&sql, [])
                .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
            if removed > 0 {
                self.summary
                    .lines
                    .push(format!("deleted {removed} agent maker role row(s)"));
            }
        }
        Ok(())
    }

    fn migrate_secrets_to_records(&mut self) -> Result<(), MigrateError> {
        let mut present = Vec::new();
        for table in [SECRETS_TABLE, PENDING_SECRETS_TABLE] {
            if table_exists(self.conn, table)? {
                present.push(table);
            }
        }
        if present.is_empty() {
            return Ok(());
        }
        ensure_records_table(self.conn)?;
        let mut counts = SecretMergeCounts::default();
        for table in present {
            for row in read_secret_rows(self.conn, table)? {
                self.insert_record_row(row, &mut counts)?;
            }
            drop_sql_and_catalog_table(self.conn, table)?;
        }
        self.push_secret_gaps(counts);
        upsert_records_catalog(self.conn)?;
        self.summary
            .lines
            .push("migrated pi.things.secrets and pending-secrets into pi.things.records".to_owned());
        Ok(())
    }

    fn insert_record_row(&mut self, row: SecretRow, counts: &mut SecretMergeCounts) -> Result<(), MigrateError> {
        let final_id = resolve_record_id(self.conn, &row.id)?;
        if final_id != row.id {
            self.summary.id_collisions_resolved += 1;
            *counts.collisions_by_owner.entry(row.owner.clone()).or_insert(0) += 1;
        }
        if row.locked != 0 {
            *counts.locked_by_owner.entry(row.owner.clone()).or_insert(0) += 1;
        }
        let sql = format!(
            r#"INSERT INTO "{RECORDS_TABLE}" (id, owner, label, locked, payload, "$v") VALUES (?1, ?2, ?3, ?4, ?5, 1)"#
        );
        self.conn
            .execute(&sql, params![final_id, row.owner, row.label, row.locked, row.payload])
            .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
        Ok(())
    }

    fn push_secret_gaps(&mut self, counts: SecretMergeCounts) {
        for (owner, count) in counts.locked_by_owner {
            self.gaps.push(OwnerGap {
                owner,
                kind: OwnerGapKind::LockedSecret,
                count,
                redacted_reason: redact_gap_reason(&format!(
                    "{count} locked secret record(s) preserved encrypted; unlock vault to re-verify"
                )),
            });
        }
        for (owner, count) in counts.collisions_by_owner {
            self.gaps.push(OwnerGap {
                owner,
                kind: OwnerGapKind::IdCollisionResolved,
                count,
                redacted_reason: redact_gap_reason(&format!(
                    "{count} colliding record id(s) deterministically suffixed during merge"
                )),
            });
        }
    }

    fn rewrite_provider_sources(&mut self) -> Result<(), MigrateError> {
        if !table_exists(self.conn, THINGS_TABLE)? {
            return Ok(());
        }
        let sql = format!(r#"UPDATE "{THINGS_TABLE}" SET source = ?2, managedBy = ?3, "$v" = 1 WHERE id = ?1"#);
        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
        let mut rewritten = 0usize;
        for (id, src, mgr) in read_thing_sources(self.conn)? {
            let next_src = rewrite_provider_json(&src);
            let next_mgr = rewrite_provider_json(&mgr);
            if next_src != src || next_mgr != mgr {
                rewritten += 1;
                stmt.execute(params![id, next_src, next_mgr])
                    .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
            }
        }
        if rewritten > 0 {
            self.summary
                .lines
                .push(format!("rewrote {rewritten} provider source/manager thing row(s)"));
        }
        Ok(())
    }

    fn drop_obsolete_tables(&mut self) -> Result<(), MigrateError> {
        for (name, _) in load_catalog(self.conn)? {
            if !is_obsolete_dropped_table(&name) {
                continue;
            }
            let row_count = count_rows_if_exists(self.conn, &name)?;
            drop_sql_and_catalog_table(self.conn, &name)?;
            self.summary.dropped_tables += 1;
            self.summary
                .lines
                .push(format!("dropped obsolete built-in table `{name}` ({row_count} row(s))"));
            self.gaps.push(OwnerGap {
                owner: owner_from_table(&name),
                kind: OwnerGapKind::DroppedObsoletePlugin,
                count: row_count,
                redacted_reason: redact_gap_reason(&format!(
                    "dropped obsolete built-in table `{name}` ({row_count} row(s))"
                )),
            });
        }
        Ok(())
    }

    fn migrate_legacy_documents(&mut self) -> Result<(), MigrateError> {
        let mut migrated = 0usize;
        for doc in read_doc_meta_rows(self.conn)? {
            if !doc.owner.starts_with("pi.") {
                self.summary.user_plugin_items_preserved += 1;
                continue;
            }
            if migrate_single_document(self.conn, doc.id, &doc.kind)? {
                migrated += 1;
            }
        }
        if migrated > 0 {
            self.summary
                .lines
                .push(format!("migrated {migrated} legacy built-in document(s) to v1"));
            self.gaps.push(OwnerGap {
                owner: "pi.documents".to_owned(),
                kind: OwnerGapKind::LegacyMigrated,
                count: migrated,
                redacted_reason: format!("{migrated} legacy built-in document(s) upgraded to v1"),
            });
        }
        Ok(())
    }

    fn clear_outbox(&mut self) -> Result<(), MigrateError> {
        let cleared = self
            .conn
            .execute("DELETE FROM chord_outbox", [])
            .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
        self.conn
            .execute(
                "UPDATE chord_meta SET outbox = 0, outbox_floor = last_seq WHERE singleton = 1",
                [],
            )
            .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
        self.summary.outbox_rows_cleared = cleared;
        if cleared > 0 {
            self.summary
                .lines
                .push(format!("cleared {cleared} chord_outbox row(s)"));
        }
        Ok(())
    }

    fn renumber_builtin_catalog(&mut self) -> Result<(), MigrateError> {
        for (name, raw_def) in load_catalog(self.conn)? {
            let Ok(mut def) = serde_json::from_str::<Value>(&raw_def) else {
                continue;
            };
            if is_user_plugin_table(&name, Some(&def)) {
                self.summary.user_plugin_items_preserved += 1;
                continue;
            }
            if let Some(obj) = def.as_object_mut() {
                obj.insert("version".to_owned(), json!(1));
                update_reshaped_column_fingerprints(obj);
            }
            self.conn
                .execute(
                    "UPDATE chord_tables SET definition = ?1 WHERE name = ?2",
                    params![def.to_string(), name],
                )
                .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
            reset_row_version_column(self.conn, &name)?;
            self.summary.migrated_tables += 1;
        }
        Ok(())
    }
}

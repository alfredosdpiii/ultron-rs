//! Persistent pushed-value records (`policy-records.ts`): clear-before-push, restart durability, and unnamed removal.

use crate::things::ThingsWorld;
use crate::things::policy::schema::{PolicyError, policy_sql_err, with_policy_tx};
use rusqlite::params;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushedFieldRecord {
    pub value: Value,
    pub stamped_gen: u64,
}

/// SQLite-backed store of pushed seeded-kind field values (`policy-records.ts`).
pub struct PolicyRecords<'a> {
    world: &'a ThingsWorld,
}

impl<'a> PolicyRecords<'a> {
    pub fn new(world: &'a ThingsWorld) -> Self {
        Self { world }
    }

    /// Loads all persisted records for `kind`, keyed by field name.
    pub fn of_kind(&self, kind: &str) -> Result<BTreeMap<String, PushedFieldRecord>, PolicyError> {
        let guard = self.world.lock();
        let mut stmt = guard
            .conn
            .prepare("SELECT field, value_json, stamped_gen FROM things_policy_records WHERE kind = ?1")
            .map_err(policy_sql_err)?;
        let mut rows = stmt.query([kind]).map_err(policy_sql_err)?;
        let mut out = BTreeMap::new();
        while let Some(row) = rows.next().map_err(policy_sql_err)? {
            let field: String = row.get(0).map_err(policy_sql_err)?;
            let raw_val: String = row.get(1).map_err(policy_sql_err)?;
            let gen_i64: i64 = row.get(2).map_err(policy_sql_err)?;
            let value = serde_json::from_str(&raw_val).map_err(|e| PolicyError::Serialization(e.to_string()))?;
            out.insert(
                field,
                PushedFieldRecord {
                    value,
                    stamped_gen: u64::try_from(gen_i64).unwrap_or(0),
                },
            );
        }
        Ok(out)
    }

    /// Clears `(kind, field)` before pushing so a crash mid-push retries cleanly on restart.
    pub fn clear_field(&self, kind: &str, field: &str) -> Result<(), PolicyError> {
        let mut guard = self.world.lock();
        with_policy_tx(&mut guard.conn, |tx| {
            tx.execute(
                "DELETE FROM things_policy_records WHERE kind = ?1 AND field = ?2",
                params![kind, field],
            )
            .map_err(policy_sql_err)?;
            Ok(())
        })
    }

    /// Persists the exact value pushed for `(kind, field)` at `generation`.
    pub fn record_pushed(&self, kind: &str, field: &str, value: &Value, generation: u64) -> Result<(), PolicyError> {
        let val_json = serde_json::to_string(value).map_err(|e| PolicyError::Serialization(e.to_string()))?;
        let gen_i64 = i64::try_from(generation).unwrap_or(i64::MAX);
        let mut guard = self.world.lock();
        with_policy_tx(&mut guard.conn, |tx| {
            tx.execute(
                "INSERT INTO things_policy_records (kind, field, value_json, stamped_gen)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(kind, field) DO UPDATE SET
                    value_json = excluded.value_json,
                    stamped_gen = excluded.stamped_gen",
                params![kind, field, &val_json, gen_i64],
            )
            .map_err(policy_sql_err)?;
            Ok(())
        })
    }

    /// Deletes persisted records for fields no longer named by any readable layer (`removeUnnamed`).
    pub fn remove_unnamed(&self, named: &BTreeMap<String, BTreeSet<String>>) -> Result<usize, PolicyError> {
        let mut guard = self.world.lock();
        with_policy_tx(&mut guard.conn, |tx| {
            let mut stmt = tx
                .prepare("SELECT kind, field FROM things_policy_records")
                .map_err(policy_sql_err)?;
            let mut rows = stmt.query([]).map_err(policy_sql_err)?;
            let mut to_drop = Vec::new();
            while let Some(row) = rows.next().map_err(policy_sql_err)? {
                let kind: String = row.get(0).map_err(policy_sql_err)?;
                let field: String = row.get(1).map_err(policy_sql_err)?;
                if !named.get(&kind).is_some_and(|set| set.contains(&field)) {
                    to_drop.push((kind, field));
                }
            }
            drop(rows);
            drop(stmt);
            for (kind, field) in &to_drop {
                tx.execute(
                    "DELETE FROM things_policy_records WHERE kind = ?1 AND field = ?2",
                    params![kind, field],
                )
                .map_err(policy_sql_err)?;
            }
            Ok(to_drop.len())
        })
    }
}

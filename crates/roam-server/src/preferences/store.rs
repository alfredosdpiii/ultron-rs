//! Versioned per-principal SQLite preferences store with optimistic revision concurrency,
//! strict principal isolation, and deterministic `v1 -> v2` schema migration.

use crate::identity::PersonRole;
use crate::preferences::keybindings::{
    CommandDefault, KeybindingsLayerMap, ResolvedKeybindings, RestrictedControlPolicy, default_command_catalog,
    normalize_chord, parse_keybindings_json, resolve_keybindings, validate_layer_map,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::fmt;
use std::path::Path;
use std::sync::Mutex;

pub const CURRENT_SCHEMA_VERSION: u32 = 2;
pub const COMMANDS_NAMESPACE: &str = "pi.commands";
pub const PERSONAL_KEYS_KEY: &str = "keys";
pub const KEYBINDINGS_JSON_KEY: &str = "keybindings.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreferenceRecord {
    pub person_id: String,
    pub namespace: String,
    pub key: String,
    pub schema_version: u32,
    pub revision: u64,
    pub value: Value,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug)]
pub struct PreferenceWrite<'a> {
    pub person_id: &'a str,
    pub namespace: &'a str,
    pub key: &'a str,
    pub schema_version: u32,
    pub value: Value,
    pub expected_revision: Option<u64>,
    pub now_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreferenceMigrationReport {
    pub person_id: String,
    pub migrated: u32,
    pub already_current: u32,
    pub reset_to_default: u32,
}

#[derive(Debug)]
pub enum PreferenceError {
    Database(String),
    InvalidInput(String),
    Forbidden(String),
    RevisionConflict {
        expected: u64,
        current: u64,
        record: Option<Box<PreferenceRecord>>,
    },
}

impl fmt::Display for PreferenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(msg) => write!(f, "preferences database error: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid preference input: {msg}"),
            Self::Forbidden(msg) => write!(f, "forbidden preference operation: {msg}"),
            Self::RevisionConflict { expected, current, .. } => {
                write!(
                    f,
                    "preference revision conflict: expected {expected}, current {current}"
                )
            }
        }
    }
}

impl std::error::Error for PreferenceError {}

pub struct PreferencesStore {
    conn: Mutex<Connection>,
}

type RawPrefRow = (String, String, String, u32, u64, String, u64);

struct MigrationCandidate {
    namespace: String,
    key: String,
    schema_version: u32,
    revision: u64,
    value_json: String,
}

fn parse_pref_row(row: RawPrefRow) -> Result<PreferenceRecord, PreferenceError> {
    let (person_id, namespace, key, schema_version, revision, value_json, updated_at_ms) = row;
    let value: Value =
        serde_json::from_str(&value_json).map_err(|e| PreferenceError::Database(format!("corrupt json: {e}")))?;
    Ok(PreferenceRecord {
        person_id,
        namespace,
        key,
        schema_version,
        revision,
        value,
        updated_at_ms,
    })
}

fn read_raw_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawPrefRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        u64::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
        r.get(5)?,
        u64::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
    ))
}

impl PreferencesStore {
    pub fn open_in_memory() -> Result<Self, PreferenceError> {
        let conn = Connection::open_in_memory().map_err(|e| PreferenceError::Database(e.to_string()))?;
        Self::init(conn)
    }

    pub fn open_path(path: &Path) -> Result<Self, PreferenceError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| PreferenceError::Database(e.to_string()))?;
        }
        let conn = Connection::open(path).map_err(|e| PreferenceError::Database(e.to_string()))?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, PreferenceError> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS preferences (
                 person_id TEXT NOT NULL,
                 namespace TEXT NOT NULL,
                 pref_key TEXT NOT NULL,
                 schema_version INTEGER NOT NULL,
                 revision INTEGER NOT NULL,
                 value_json TEXT NOT NULL,
                 updated_at_ms INTEGER NOT NULL,
                 PRIMARY KEY (person_id, namespace, pref_key)
             );
             CREATE INDEX IF NOT EXISTS idx_preferences_person_ns
                 ON preferences(person_id, namespace);",
        )
        .map_err(|e| PreferenceError::Database(e.to_string()))?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, PreferenceError> {
        self.conn
            .lock()
            .map_err(|_| PreferenceError::Database("preferences mutex poisoned".to_owned()))
    }

    fn validate_key(person_id: &str, namespace: &str, key: &str) -> Result<(), PreferenceError> {
        if person_id.trim().is_empty() || namespace.trim().is_empty() || key.trim().is_empty() {
            return Err(PreferenceError::InvalidInput(
                "person_id, namespace, and key must be non-empty".to_owned(),
            ));
        }
        Ok(())
    }

    fn get_locked(
        conn: &Connection,
        person_id: &str,
        namespace: &str,
        key: &str,
    ) -> Result<Option<PreferenceRecord>, PreferenceError> {
        let row = conn
            .query_row(
                "SELECT person_id, namespace, pref_key, schema_version, revision, value_json, updated_at_ms
                 FROM preferences
                 WHERE person_id = ?1 AND namespace = ?2 AND pref_key = ?3",
                params![person_id, namespace, key],
                read_raw_row,
            )
            .optional()
            .map_err(|e| PreferenceError::Database(e.to_string()))?;

        row.map(parse_pref_row).transpose()
    }

    pub fn get(
        &self,
        person_id: &str,
        namespace: &str,
        key: &str,
    ) -> Result<Option<PreferenceRecord>, PreferenceError> {
        Self::validate_key(person_id, namespace, key)?;
        let conn = self.lock()?;
        Self::get_locked(&conn, person_id, namespace, key)
    }

    pub fn list(&self, person_id: &str, namespace: Option<&str>) -> Result<Vec<PreferenceRecord>, PreferenceError> {
        if person_id.trim().is_empty() {
            return Err(PreferenceError::InvalidInput("person_id must be non-empty".to_owned()));
        }
        let conn = self.lock()?;
        let raw_rows = query_list_rows(&conn, person_id, namespace)?;
        raw_rows.into_iter().map(parse_pref_row).collect()
    }

    pub fn set(&self, write: PreferenceWrite<'_>) -> Result<PreferenceRecord, PreferenceError> {
        Self::validate_key(write.person_id, write.namespace, write.key)?;
        if write.schema_version == 0 {
            return Err(PreferenceError::InvalidInput("schema_version must be >= 1".to_owned()));
        }
        let encoded = serde_json::to_string(&write.value).map_err(|e| PreferenceError::InvalidInput(e.to_string()))?;
        let conn = self.lock()?;
        let existing = Self::get_locked(&conn, write.person_id, write.namespace, write.key)?;
        let current_rev = existing.as_ref().map_or(0, |r| r.revision);

        if let Some(exp) = write.expected_revision
            && exp != current_rev
        {
            return Err(PreferenceError::RevisionConflict {
                expected: exp,
                current: current_rev,
                record: existing.map(Box::new),
            });
        }

        let next_rev = current_rev.saturating_add(1);
        conn.execute(
            "INSERT INTO preferences (person_id, namespace, pref_key, schema_version, revision, value_json, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(person_id, namespace, pref_key) DO UPDATE SET
                 schema_version = excluded.schema_version,
                 revision = excluded.revision,
                 value_json = excluded.value_json,
                 updated_at_ms = excluded.updated_at_ms",
            params![
                write.person_id,
                write.namespace,
                write.key,
                write.schema_version,
                i64::try_from(next_rev).unwrap_or(i64::MAX),
                encoded,
                i64::try_from(write.now_ms).unwrap_or(i64::MAX)
            ],
        )
        .map_err(|e| PreferenceError::Database(e.to_string()))?;

        Ok(PreferenceRecord {
            person_id: write.person_id.to_owned(),
            namespace: write.namespace.to_owned(),
            key: write.key.to_owned(),
            schema_version: write.schema_version,
            revision: next_rev,
            value: write.value,
            updated_at_ms: write.now_ms,
        })
    }

    pub fn delete(&self, person_id: &str, namespace: &str, key: &str) -> Result<bool, PreferenceError> {
        Self::validate_key(person_id, namespace, key)?;
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "DELETE FROM preferences WHERE person_id = ?1 AND namespace = ?2 AND pref_key = ?3",
                params![person_id, namespace, key],
            )
            .map_err(|e| PreferenceError::Database(e.to_string()))?;
        Ok(changed > 0)
    }

    /// Migrates all `schema_version = 1` rows belonging to `person_id` to `schema_version = 2`.
    pub fn migrate_v1_to_v2(&self, person_id: &str, now_ms: u64) -> Result<PreferenceMigrationReport, PreferenceError> {
        if person_id.trim().is_empty() {
            return Err(PreferenceError::InvalidInput("person_id must be non-empty".to_owned()));
        }
        let conn = self.lock()?;
        let rows = query_migration_candidates(&conn, person_id)?;
        let mut report = PreferenceMigrationReport {
            person_id: person_id.to_owned(),
            migrated: 0,
            already_current: 0,
            reset_to_default: 0,
        };

        for row in rows {
            if row.schema_version >= CURRENT_SCHEMA_VERSION {
                report.already_current += 1;
                continue;
            }
            apply_migration_candidate(&conn, person_id, &row, now_ms, &mut report)?;
        }

        Ok(report)
    }

    pub fn get_personal_keybindings(&self, person_id: &str) -> Result<(KeybindingsLayerMap, u64), PreferenceError> {
        let Some(rec) = self.get(person_id, COMMANDS_NAMESPACE, PERSONAL_KEYS_KEY)? else {
            return Ok((KeybindingsLayerMap::new(), 0));
        };
        let parsed: KeybindingsLayerMap = serde_json::from_value(rec.value).unwrap_or_default();
        Ok((parsed, rec.revision))
    }

    pub fn set_personal_keybindings(
        &self,
        person_id: &str,
        role: PersonRole,
        changes: &KeybindingsLayerMap,
        expected_revision: Option<u64>,
        now_ms: u64,
    ) -> Result<(KeybindingsLayerMap, u64), PreferenceError> {
        let catalog = default_command_catalog();
        let policy = RestrictedControlPolicy::from_catalog(&catalog);
        let clean = validate_layer_map(changes, role, &policy).map_err(classify_validation_err)?;
        let val = serde_json::to_value(&clean).map_err(|e| PreferenceError::InvalidInput(e.to_string()))?;
        let rec = self.set(PreferenceWrite {
            person_id,
            namespace: COMMANDS_NAMESPACE,
            key: PERSONAL_KEYS_KEY,
            schema_version: CURRENT_SCHEMA_VERSION,
            value: val,
            expected_revision,
            now_ms,
        })?;
        Ok((clean, rec.revision))
    }

    pub fn get_keybindings_json_layer(
        &self,
        person_id: &str,
    ) -> Result<(String, KeybindingsLayerMap, u64), PreferenceError> {
        let Some(rec) = self.get(person_id, COMMANDS_NAMESPACE, KEYBINDINGS_JSON_KEY)? else {
            return Ok((String::new(), KeybindingsLayerMap::new(), 0));
        };
        let raw = rec
            .value
            .get("raw")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let parsed: KeybindingsLayerMap = rec
            .value
            .get("parsed")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        Ok((raw, parsed, rec.revision))
    }

    pub fn set_keybindings_json_layer(
        &self,
        person_id: &str,
        role: PersonRole,
        raw_json: &str,
        expected_revision: Option<u64>,
        now_ms: u64,
    ) -> Result<(KeybindingsLayerMap, u64), PreferenceError> {
        let catalog = default_command_catalog();
        let policy = RestrictedControlPolicy::from_catalog(&catalog);
        let parsed = parse_keybindings_json(raw_json, role, &policy).map_err(classify_validation_err)?;
        let val = json!({ "raw": raw_json, "parsed": parsed });
        let rec = self.set(PreferenceWrite {
            person_id,
            namespace: COMMANDS_NAMESPACE,
            key: KEYBINDINGS_JSON_KEY,
            schema_version: CURRENT_SCHEMA_VERSION,
            value: val,
            expected_revision,
            now_ms,
        })?;
        Ok((parsed, rec.revision))
    }

    pub fn resolve_for_person(
        &self,
        person_id: &str,
        catalog: &[CommandDefault],
    ) -> Result<
        (
            ResolvedKeybindings,
            u64,
            u64,
            String,
            KeybindingsLayerMap,
            KeybindingsLayerMap,
        ),
        PreferenceError,
    > {
        let (personal, personal_rev) = self.get_personal_keybindings(person_id)?;
        let (raw_json, json_layer, json_rev) = self.get_keybindings_json_layer(person_id)?;
        let resolved = resolve_keybindings(catalog, &personal, &json_layer);
        Ok((resolved, personal_rev, json_rev, raw_json, personal, json_layer))
    }

    pub fn reset_keybindings(
        &self,
        person_id: &str,
        command_id: Option<&str>,
        now_ms: u64,
    ) -> Result<(), PreferenceError> {
        let Some(cmd_id) = command_id else {
            let _ = self.delete(person_id, COMMANDS_NAMESPACE, PERSONAL_KEYS_KEY)?;
            let _ = self.delete(person_id, COMMANDS_NAMESPACE, KEYBINDINGS_JSON_KEY)?;
            return Ok(());
        };
        self.remove_from_personal(person_id, cmd_id, now_ms)?;
        self.remove_from_json_layer(person_id, cmd_id, now_ms)
    }

    fn remove_from_personal(&self, person_id: &str, cmd_id: &str, now_ms: u64) -> Result<(), PreferenceError> {
        let (mut personal, rev) = self.get_personal_keybindings(person_id)?;
        if personal.remove(cmd_id).is_none() {
            return Ok(());
        }
        let val = serde_json::to_value(&personal).map_err(|e| PreferenceError::InvalidInput(e.to_string()))?;
        let _ = self.set(PreferenceWrite {
            person_id,
            namespace: COMMANDS_NAMESPACE,
            key: PERSONAL_KEYS_KEY,
            schema_version: CURRENT_SCHEMA_VERSION,
            value: val,
            expected_revision: Some(rev),
            now_ms,
        })?;
        Ok(())
    }

    fn remove_from_json_layer(&self, person_id: &str, cmd_id: &str, now_ms: u64) -> Result<(), PreferenceError> {
        let (_, mut json_layer, json_rev) = self.get_keybindings_json_layer(person_id)?;
        if json_layer.remove(cmd_id).is_none() {
            return Ok(());
        }
        let raw = serde_json::to_string_pretty(&json_layer).unwrap_or_else(|_| "{}".to_owned());
        let val = json!({ "raw": raw, "parsed": json_layer });
        let _ = self.set(PreferenceWrite {
            person_id,
            namespace: COMMANDS_NAMESPACE,
            key: KEYBINDINGS_JSON_KEY,
            schema_version: CURRENT_SCHEMA_VERSION,
            value: val,
            expected_revision: Some(json_rev),
            now_ms,
        })?;
        Ok(())
    }
}

fn query_list_rows(
    conn: &Connection,
    person_id: &str,
    namespace: Option<&str>,
) -> Result<Vec<RawPrefRow>, PreferenceError> {
    let mut stmt = conn
        .prepare(
            "SELECT person_id, namespace, pref_key, schema_version, revision, value_json, updated_at_ms
             FROM preferences
             WHERE person_id = ?1 AND (?2 IS NULL OR namespace = ?2)
             ORDER BY namespace, pref_key",
        )
        .map_err(|e| PreferenceError::Database(e.to_string()))?;
    let rows = stmt
        .query_map(params![person_id, namespace], read_raw_row)
        .map_err(|e| PreferenceError::Database(e.to_string()))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| PreferenceError::Database(e.to_string()))
}

fn query_migration_candidates(conn: &Connection, person_id: &str) -> Result<Vec<MigrationCandidate>, PreferenceError> {
    let mut stmt = conn
        .prepare(
            "SELECT namespace, pref_key, schema_version, revision, value_json
             FROM preferences
             WHERE person_id = ?1
             ORDER BY namespace, pref_key",
        )
        .map_err(|e| PreferenceError::Database(e.to_string()))?;
    let iter = stmt
        .query_map(params![person_id], |r| {
            Ok(MigrationCandidate {
                namespace: r.get(0)?,
                key: r.get(1)?,
                schema_version: r.get(2)?,
                revision: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                value_json: r.get(4)?,
            })
        })
        .map_err(|e| PreferenceError::Database(e.to_string()))?;
    iter.collect::<Result<Vec<_>, _>>()
        .map_err(|e| PreferenceError::Database(e.to_string()))
}

fn classify_validation_err(msg: String) -> PreferenceError {
    if msg.contains("restricted control") {
        PreferenceError::Forbidden(msg)
    } else {
        PreferenceError::InvalidInput(msg)
    }
}

fn apply_migration_candidate(
    conn: &Connection,
    person_id: &str,
    row: &MigrationCandidate,
    now_ms: u64,
    report: &mut PreferenceMigrationReport,
) -> Result<(), PreferenceError> {
    let migrated = serde_json::from_str::<Value>(&row.value_json)
        .ok()
        .and_then(|v1| transform_v1_to_v2(&row.namespace, &row.key, v1));
    if let Some(v2_val) = migrated {
        let encoded = serde_json::to_string(&v2_val).map_err(|e| PreferenceError::Database(e.to_string()))?;
        conn.execute(
            "UPDATE preferences SET schema_version = ?4, revision = ?5, value_json = ?6, updated_at_ms = ?7
             WHERE person_id = ?1 AND namespace = ?2 AND pref_key = ?3",
            params![
                person_id,
                row.namespace,
                row.key,
                CURRENT_SCHEMA_VERSION,
                i64::try_from(row.revision.saturating_add(1)).unwrap_or(i64::MAX),
                encoded,
                i64::try_from(now_ms).unwrap_or(i64::MAX)
            ],
        )
        .map_err(|e| PreferenceError::Database(e.to_string()))?;
        report.migrated += 1;
    } else {
        conn.execute(
            "DELETE FROM preferences WHERE person_id = ?1 AND namespace = ?2 AND pref_key = ?3",
            params![person_id, row.namespace, row.key],
        )
        .map_err(|e| PreferenceError::Database(e.to_string()))?;
        report.reset_to_default += 1;
    }
    Ok(())
}

fn migrate_v1_keys_entry(entry: &Value) -> Option<Value> {
    match entry {
        Value::String(chord) => Some(json!({ "add": [normalize_chord(chord).ok()?], "remove": [] })),
        Value::Array(arr) => {
            let mut add = Vec::with_capacity(arr.len());
            for item in arr {
                add.push(normalize_chord(item.as_str()?).ok()?);
            }
            Some(json!({ "add": add, "remove": [] }))
        }
        Value::Object(_) => Some(entry.clone()),
        _ => None,
    }
}

/// Deterministic `v1 -> v2` value migration for known preference keys.
fn transform_v1_to_v2(namespace: &str, key: &str, v1: Value) -> Option<Value> {
    if namespace == COMMANDS_NAMESPACE && key == PERSONAL_KEYS_KEY {
        let obj = v1.as_object()?;
        let mut out = Map::new();
        for (cmd_id, entry) in obj {
            out.insert(cmd_id.clone(), migrate_v1_keys_entry(entry)?);
        }
        return Some(Value::Object(out));
    }

    if namespace == "pi.chrome" && key == "theme" {
        return match v1 {
            Value::String(mode) if matches!(mode.as_str(), "system" | "light" | "dark") => {
                Some(json!({ "mode": mode, "highContrast": false }))
            }
            Value::Object(ref map) if map.get("mode").and_then(Value::as_str).is_some() => Some(v1),
            _ => None,
        };
    }

    (!v1.is_null()).then_some(v1)
}

//! Read-only source version detection and server-start pre-reset boot guard.

use super::manifest::{
    PRERESET_SCHEMA_VERSION, RESET_SCHEMA_VERSION, SUPPORTED_PRE_RESET_COMMIT, is_allowlisted_pre_reset_table,
    is_behind_pre_reset_fingerprint, is_user_plugin_table, owner_from_table,
};
use super::types::{MigrateError, SourceVersionClass};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::path::Path;

/// Opens a SQLite database strictly read-only without creating WAL/SHM sidecar files.
pub fn open_readonly_sqlite(path: &Path) -> Result<Connection, MigrateError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(path, flags)
        .map_err(|err| MigrateError::Sqlite(format!("failed to open {} read-only: {err}", path.display())))
}

/// Inspects `data_dir/server/store.sqlite` strictly read-only and classifies its schema compatibility.
pub fn inspect_source_readonly(data_dir: &Path) -> Result<SourceVersionClass, MigrateError> {
    let store_path = data_dir.join("server").join("store.sqlite");
    if !store_path.exists() {
        return Ok(SourceVersionClass::Invalid {
            reasons: vec![format!(
                "{} holds no Pi data (missing server/store.sqlite)",
                data_dir.display()
            )],
        });
    }

    let conn = match open_readonly_sqlite(&store_path) {
        Ok(c) => c,
        Err(err) => {
            return Ok(SourceVersionClass::Invalid {
                reasons: vec![err.to_string()],
            });
        }
    };

    classify_connection(&conn, &store_path)
}

/// Boot-time guard called before opening any stores in `BootedServer::boot_with_generations`.
///
/// Refuses pre-reset data directories without mutating a single byte and directs the operator
/// to `ultron roam migrate` / `ultron-roam migrate`.
pub fn refuse_pre_reset_data(data_dir: &Path) -> Result<(), MigrateError> {
    let store_path = data_dir.join("server").join("store.sqlite");
    if !store_path.exists() {
        return Ok(());
    }
    let class = inspect_source_readonly(data_dir)?;
    match class {
        SourceVersionClass::SupportedPreReset { .. } | SourceVersionClass::BehindPreReset { .. } => {
            let dir = data_dir.display().to_string();
            let message = format!(
                "ultron-roam: {dir} holds data from before Ultron Roam's v1 reset: convert it first with `ultron roam migrate` or `ultron-roam migrate` (your original data is kept beside it as <data>.pre-reset-<time>)"
            );
            Err(MigrateError::PreResetData { data_dir: dir, message })
        }
        SourceVersionClass::UnknownSchema { reasons } => Err(MigrateError::Refusal(reasons)),
        SourceVersionClass::AlreadyV1 | SourceVersionClass::Invalid { .. } => Ok(()),
    }
}

fn classify_connection(conn: &Connection, store_path: &Path) -> Result<SourceVersionClass, MigrateError> {
    let schema_version = match read_store_schema_version(conn) {
        Ok(Some(v)) => v,
        Ok(None) => {
            return Ok(SourceVersionClass::Invalid {
                reasons: vec![format!("{} is missing chord_store_schema", store_path.display())],
            });
        }
        Err(msg) => {
            return Ok(SourceVersionClass::Invalid { reasons: vec![msg] });
        }
    };

    if schema_version > RESET_SCHEMA_VERSION {
        return Ok(SourceVersionClass::UnknownSchema {
            reasons: vec![format!(
                "store schema version {schema_version} is newer than supported v1 schema {RESET_SCHEMA_VERSION}"
            )],
        });
    }
    if schema_version < PRERESET_SCHEMA_VERSION {
        return Ok(SourceVersionClass::BehindPreReset {
            reasons: vec![format!(
                "store schema version {schema_version} is behind pre-reset build {SUPPORTED_PRE_RESET_COMMIT} (expected schema {PRERESET_SCHEMA_VERSION})"
            )],
        });
    }
    if schema_version == RESET_SCHEMA_VERSION {
        return Ok(SourceVersionClass::AlreadyV1);
    }

    inspect_pre_reset_tables(conn)
}

fn read_store_schema_version(conn: &Connection) -> Result<Option<u32>, String> {
    let has_table: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'chord_store_schema'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| format!("corrupted sqlite catalog: {err}"))?;
    if has_table.is_none() {
        return Ok(None);
    }
    let version: Option<i64> = conn
        .query_row(
            "SELECT version FROM chord_store_schema WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| format!("failed to read chord_store_schema: {err}"))?;
    version
        .map(|v| u32::try_from(v).map_err(|_| format!("invalid negative schema version {v}")))
        .transpose()
}

fn inspect_pre_reset_tables(conn: &Connection) -> Result<SourceVersionClass, MigrateError> {
    let entries = load_catalog_entries(conn)?;
    let mut behind = Vec::new();
    let mut unknown = Vec::new();

    for (name, raw_def) in entries {
        let parsed: Option<Value> = serde_json::from_str(&raw_def).ok();
        if is_user_plugin_table(&name, parsed.as_ref()) {
            continue;
        }
        check_builtin_table_entry(&name, parsed.as_ref(), &mut behind, &mut unknown);
    }

    if !behind.is_empty() {
        return Ok(SourceVersionClass::BehindPreReset { reasons: behind });
    }
    if !unknown.is_empty() {
        return Ok(SourceVersionClass::UnknownSchema { reasons: unknown });
    }
    Ok(SourceVersionClass::SupportedPreReset {
        build_pin: SUPPORTED_PRE_RESET_COMMIT.to_owned(),
    })
}

fn check_builtin_table_entry(name: &str, parsed: Option<&Value>, behind: &mut Vec<String>, unknown: &mut Vec<String>) {
    if !is_allowlisted_pre_reset_table(name) {
        let owner = owner_from_table(name);
        unknown.push(format!(
            "missing declared plugin schema for built-in table `{name}` (owner `{owner}`)"
        ));
        return;
    }
    let fp = parsed
        .and_then(|v| v.get("fingerprint"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if is_behind_pre_reset_fingerprint(name, fp) {
        behind.push(format!(
            "table `{name}` fingerprint `{fp}` is behind pre-reset build {SUPPORTED_PRE_RESET_COMMIT}: start this Pi once with {SUPPORTED_PRE_RESET_COMMIT} first"
        ));
    }
}

fn load_catalog_entries(conn: &Connection) -> Result<Vec<(String, String)>, MigrateError> {
    let has_catalog: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'chord_tables'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    if has_catalog.is_none() {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare("SELECT name, definition FROM chord_tables ORDER BY name ASC")
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    let rows = stmt
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| MigrateError::Sqlite(err.to_string()))?);
    }
    Ok(out)
}

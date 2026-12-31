//! SQL query helpers and legacy document transformers for store conversion.

use super::manifest::RESHAPED_JSON_FINGERPRINTS;
use super::types::MigrateError;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub(crate) const RECORDS_TABLE: &str = "pi.things.store:pi.things.records";
pub(crate) const THINGS_TABLE: &str = "pi.things.store:pi.things.things";
pub(crate) const PROVIDERS_TABLE: &str = "pi.providers.model-providers:pi.providers.model-providers";
pub(crate) const PROVIDER_CONFIGS_TABLE: &str = "pi.providers.model-providers:pi.providers.configs";
const SOURCE_KIND_PROVIDER: &str = "provider";

pub(crate) struct SecretRow {
    pub id: String,
    pub owner: String,
    pub label: String,
    pub locked: i64,
    pub payload: String,
}

pub(crate) struct DocMetaRow {
    pub id: i64,
    pub owner: String,
    pub kind: String,
}

pub(crate) fn delete_empty_secret_providers(conn: &Connection) -> Result<usize, MigrateError> {
    let select_sql = format!(r#"SELECT provider FROM "{PROVIDERS_TABLE}" WHERE keyFrom = 'secret' AND token = ''"#);
    let mut stmt = conn
        .prepare(&select_sql)
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    let providers: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    let has_configs = table_exists(conn, PROVIDER_CONFIGS_TABLE)?;
    for provider in &providers {
        let del_row = format!(r#"DELETE FROM "{PROVIDERS_TABLE}" WHERE provider = ?1"#);
        conn.execute(&del_row, [provider])
            .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
        if has_configs {
            let del_cfg = format!(r#"DELETE FROM "{PROVIDER_CONFIGS_TABLE}" WHERE provider = ?1"#);
            conn.execute(&del_cfg, [provider])
                .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
        }
    }
    Ok(providers.len())
}

pub(crate) fn ensure_records_table(conn: &Connection) -> Result<(), MigrateError> {
    let sql = format!(
        r#"CREATE TABLE IF NOT EXISTS "{RECORDS_TABLE}" (
            id TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            label TEXT NOT NULL,
            locked INTEGER NOT NULL DEFAULT 0,
            payload TEXT NOT NULL,
            "$v" INTEGER NOT NULL DEFAULT 1
        )"#
    );
    conn.execute_batch(&sql)
        .map_err(|err| MigrateError::Sqlite(err.to_string()))
}

pub(crate) fn read_secret_rows(conn: &Connection, table: &str) -> Result<Vec<SecretRow>, MigrateError> {
    let sql = format!(r#"SELECT id, owner, label, locked, payload FROM "{table}" ORDER BY id ASC"#);
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    let iter = stmt
        .query_map([], |row| {
            Ok(SecretRow {
                id: row.get(0)?,
                owner: row.get(1)?,
                label: row.get(2)?,
                locked: row.get(3)?,
                payload: row.get(4)?,
            })
        })
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    iter.collect::<Result<Vec<_>, _>>()
        .map_err(|err| MigrateError::Sqlite(err.to_string()))
}

pub(crate) fn resolve_record_id(conn: &Connection, candidate: &str) -> Result<String, MigrateError> {
    let check_sql = format!(r#"SELECT 1 FROM "{RECORDS_TABLE}" WHERE id = ?1"#);
    let exists: Option<i64> = conn
        .query_row(&check_sql, [candidate], |r| r.get(0))
        .optional()
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    if exists.is_none() {
        return Ok(candidate.to_owned());
    }
    for n in 1..=10_000usize {
        let next = format!("{candidate}__imported_{n}");
        let taken: Option<i64> = conn
            .query_row(&check_sql, [&next], |r| r.get(0))
            .optional()
            .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
        if taken.is_none() {
            return Ok(next);
        }
    }
    Err(MigrateError::Sqlite(format!(
        "could not resolve deterministic id collision for `{candidate}`"
    )))
}

pub(crate) fn upsert_records_catalog(conn: &Connection) -> Result<(), MigrateError> {
    let def = json!({
        "origin": "ultron-roam",
        "version": 1,
        "fingerprint": "fp_records_v1",
        "columns": {
            "id": {"type": "text"},
            "owner": {"type": "text"},
            "label": {"type": "text"},
            "locked": {"type": "integer"},
            "payload": {"type": "text"}
        },
        "key": ["id"],
        "indexes": {}
    });
    conn.execute(
        "INSERT OR REPLACE INTO chord_tables (name, definition) VALUES (?1, ?2)",
        params![RECORDS_TABLE, def.to_string()],
    )
    .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    Ok(())
}

pub(crate) fn read_thing_sources(conn: &Connection) -> Result<Vec<(String, String, String)>, MigrateError> {
    let sql = format!(r#"SELECT id, source, managedBy FROM "{THINGS_TABLE}" ORDER BY id ASC"#);
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    let iter = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    iter.collect::<Result<Vec<_>, _>>()
        .map_err(|err| MigrateError::Sqlite(err.to_string()))
}

pub(crate) fn rewrite_provider_json(raw: &str) -> String {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return raw.to_owned();
    };
    if val.get("kind").and_then(Value::as_str) != Some(SOURCE_KIND_PROVIDER) {
        return raw.to_owned();
    }
    let name = val.get("name").and_then(Value::as_str).unwrap_or("default");
    let source_provider = val
        .get(SOURCE_KIND_PROVIDER)
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    json!({
        "kind": "plugin",
        "plugin": format!("pi.providers.{source_provider}"),
        "name": name,
    })
    .to_string()
}

pub(crate) fn read_doc_meta_rows(conn: &Connection) -> Result<Vec<DocMetaRow>, MigrateError> {
    let mut stmt = conn
        .prepare("SELECT id, owner, kind FROM chord_documents ORDER BY id ASC")
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    let iter = stmt
        .query_map([], |r| {
            Ok(DocMetaRow {
                id: r.get(0)?,
                owner: r.get(1)?,
                kind: r.get(2)?,
            })
        })
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    iter.collect::<Result<Vec<_>, _>>()
        .map_err(|err| MigrateError::Sqlite(err.to_string()))
}

pub(crate) fn migrate_single_document(conn: &Connection, doc_id: i64, kind: &str) -> Result<bool, MigrateError> {
    let latest: Option<(i64, String)> = conn
        .query_row(
            "SELECT seq, content FROM chord_revisions WHERE document_id = ?1 ORDER BY seq DESC LIMIT 1",
            [doc_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    let Some((seq, content)) = latest else {
        return Ok(false);
    };
    let Some(updated) = transform_legacy_doc_json(kind, &content) else {
        return Ok(false);
    };
    conn.execute(
        "UPDATE chord_revisions SET version = 1, content = ?1 WHERE document_id = ?2 AND seq = ?3",
        params![updated, doc_id, seq],
    )
    .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    conn.execute("UPDATE chord_documents SET version = 1 WHERE id = ?1", [doc_id])
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    Ok(true)
}

fn transform_legacy_doc_json(kind: &str, raw: &str) -> Option<String> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let obj = val.as_object()?;
    match kind {
        "pi.mcp.servers" => {
            let next = json!({
                "transport": obj.get("transport").cloned().unwrap_or(Value::Null),
                "alias": obj.get("alias").and_then(Value::as_str).unwrap_or(""),
                "source": obj.get("source").and_then(Value::as_str).unwrap_or(""),
                "token": obj.get("token").or_else(|| obj.get("secret")).cloned().unwrap_or(json!("")),
                "retired": obj.get("retired").cloned().unwrap_or_else(|| json!([])),
                "life": "legacy",
            });
            Some(next.to_string())
        }
        "pi.sessions.session" => {
            let mut next = obj.clone();
            next.entry("main".to_owned()).or_insert_with(|| json!("1"));
            Some(Value::Object(next).to_string())
        }
        "pi.harness.switches" => {
            let arr = obj.get("value")?.as_array()?;
            let mapped: Vec<Value> = arr
                .iter()
                .map(|item| match item.as_str() {
                    Some("ask_role") => json!("ask_elevation"),
                    _ => item.clone(),
                })
                .collect();
            Some(json!({ "value": mapped }).to_string())
        }
        "pi.secrets.vault-custody" => {
            let primary = obj
                .get("primaryVault")
                .or_else(|| obj.get("active"))
                .cloned()
                .unwrap_or(Value::Null);
            Some(json!({ "primaryVault": primary, "activeMigration": Value::Null }).to_string())
        }
        _ => None,
    }
}

pub(crate) fn update_reshaped_column_fingerprints(def_obj: &mut serde_json::Map<String, Value>) {
    let Some(cols) = def_obj.get_mut("columns").and_then(Value::as_object_mut) else {
        return;
    };
    for col in cols.values_mut() {
        let Some(col_obj) = col.as_object_mut() else {
            continue;
        };
        if let Some(fp) = col_obj.get("fingerprint").and_then(Value::as_str)
            && let Some((_, new_fp)) = RESHAPED_JSON_FINGERPRINTS.iter().find(|(old, _)| *old == fp)
        {
            col_obj.insert("fingerprint".to_owned(), json!(*new_fp));
            col_obj.insert("version".to_owned(), json!(1));
        }
    }
}

pub(crate) fn reset_row_version_column(conn: &Connection, table: &str) -> Result<(), MigrateError> {
    if !table_exists(conn, table)? || !column_exists(conn, table, "$v")? {
        return Ok(());
    }
    let sql = format!(r#"UPDATE "{table}" SET "$v" = 1 WHERE "$v" != 1"#);
    conn.execute(&sql, [])
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    Ok(())
}

pub(crate) fn load_catalog(conn: &Connection) -> Result<Vec<(String, String)>, MigrateError> {
    let mut stmt = conn
        .prepare("SELECT name, definition FROM chord_tables ORDER BY name ASC")
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    let iter = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    iter.collect::<Result<Vec<_>, _>>()
        .map_err(|err| MigrateError::Sqlite(err.to_string()))
}

pub(crate) fn table_exists(conn: &Connection, name: &str) -> Result<bool, MigrateError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |r| r.get(0),
        )
        .optional()
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    Ok(found.is_some())
}

fn column_exists(conn: &Connection, table: &str, col_name: &str) -> Result<bool, MigrateError> {
    let sql = format!(r#"PRAGMA table_info("{table}")"#);
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    let names: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    Ok(names.iter().any(|n| n == col_name))
}

pub(crate) fn count_rows_if_exists(conn: &Connection, table: &str) -> Result<usize, MigrateError> {
    if !table_exists(conn, table)? {
        return Ok(0);
    }
    let sql = format!(r#"SELECT COUNT(*) FROM "{table}""#);
    let n: i64 = conn
        .query_row(&sql, [], |r| r.get(0))
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    Ok(usize::try_from(n).unwrap_or(0))
}

pub(crate) fn drop_sql_and_catalog_table(conn: &Connection, table: &str) -> Result<(), MigrateError> {
    let drop_sql = format!(r#"DROP TABLE IF EXISTS "{table}""#);
    conn.execute_batch(&drop_sql)
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    conn.execute("DELETE FROM chord_tables WHERE name = ?1", [table])
        .map_err(|err| MigrateError::Sqlite(err.to_string()))?;
    Ok(())
}

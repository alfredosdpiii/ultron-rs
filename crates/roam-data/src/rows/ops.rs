//! Typed CRUD, key-ordered scans, and index-backed lookups on Chord SQLite tables.

use super::codec::{
    RowRecord, RowValue, decode_row, encode_column_value, encode_key, encode_row_for_put, physical_columns,
};
use crate::schema::{ChordStoreError, ColumnType, StoreTableSchema, quote_ident, version_column};
use crate::sqlite::pragma::ImmediateTx;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use std::collections::BTreeSet;

fn select_columns_sql(schema: &StoreTableSchema) -> String {
    schema
        .columns
        .iter()
        .map(|c| quote_ident(&c.name))
        .collect::<Vec<_>>()
        .join(", ")
}

fn key_where_sql(key: &[String], start_param: usize) -> String {
    key.iter()
        .enumerate()
        .map(|(i, k)| format!("{} = ?{}", quote_ident(k), start_param + i))
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn append_limit_sql(limit: Option<usize>, params: &mut Vec<SqlValue>) -> Result<String, ChordStoreError> {
    let Some(n) = limit else {
        return Ok(String::new());
    };
    let n_i64 = i64::try_from(n).map_err(|_| ChordStoreError::InvalidRow(format!("limit {n} out of range")))?;
    params.push(SqlValue::Integer(n_i64));
    Ok(format!(" LIMIT ?{}", params.len()))
}

/// Inserts a new row stamped with `$v = schema.version`.
pub fn insert_row(conn: &Connection, schema: &StoreTableSchema, row: &RowRecord) -> Result<(), ChordStoreError> {
    let physical = physical_columns(schema);
    let cols_sql = physical.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ");
    let placeholders = (1..=physical.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "INSERT INTO {} ({cols_sql}) VALUES ({placeholders})",
        quote_ident(&schema.sql_name)
    );
    let params = encode_row_for_put(schema, row)?;
    conn.execute(&sql, params_from_iter(params))
        .map_err(ChordStoreError::from_rusqlite)?;
    Ok(())
}

/// Inserts a batch of rows inside a single `BEGIN IMMEDIATE` transaction using a prepared statement.
pub fn insert_rows_batch(
    conn: &Connection,
    schema: &StoreTableSchema,
    rows: &[RowRecord],
) -> Result<(), ChordStoreError> {
    if rows.is_empty() {
        return Ok(());
    }
    let physical = physical_columns(schema);
    let cols_sql = physical.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ");
    let placeholders = (1..=physical.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "INSERT INTO {} ({cols_sql}) VALUES ({placeholders})",
        quote_ident(&schema.sql_name)
    );
    let tx = ImmediateTx::begin(conn)?;
    {
        let mut stmt = tx.conn().prepare(&sql).map_err(ChordStoreError::from_rusqlite)?;
        for row in rows {
            let params = encode_row_for_put(schema, row)?;
            stmt.execute(params_from_iter(params))
                .map_err(ChordStoreError::from_rusqlite)?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Inserts or updates a row by primary key while still enforcing secondary unique indexes.
pub fn upsert_row(conn: &Connection, schema: &StoreTableSchema, row: &RowRecord) -> Result<(), ChordStoreError> {
    let physical = physical_columns(schema);
    let cols_sql = physical.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ");
    let placeholders = (1..=physical.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let pk_set: BTreeSet<&str> = schema.key.iter().map(String::as_str).collect();
    let pk_cols = schema.key.iter().map(|k| quote_ident(k)).collect::<Vec<_>>().join(", ");
    let updates: Vec<String> = physical
        .iter()
        .filter(|c| !pk_set.contains(c.as_str()))
        .map(|c| {
            let q = quote_ident(c);
            format!("{q} = excluded.{q}")
        })
        .collect();
    let sql = format!(
        "INSERT INTO {} ({cols_sql}) VALUES ({placeholders}) ON CONFLICT({pk_cols}) DO UPDATE SET {}",
        quote_ident(&schema.sql_name),
        updates.join(", ")
    );
    let params = encode_row_for_put(schema, row)?;
    conn.execute(&sql, params_from_iter(params))
        .map_err(ChordStoreError::from_rusqlite)?;
    Ok(())
}

pub fn get_row_by_key(
    conn: &Connection,
    schema: &StoreTableSchema,
    key: &[RowValue],
) -> Result<Option<RowRecord>, ChordStoreError> {
    let params = encode_key(schema, key)?;
    let sql = format!(
        "SELECT {} FROM {} WHERE {}",
        select_columns_sql(schema),
        quote_ident(&schema.sql_name),
        key_where_sql(&schema.key, 1)
    );
    conn.query_row(&sql, params_from_iter(params), |r| Ok(decode_row(schema, r)))
        .optional()
        .map_err(ChordStoreError::from_rusqlite)?
        .transpose()
}

/// Updates non-key columns of an existing row identified by `key`.
pub fn update_row(
    conn: &Connection,
    schema: &StoreTableSchema,
    key: &[RowValue],
    patch: &RowRecord,
) -> Result<bool, ChordStoreError> {
    if patch.is_empty() {
        return Ok(get_row_by_key(conn, schema, key)?.is_some());
    }
    let (set_clauses, mut params) = encode_patch_assignments(schema, patch)?;
    let key_start = params.len() + 1;
    params.extend(encode_key(schema, key)?);
    let sql = format!(
        "UPDATE {} SET {} WHERE {}",
        quote_ident(&schema.sql_name),
        set_clauses.join(", "),
        key_where_sql(&schema.key, key_start)
    );
    let changed = conn
        .execute(&sql, params_from_iter(params))
        .map_err(ChordStoreError::from_rusqlite)?;
    Ok(changed > 0)
}

pub(crate) fn encode_patch_assignments(
    schema: &StoreTableSchema,
    patch: &RowRecord,
) -> Result<(Vec<String>, Vec<SqlValue>), ChordStoreError> {
    let indexed_strs = schema.indexed_string_columns();
    let mut set_clauses = Vec::with_capacity(patch.len());
    let mut params = Vec::with_capacity(patch.len());

    for (name, val) in patch {
        if schema.key.iter().any(|k| k == name) {
            return Err(ChordStoreError::InvalidRow(format!(
                "{}: key column {name:?} cannot be updated",
                schema.sql_name
            )));
        }
        let col = schema
            .column(name)
            .ok_or_else(|| ChordStoreError::InvalidRow(format!("{}: unknown column {name:?}", schema.sql_name)))?;
        let encoded = encode_column_value(col, val, indexed_strs.contains(name))?;
        let is_null = matches!(encoded, SqlValue::Null);
        params.push(encoded);
        set_clauses.push(format!("{} = ?{}", quote_ident(name), params.len()));
        if let ColumnType::Json { version } = col.col_type {
            params.push(if is_null {
                SqlValue::Null
            } else {
                SqlValue::Integer(i64::from(version))
            });
            set_clauses.push(format!("{} = ?{}", quote_ident(&version_column(name)), params.len()));
        }
    }
    Ok((set_clauses, params))
}

pub fn delete_row(conn: &Connection, schema: &StoreTableSchema, key: &[RowValue]) -> Result<bool, ChordStoreError> {
    let params = encode_key(schema, key)?;
    let sql = format!(
        "DELETE FROM {} WHERE {}",
        quote_ident(&schema.sql_name),
        key_where_sql(&schema.key, 1)
    );
    let deleted = conn
        .execute(&sql, params_from_iter(params))
        .map_err(ChordStoreError::from_rusqlite)?;
    Ok(deleted > 0)
}

pub fn scan_rows_key_ordered(
    conn: &Connection,
    schema: &StoreTableSchema,
    after_key: Option<&[RowValue]>,
    limit: Option<usize>,
) -> Result<Vec<RowRecord>, ChordStoreError> {
    let mut params = Vec::new();
    let where_sql = if let Some(after) = after_key {
        let key_params = encode_key(schema, after)?;
        let lhs = schema.key.iter().map(|k| quote_ident(k)).collect::<Vec<_>>().join(", ");
        let rhs = (1..=key_params.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        params.extend(key_params);
        if schema.key.len() == 1 {
            format!(" WHERE {lhs} > {rhs}")
        } else {
            format!(" WHERE ({lhs}) > ({rhs})")
        }
    } else {
        String::new()
    };

    let order_sql = schema
        .key
        .iter()
        .map(|k| format!("{} ASC", quote_ident(k)))
        .collect::<Vec<_>>()
        .join(", ");
    let limit_sql = append_limit_sql(limit, &mut params)?;
    let sql = format!(
        "SELECT {} FROM {}{where_sql} ORDER BY {order_sql}{limit_sql}",
        select_columns_sql(schema),
        quote_ident(&schema.sql_name)
    );
    query_rows(conn, schema, &sql, params)
}

pub fn query_by_index(
    conn: &Connection,
    schema: &StoreTableSchema,
    index_name: &str,
    prefix_values: &[RowValue],
    limit: Option<usize>,
) -> Result<Vec<RowRecord>, ChordStoreError> {
    let idx = schema
        .index(index_name)
        .ok_or_else(|| ChordStoreError::InvalidSchema(format!("{}: unknown index {index_name:?}", schema.sql_name)))?;
    if prefix_values.is_empty() || prefix_values.len() > idx.columns.len() {
        return Err(ChordStoreError::InvalidRow(format!(
            "{}: index {index_name:?} expects 1..={} values, got {}",
            schema.sql_name,
            idx.columns.len(),
            prefix_values.len()
        )));
    }

    let mut params = Vec::with_capacity(prefix_values.len() + 1);
    let mut preds = Vec::with_capacity(prefix_values.len());
    for (col_name, val) in idx.columns.iter().zip(prefix_values.iter()) {
        let col = schema.column(col_name).ok_or_else(|| {
            ChordStoreError::InvalidSchema(format!("{}: missing index column {col_name:?}", schema.sql_name))
        })?;
        params.push(encode_column_value(col, val, true)?);
        preds.push(format!("{} = ?{}", quote_ident(col_name), params.len()));
    }

    let order_sql = idx
        .columns
        .iter()
        .chain(schema.key.iter().filter(|k| !idx.columns.contains(k)))
        .map(|c| format!("{} ASC", quote_ident(c)))
        .collect::<Vec<_>>()
        .join(", ");
    let limit_sql = append_limit_sql(limit, &mut params)?;
    let sql = format!(
        "SELECT {} FROM {} WHERE {} ORDER BY {order_sql}{limit_sql}",
        select_columns_sql(schema),
        quote_ident(&schema.sql_name),
        preds.join(" AND ")
    );
    query_rows(conn, schema, &sql, params)
}

fn query_rows(
    conn: &Connection,
    schema: &StoreTableSchema,
    sql: &str,
    params: Vec<SqlValue>,
) -> Result<Vec<RowRecord>, ChordStoreError> {
    let mut stmt = conn.prepare(sql).map_err(ChordStoreError::from_rusqlite)?;
    let mapped = stmt
        .query_map(params_from_iter(params), |r| Ok(decode_row(schema, r)))
        .map_err(ChordStoreError::from_rusqlite)?;
    let mut rows = Vec::new();
    for item in mapped {
        rows.push(item.map_err(ChordStoreError::from_rusqlite)??);
    }
    Ok(rows)
}

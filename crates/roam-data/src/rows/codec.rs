//! Typed row values, strict column validation, NUL-byte rejection on indexed strings, and SQLite cell codecs.

use crate::schema::table_def::MAX_SAFE_INT;
use crate::schema::{ChordStoreError, ColumnDefault, ColumnSpec, ColumnType, StoreTableSchema, version_column};
use roam_core::ports::CHORD_ROW_VERSION_COLUMN;
use rusqlite::Row;
use rusqlite::types::{Value as SqlValue, ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RowValue {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Json(JsonValue),
}

impl RowValue {
    pub fn str(s: impl Into<String>) -> Self {
        Self::Str(s.into())
    }

    pub fn int(n: i64) -> Self {
        Self::Int(n)
    }

    pub fn bool(b: bool) -> Self {
        Self::Bool(b)
    }

    pub fn json(v: JsonValue) -> Self {
        Self::Json(v)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn from_default(default: &ColumnDefault) -> Self {
        match default {
            ColumnDefault::Str(s) => Self::Str(s.clone()),
            ColumnDefault::Int(n) => Self::Int(*n),
            ColumnDefault::Bool(b) => Self::Bool(*b),
        }
    }
}

pub type RowRecord = BTreeMap<String, RowValue>;

pub fn physical_columns(schema: &StoreTableSchema) -> Vec<String> {
    let mut cols: Vec<String> = schema.columns.iter().map(|c| c.name.clone()).collect();
    for col in &schema.columns {
        if matches!(col.col_type, ColumnType::Json { .. }) {
            cols.push(version_column(&col.name));
        }
    }
    cols.push(CHORD_ROW_VERSION_COLUMN.to_owned());
    cols
}

pub fn encode_column_value(col: &ColumnSpec, value: &RowValue, reject_nul: bool) -> Result<SqlValue, ChordStoreError> {
    if value.is_null() {
        if !col.optional {
            return Err(ChordStoreError::InvalidRow(format!(
                "column {:?} is required and cannot be null",
                col.name
            )));
        }
        return Ok(SqlValue::Null);
    }

    match (&col.col_type, value) {
        (ColumnType::Str, RowValue::Str(s)) => {
            if reject_nul && s.as_bytes().contains(&0) {
                return Err(ChordStoreError::InvalidRow(format!(
                    "indexed string column {:?} must not contain NUL bytes",
                    col.name
                )));
            }
            Ok(SqlValue::Text(s.clone()))
        }
        (ColumnType::Int, RowValue::Int(n)) => {
            if !(-MAX_SAFE_INT..=MAX_SAFE_INT).contains(n) {
                return Err(ChordStoreError::InvalidRow(format!(
                    "integer column {:?} value {n} outside safe range",
                    col.name
                )));
            }
            Ok(SqlValue::Integer(*n))
        }
        (ColumnType::Bool, RowValue::Bool(b)) => Ok(SqlValue::Integer(i64::from(*b))),
        (ColumnType::Json { .. }, RowValue::Json(v)) => Ok(SqlValue::Text(v.to_string())),
        (ColumnType::Json { .. }, RowValue::Str(s)) => Ok(SqlValue::Text(JsonValue::String(s.clone()).to_string())),
        (ColumnType::Json { .. }, RowValue::Int(n)) => Ok(SqlValue::Text(JsonValue::from(*n).to_string())),
        (ColumnType::Json { .. }, RowValue::Bool(b)) => Ok(SqlValue::Text(JsonValue::Bool(*b).to_string())),
        _ => Err(ChordStoreError::InvalidRow(format!(
            "column {:?} received mismatched value type",
            col.name
        ))),
    }
}

/// Validates and encodes a full row into physical SQLite bind parameters:
/// `[declared cols..., json $v cols..., "$v"]`.
pub fn encode_row_for_put(schema: &StoreTableSchema, row: &RowRecord) -> Result<Vec<SqlValue>, ChordStoreError> {
    let known: BTreeSet<&str> = schema.columns.iter().map(|c| c.name.as_str()).collect();
    if let Some(unknown) = row.keys().find(|f| !known.contains(f.as_str())) {
        return Err(ChordStoreError::InvalidRow(format!(
            "{}: unknown column {unknown:?}",
            schema.sql_name
        )));
    }

    let indexed_strs = schema.indexed_string_columns();
    let mut params = Vec::with_capacity(schema.columns.len() + 2);
    let mut json_versions = Vec::new();

    for col in &schema.columns {
        let effective = match row.get(&col.name).filter(|v| !v.is_null()) {
            Some(v) => v.clone(),
            None => col.default.as_ref().map_or(RowValue::Null, RowValue::from_default),
        };
        let sql_val = encode_column_value(col, &effective, indexed_strs.contains(&col.name))?;
        if let ColumnType::Json { version } = col.col_type {
            let v_cell = match sql_val {
                SqlValue::Null => SqlValue::Null,
                _ => SqlValue::Integer(i64::from(version)),
            };
            json_versions.push(v_cell);
        }
        params.push(sql_val);
    }

    params.extend(json_versions);
    params.push(SqlValue::Integer(i64::from(schema.version)));
    Ok(params)
}

pub fn encode_key(schema: &StoreTableSchema, key_values: &[RowValue]) -> Result<Vec<SqlValue>, ChordStoreError> {
    if key_values.len() != schema.key.len() {
        return Err(ChordStoreError::InvalidRow(format!(
            "{}: expected {} key column(s), got {}",
            schema.sql_name,
            schema.key.len(),
            key_values.len()
        )));
    }
    let mut params = Vec::with_capacity(key_values.len());
    for (col_name, val) in schema.key.iter().zip(key_values.iter()) {
        let col = schema.column(col_name).ok_or_else(|| {
            ChordStoreError::InvalidSchema(format!("{}: missing key column {col_name:?}", schema.sql_name))
        })?;
        params.push(encode_column_value(col, val, true)?);
    }
    Ok(params)
}

pub fn decode_row(schema: &StoreTableSchema, sql_row: &Row<'_>) -> Result<RowRecord, ChordStoreError> {
    let mut out = RowRecord::new();
    for (idx, col) in schema.columns.iter().enumerate() {
        let val_ref = sql_row.get_ref(idx).map_err(ChordStoreError::from_rusqlite)?;
        if matches!(val_ref, ValueRef::Null) {
            continue;
        }
        out.insert(col.name.clone(), decode_cell(col, val_ref)?);
    }
    Ok(out)
}

fn decode_cell(col: &ColumnSpec, val_ref: ValueRef<'_>) -> Result<RowValue, ChordStoreError> {
    match (&col.col_type, val_ref) {
        (ColumnType::Str, ValueRef::Text(bytes)) => {
            let s = std::str::from_utf8(bytes)
                .map_err(|err| ChordStoreError::InvalidRow(format!("column {:?}: {err}", col.name)))?;
            Ok(RowValue::Str(s.to_owned()))
        }
        (ColumnType::Int, ValueRef::Integer(n)) => Ok(RowValue::Int(n)),
        (ColumnType::Bool, ValueRef::Integer(n)) => match n {
            0 => Ok(RowValue::Bool(false)),
            1 => Ok(RowValue::Bool(true)),
            other => Err(ChordStoreError::InvalidRow(format!(
                "bool column {:?} has invalid integer {other}",
                col.name
            ))),
        },
        (ColumnType::Json { .. }, ValueRef::Text(bytes)) => {
            let parsed: JsonValue = serde_json::from_slice(bytes)
                .map_err(|err| ChordStoreError::InvalidRow(format!("json column {:?}: {err}", col.name)))?;
            Ok(RowValue::Json(parsed))
        }
        _ => Err(ChordStoreError::InvalidRow(format!(
            "column {:?} stored unexpected sqlite type",
            col.name
        ))),
    }
}

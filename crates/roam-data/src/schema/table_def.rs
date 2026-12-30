//! Declared Chord table schemas, identifier validation, recorded catalog definitions, and SQL DDL rendering.

use super::{ChordStoreError, table_fingerprint};
use crate::migration::TableEvolution;
use roam_core::ports::CHORD_ROW_VERSION_COLUMN;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_SAFE_INT: i64 = (1_i64 << 53) - 1;
pub const HOST_INDEX_NAME: &str = "host";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ColumnType {
    Str,
    Int,
    Bool,
    Json { version: u32 },
}

impl ColumnType {
    fn is_key_type(&self) -> bool {
        matches!(self, Self::Str | Self::Int)
    }

    fn is_index_type(&self) -> bool {
        matches!(self, Self::Str | Self::Int | Self::Bool)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ColumnDefault {
    Str(String),
    Int(i64),
    Bool(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnSpec {
    pub name: String,
    pub col_type: ColumnType,
    pub optional: bool,
    pub default: Option<ColumnDefault>,
    pub host_kind: Option<String>,
}

impl ColumnSpec {
    pub fn str(name: impl Into<String>) -> Self {
        Self::typed(name.into(), ColumnType::Str)
    }

    pub fn int(name: impl Into<String>) -> Self {
        Self::typed(name.into(), ColumnType::Int)
    }

    pub fn bool(name: impl Into<String>) -> Self {
        Self::typed(name.into(), ColumnType::Bool)
    }

    pub fn json(name: impl Into<String>, version: u32) -> Self {
        Self::typed(name.into(), ColumnType::Json { version })
    }

    fn typed(name: String, col_type: ColumnType) -> Self {
        Self {
            name,
            col_type,
            optional: false,
            default: None,
            host_kind: None,
        }
    }

    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    pub fn with_default(mut self, default: ColumnDefault) -> Self {
        self.default = Some(default);
        self
    }

    pub fn with_host_kind(mut self, host_kind: impl Into<String>) -> Self {
        self.host_kind = Some(host_kind.into());
        self
    }

    pub fn to_recorded(&self) -> RecordedColumn {
        let (col_type, json_version) = match self.col_type {
            ColumnType::Str => ("str".to_owned(), None),
            ColumnType::Int => ("int".to_owned(), None),
            ColumnType::Bool => ("bool".to_owned(), None),
            ColumnType::Json { version } => ("json".to_owned(), Some(version)),
        };
        RecordedColumn {
            col_type,
            optional: self.optional,
            default: self.default.clone(),
            json_version,
            host_kind: self.host_kind.clone(),
        }
    }

    fn validate(&self, sql_name: &str) -> Result<(), ChordStoreError> {
        validate_identifier(&self.name, "column")?;
        if let ColumnType::Json { version } = self.col_type
            && (version < 1 || self.default.is_some())
        {
            return Err(ChordStoreError::InvalidSchema(format!(
                "{sql_name}: json column {:?} requires version >= 1 and no scalar default",
                self.name
            )));
        }
        if self.host_kind.is_some() && (self.optional || !matches!(self.col_type, ColumnType::Str)) {
            return Err(ChordStoreError::InvalidSchema(format!(
                "{sql_name}: host column {:?} must be non-optional Str",
                self.name
            )));
        }
        if let Some(default) = &self.default {
            let valid = match (&self.col_type, default) {
                (ColumnType::Str, ColumnDefault::Str(_)) => true,
                (ColumnType::Bool, ColumnDefault::Bool(_)) => true,
                (ColumnType::Int, ColumnDefault::Int(n)) => (-MAX_SAFE_INT..=MAX_SAFE_INT).contains(n),
                _ => false,
            };
            if !valid {
                return Err(ChordStoreError::InvalidSchema(format!(
                    "{sql_name}: column {:?} has invalid default",
                    self.name
                )));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSpec {
    pub name: String,
    pub columns: Vec<String>,
    #[serde(default)]
    pub unique: bool,
}

impl IndexSpec {
    pub fn new(name: impl Into<String>, columns: Vec<String>) -> Self {
        Self {
            name: name.into(),
            columns,
            unique: false,
        }
    }

    pub fn unique(name: impl Into<String>, columns: Vec<String>) -> Self {
        Self {
            name: name.into(),
            columns,
            unique: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableState {
    Ready,
    Migrating,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedColumn {
    #[serde(rename = "type")]
    pub col_type: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ColumnDefault>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_kind: Option<String>,
}

impl RecordedColumn {
    pub fn to_canonical_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("type".to_owned(), Value::String(self.col_type.clone()));
        if self.optional {
            map.insert("optional".to_owned(), Value::Bool(true));
        }
        if let Some(default) = &self.default {
            let v = match default {
                ColumnDefault::Str(s) => Value::String(s.clone()),
                ColumnDefault::Int(n) => Value::from(*n),
                ColumnDefault::Bool(b) => Value::Bool(*b),
            };
            map.insert("default".to_owned(), v);
        }
        if let Some(version) = self.json_version {
            map.insert("jsonVersion".to_owned(), Value::from(version));
        }
        if let Some(host_kind) = &self.host_kind {
            map.insert("hostKind".to_owned(), Value::String(host_kind.clone()));
        }
        Value::Object(map)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedIndex {
    pub columns: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unique: bool,
}

impl RecordedIndex {
    pub fn to_canonical_json(&self) -> Value {
        if !self.unique {
            return Value::Array(self.columns.iter().cloned().map(Value::String).collect());
        }
        let mut map = Map::new();
        map.insert(
            "columns".to_owned(),
            Value::Array(self.columns.iter().cloned().map(Value::String).collect()),
        );
        map.insert("unique".to_owned(), Value::Bool(true));
        Value::Object(map)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedTable {
    pub name: String,
    pub version: u32,
    pub state: TableState,
    pub columns: BTreeMap<String, RecordedColumn>,
    pub key: Vec<String>,
    pub indexes: BTreeMap<String, RecordedIndex>,
    pub fingerprint: String,
}

#[derive(Clone, Debug)]
pub struct StoreTableSchema {
    pub owner: String,
    pub name: String,
    pub sql_name: String,
    pub version: u32,
    pub columns: Vec<ColumnSpec>,
    pub key: Vec<String>,
    pub indexes: Vec<IndexSpec>,
    pub fingerprint: String,
    pub evolution: Option<Box<TableEvolution>>,
}

impl StoreTableSchema {
    pub fn define(
        owner: impl Into<String>,
        name: impl Into<String>,
        version: u32,
        columns: Vec<ColumnSpec>,
        key: Vec<String>,
        indexes: Vec<IndexSpec>,
    ) -> Result<Self, ChordStoreError> {
        Self::build(owner.into(), name.into(), version, columns, key, indexes, None)
    }

    pub fn with_evolution(
        owner: impl Into<String>,
        name: impl Into<String>,
        version: u32,
        columns: Vec<ColumnSpec>,
        key: Vec<String>,
        indexes: Vec<IndexSpec>,
        evolution: TableEvolution,
    ) -> Result<Self, ChordStoreError> {
        let owner_s = owner.into();
        let name_s = name.into();
        if evolution.previous.sql_name != table_sql_name(&owner_s, &name_s) {
            return Err(ChordStoreError::InvalidSchema(
                "evolved table must keep the same owner and table name as previous version".to_owned(),
            ));
        }
        if version <= evolution.previous.version {
            return Err(ChordStoreError::InvalidSchema(format!(
                "{owner_s}:{name_s}: evolved version {version} must exceed previous version {}",
                evolution.previous.version
            )));
        }
        Self::build(
            owner_s,
            name_s,
            version,
            columns,
            key,
            indexes,
            Some(Box::new(evolution)),
        )
    }

    fn build(
        owner: String,
        name: String,
        version: u32,
        columns: Vec<ColumnSpec>,
        key: Vec<String>,
        mut indexes: Vec<IndexSpec>,
        evolution: Option<Box<TableEvolution>>,
    ) -> Result<Self, ChordStoreError> {
        validate_owner_name(&owner)?;
        validate_identifier(&name, "table")?;
        if version < 1 {
            return Err(ChordStoreError::InvalidSchema(format!(
                "{owner}:{name}: version must be >= 1, got {version}"
            )));
        }
        let sql_name = table_sql_name(&owner, &name);
        let (by_name, host_col) = index_and_validate_columns(&sql_name, &columns)?;
        checked_column_list(&sql_name, &by_name, &key, "primary key", ColumnType::is_key_type)?;

        let mut seen_idx = BTreeSet::new();
        for idx in &indexes {
            validate_identifier(&idx.name, "index")?;
            if !seen_idx.insert(idx.name.as_str()) {
                return Err(ChordStoreError::InvalidSchema(format!(
                    "{sql_name}: duplicate index {:?}",
                    idx.name
                )));
            }
            checked_column_list(&sql_name, &by_name, &idx.columns, &idx.name, ColumnType::is_index_type)?;
        }
        apply_host_index_rule(&sql_name, host_col.as_deref(), &key, &mut indexes)?;

        let fingerprint = table_fingerprint(&recorded_columns_map(&columns), &key, &recorded_indexes_map(&indexes));
        Ok(Self {
            owner,
            name,
            sql_name,
            version,
            columns,
            key,
            indexes,
            fingerprint,
            evolution,
        })
    }

    pub fn column(&self, name: &str) -> Option<&ColumnSpec> {
        self.columns.iter().find(|c| c.name == name)
    }

    pub fn index(&self, name: &str) -> Option<&IndexSpec> {
        self.indexes.iter().find(|i| i.name == name)
    }

    pub fn indexed_string_columns(&self) -> BTreeSet<String> {
        let index_cols = self.indexes.iter().flat_map(|i| i.columns.iter());
        self.key
            .iter()
            .chain(index_cols)
            .filter(|name| {
                self.column(name)
                    .is_some_and(|col| matches!(col.col_type, ColumnType::Str))
            })
            .cloned()
            .collect()
    }

    pub fn to_recorded(&self, state: TableState) -> RecordedTable {
        self.to_recorded_with_columns(self, state)
    }

    pub fn to_recorded_with_columns(&self, columns_schema: &StoreTableSchema, state: TableState) -> RecordedTable {
        RecordedTable {
            name: self.sql_name.clone(),
            version: self.version,
            state,
            columns: recorded_columns_map(&columns_schema.columns),
            key: columns_schema.key.clone(),
            indexes: recorded_indexes_map(&columns_schema.indexes),
            fingerprint: self.fingerprint.clone(),
        }
    }
}

fn index_and_validate_columns<'a>(
    sql_name: &str,
    columns: &'a [ColumnSpec],
) -> Result<(BTreeMap<&'a str, &'a ColumnSpec>, Option<String>), ChordStoreError> {
    if columns.is_empty() {
        return Err(ChordStoreError::InvalidSchema(format!(
            "{sql_name}: table must declare at least one column"
        )));
    }
    let mut by_name = BTreeMap::new();
    let mut host_col = None;
    for col in columns {
        col.validate(sql_name)?;
        if by_name.insert(col.name.as_str(), col).is_some() {
            return Err(ChordStoreError::InvalidSchema(format!(
                "{sql_name}: duplicate column {:?}",
                col.name
            )));
        }
        if col.host_kind.is_some() {
            if host_col.is_some() {
                return Err(ChordStoreError::InvalidSchema(format!(
                    "{sql_name}: table may declare at most one host column"
                )));
            }
            host_col = Some(col.name.clone());
        }
    }
    Ok((by_name, host_col))
}

fn checked_column_list(
    sql_name: &str,
    by_name: &BTreeMap<&str, &ColumnSpec>,
    names: &[String],
    context: &str,
    allow_type: fn(&ColumnType) -> bool,
) -> Result<(), ChordStoreError> {
    if names.is_empty() {
        return Err(ChordStoreError::InvalidSchema(format!(
            "{sql_name}: {context} must have at least one column"
        )));
    }
    let mut seen = BTreeSet::new();
    for name in names {
        if !seen.insert(name.as_str()) {
            return Err(ChordStoreError::InvalidSchema(format!(
                "{sql_name}: {context} repeats column {name:?}"
            )));
        }
        let col = by_name.get(name.as_str()).copied().ok_or_else(|| {
            ChordStoreError::InvalidSchema(format!("{sql_name}: {context} references unknown column {name:?}"))
        })?;
        if col.optional || !allow_type(&col.col_type) {
            return Err(ChordStoreError::InvalidSchema(format!(
                "{sql_name}: {context} column {name:?} has disallowed type or optionality"
            )));
        }
    }
    Ok(())
}

fn apply_host_index_rule(
    sql_name: &str,
    host_col: Option<&str>,
    key: &[String],
    indexes: &mut Vec<IndexSpec>,
) -> Result<(), ChordStoreError> {
    let existing = indexes.iter().find(|i| i.name == HOST_INDEX_NAME);
    let Some(host_name) = host_col else {
        if existing.is_some() {
            return Err(ChordStoreError::InvalidSchema(format!(
                "{sql_name}: index \"{HOST_INDEX_NAME}\" is reserved for tables with a host column"
            )));
        }
        return Ok(());
    };
    let needs_index = key.first().map(String::as_str) != Some(host_name);
    if let Some(idx) = existing {
        if !needs_index || idx.unique || idx.columns.as_slice() != [host_name] {
            return Err(ChordStoreError::InvalidSchema(format!(
                "{sql_name}: index \"{HOST_INDEX_NAME}\" is reserved for the host column"
            )));
        }
    } else if needs_index {
        indexes.push(IndexSpec::new(HOST_INDEX_NAME, vec![host_name.to_owned()]));
    }
    Ok(())
}

fn recorded_columns_map(columns: &[ColumnSpec]) -> BTreeMap<String, RecordedColumn> {
    columns.iter().map(|c| (c.name.clone(), c.to_recorded())).collect()
}

fn recorded_indexes_map(indexes: &[IndexSpec]) -> BTreeMap<String, RecordedIndex> {
    indexes
        .iter()
        .map(|i| {
            (
                i.name.clone(),
                RecordedIndex {
                    columns: i.columns.clone(),
                    unique: i.unique,
                },
            )
        })
        .collect()
}

pub fn validate_identifier(name: &str, kind: &str) -> Result<(), ChordStoreError> {
    if name.is_empty() || name == CHORD_ROW_VERSION_COLUMN {
        return Err(ChordStoreError::InvalidSchema(format!(
            "invalid {kind} name {name:?}: reserved or empty"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(ChordStoreError::InvalidSchema(format!(
            "invalid {kind} name {name:?}: must match [a-z0-9_]+"
        )));
    }
    if name.starts_with("sqlite_") || (kind == "table" && name.starts_with("chord_")) {
        return Err(ChordStoreError::InvalidSchema(format!(
            "invalid {kind} name {name:?}: reserved prefix"
        )));
    }
    Ok(())
}

pub fn validate_owner_name(owner: &str) -> Result<(), ChordStoreError> {
    if owner.is_empty()
        || !owner
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-' || b == b'.')
    {
        return Err(ChordStoreError::InvalidSchema(format!(
            "invalid table owner {owner:?}: must match [a-z0-9_.-]+"
        )));
    }
    let lower = owner.to_ascii_lowercase();
    if lower.starts_with("sqlite_") || lower.starts_with("chord_") {
        return Err(ChordStoreError::InvalidSchema(format!(
            "invalid table owner {owner:?}: reserved prefix"
        )));
    }
    Ok(())
}

pub fn table_sql_name(owner: &str, table: &str) -> String {
    format!("{owner}:{table}")
}

pub fn version_column(column: &str) -> String {
    format!("{column}$v")
}

pub fn quote_ident(name: &str) -> String {
    let escaped = name.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

pub fn column_sql(name: &str, col: &RecordedColumn) -> Result<Vec<String>, ChordStoreError> {
    let nullability = if col.optional { "" } else { " NOT NULL" };
    let defaulted = match &col.default {
        None => String::new(),
        Some(ColumnDefault::Str(s)) => {
            let escaped = s.replace('\'', "''");
            format!(" DEFAULT '{escaped}'")
        }
        Some(ColumnDefault::Int(n)) => format!(" DEFAULT {n}"),
        Some(ColumnDefault::Bool(b)) => format!(" DEFAULT {}", i32::from(*b)),
    };
    let id = quote_ident(name);
    match col.col_type.as_str() {
        "str" => Ok(vec![format!("{id} TEXT{nullability}{defaulted}")]),
        "int" => Ok(vec![format!(
            "{id} INTEGER{nullability}{defaulted} CHECK ({id} BETWEEN {} AND {})",
            -MAX_SAFE_INT, MAX_SAFE_INT
        )]),
        "bool" => Ok(vec![format!(
            "{id} INTEGER{nullability}{defaulted} CHECK ({id} IN (0, 1))"
        )]),
        "json" => {
            let v_id = quote_ident(&version_column(name));
            Ok(vec![
                format!("{id} TEXT{nullability}"),
                format!("{v_id} INTEGER{nullability}"),
            ])
        }
        other => Err(ChordStoreError::InvalidSchema(format!(
            "unknown column type {other:?} for column {name:?}"
        ))),
    }
}

pub fn create_table_sql(schema: &StoreTableSchema) -> Result<String, ChordStoreError> {
    let mut defs = Vec::new();
    for col in &schema.columns {
        defs.extend(column_sql(&col.name, &col.to_recorded())?);
    }
    defs.push(format!("{} INTEGER NOT NULL", quote_ident(CHORD_ROW_VERSION_COLUMN)));
    let pk_cols: Vec<String> = schema.key.iter().map(|k| quote_ident(k)).collect();
    defs.push(format!("PRIMARY KEY ({})", pk_cols.join(", ")));

    let is_single_int_pk = schema.key.len() == 1
        && schema
            .column(&schema.key[0])
            .is_some_and(|c| matches!(c.col_type, ColumnType::Int));
    let suffix = if is_single_int_pk {
        "STRICT"
    } else {
        "STRICT, WITHOUT ROWID"
    };
    Ok(format!(
        "CREATE TABLE {} ({}) {suffix}",
        quote_ident(&schema.sql_name),
        defs.join(", ")
    ))
}

pub fn create_index_sql(sql_table: &str, index: &IndexSpec, key: &[String]) -> String {
    let idx_name = quote_ident(&format!("{sql_table}:{}", index.name));
    let table_id = quote_ident(sql_table);
    let cols: Vec<String> = if index.unique {
        index.columns.iter().map(|c| quote_ident(c)).collect()
    } else {
        let mut all = index.columns.clone();
        for k in key {
            if !all.contains(k) {
                all.push(k.clone());
            }
        }
        all.iter().map(|c| quote_ident(c)).collect()
    };
    let unique_kw = if index.unique { "UNIQUE " } else { "" };
    format!("CREATE {unique_kw}INDEX {idx_name} ON {table_id} ({})", cols.join(", "))
}

pub fn drop_index_sql(sql_table: &str, index_name: &str) -> String {
    let idx_name = quote_ident(&format!("{sql_table}:{index_name}"));
    format!("DROP INDEX {idx_name}")
}

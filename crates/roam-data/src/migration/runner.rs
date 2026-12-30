//! Atomic (A) / chunked `$v < N` / (Z) eager migration execution with resumable crash recovery.

use super::plan::{DataStep, MigrationStart, RowPatchFn, TableEdit, TablePlan, WhereCondition, plan_table};
use crate::rows::ops::encode_patch_assignments;
use crate::rows::{RowRecord, RowValue, decode_row, encode_column_value, encode_key};
use crate::schema::{
    ChordStoreError, ColumnType, RecordedIndex, RecordedTable, StoreTableSchema, TableState, column_sql,
    create_index_sql, create_table_sql, drop_index_sql, quote_ident, version_column,
};
use crate::sqlite::pragma::ImmediateTx;
use roam_core::ports::CHORD_ROW_VERSION_COLUMN;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use std::collections::{BTreeMap, BTreeSet};

/// Optional observation/fault-injection hook invoked immediately after each chunk commits.
pub trait MigrationHook {
    fn on_chunk_committed(
        &self,
        _table: &str,
        _version: u32,
        _chunk_index: usize,
        _rows_in_chunk: usize,
    ) -> Result<(), ChordStoreError> {
        Ok(())
    }
}

pub struct NoopMigrationHook;

impl MigrationHook for NoopMigrationHook {}

impl TableEdit {
    pub fn apply(
        &self,
        conn: &Connection,
        sql_name: &str,
        recorded: &mut RecordedTable,
    ) -> Result<(), ChordStoreError> {
        let table_id = quote_ident(sql_name);
        match self {
            Self::RenameColumn { from, to } => apply_rename(conn, &table_id, recorded, from, to),
            Self::AddColumn { spec, default } => apply_add(conn, &table_id, recorded, spec, default.as_ref()),
            Self::DropColumn { name } => apply_drop(conn, &table_id, recorded, name),
            Self::ChangeJson { name, new_version } => {
                if let Some(col) = recorded.columns.get_mut(name) {
                    col.json_version = Some(*new_version);
                }
                Ok(())
            }
            Self::CreateIndex(idx) => {
                conn.execute_batch(&create_index_sql(sql_name, idx, &recorded.key))
                    .map_err(ChordStoreError::from_rusqlite)?;
                recorded.indexes.insert(
                    idx.name.clone(),
                    RecordedIndex {
                        columns: idx.columns.clone(),
                        unique: idx.unique,
                    },
                );
                Ok(())
            }
            Self::DropIndex { name } => {
                conn.execute_batch(&drop_index_sql(sql_name, name))
                    .map_err(ChordStoreError::from_rusqlite)?;
                recorded.indexes.remove(name);
                Ok(())
            }
        }
    }
}

pub(crate) struct MigrationRunner<'a> {
    conn: &'a Connection,
    chunk_size: usize,
    hook: &'a dyn MigrationHook,
}

impl<'a> MigrationRunner<'a> {
    fn migrate_version(&self, target: &StoreTableSchema, start: MigrationStart) -> Result<(), ChordStoreError> {
        let migration = target.evolution.as_deref().map(|e| &e.migration).ok_or_else(|| {
            ChordStoreError::InvalidSchema(format!(
                "{}: missing evolution metadata for version {}",
                target.sql_name, target.version
            ))
        })?;

        let Some(step) = &migration.step else {
            let tx = ImmediateTx::begin(self.conn)?;
            apply_edits_and_record(
                tx.conn(),
                &target.sql_name,
                &migration.before,
                &migration.after,
                &target.to_recorded(TableState::Ready),
            )?;
            return Ok(tx.commit()?);
        };

        if start == MigrationStart::Begin {
            let tx = ImmediateTx::begin(self.conn)?;
            let migrating = target.to_recorded_with_columns(step.intermediate_schema(), TableState::Migrating);
            apply_edits_and_record(tx.conn(), &target.sql_name, &migration.before, &[], &migrating)?;
            tx.commit()?;
        }

        self.run_step(target, step, &migration.after)
    }

    pub fn run_step(
        &self,
        target: &StoreTableSchema,
        step: &DataStep,
        after_edits: &[TableEdit],
    ) -> Result<(), ChordStoreError> {
        match step {
            DataStep::Update {
                intermediate_schema,
                filter,
                set_values,
            } => run_update_step(
                self.conn,
                target,
                intermediate_schema,
                filter.as_ref(),
                set_values,
                after_edits,
            ),
            DataStep::Rows {
                intermediate_schema,
                patch,
            } => self.run_rows_step(target, intermediate_schema, patch, after_edits),
        }
    }

    pub fn run_rows_step(
        &self,
        target: &StoreTableSchema,
        intermediate: &StoreTableSchema,
        patch: &RowPatchFn,
        after_edits: &[TableEdit],
    ) -> Result<(), ChordStoreError> {
        let mut after_key: Option<Vec<RowValue>> = None;
        let mut chunk_index: usize = 0;

        loop {
            let mut rows = fetch_unmigrated_chunk(
                self.conn,
                intermediate,
                target.version,
                after_key.as_deref(),
                self.chunk_size,
            )?;
            let is_last = rows.len() <= self.chunk_size;
            if !is_last {
                rows.truncate(self.chunk_size);
            }

            let mut updates = Vec::with_capacity(rows.len());
            for row in &rows {
                updates.push((extract_key(intermediate, row)?, patch(row)?));
            }

            {
                let tx = ImmediateTx::begin(self.conn)?;
                apply_row_patches(tx.conn(), intermediate, target.version, &updates)?;
                if is_last {
                    apply_edits_and_record(
                        tx.conn(),
                        &target.sql_name,
                        after_edits,
                        &[],
                        &target.to_recorded(TableState::Ready),
                    )?;
                }
                tx.commit()?;
            }

            chunk_index += 1;
            self.hook
                .on_chunk_committed(&target.sql_name, target.version, chunk_index, updates.len())?;

            if is_last {
                return Ok(());
            }
            after_key = updates.last().map(|(k, _)| k.clone());
        }
    }
}

pub fn load_recorded_tables(conn: &Connection) -> Result<BTreeMap<String, RecordedTable>, ChordStoreError> {
    let mut stmt = conn
        .prepare("SELECT name, definition FROM chord_tables ORDER BY name ASC")
        .map_err(ChordStoreError::from_rusqlite)?;
    let mapped = stmt
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(ChordStoreError::from_rusqlite)?;
    let mut out = BTreeMap::new();
    for entry in mapped {
        let (name, def_json) = entry.map_err(ChordStoreError::from_rusqlite)?;
        let recorded: RecordedTable = serde_json::from_str(&def_json)
            .map_err(|err| ChordStoreError::InvalidSchema(format!("corrupt chord_tables entry for {name:?}: {err}")))?;
        out.insert(name, recorded);
    }
    Ok(out)
}

pub fn load_recorded_table(conn: &Connection, sql_name: &str) -> Result<Option<RecordedTable>, ChordStoreError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT definition FROM chord_tables WHERE name = ?1",
            [sql_name],
            |row| row.get(0),
        )
        .optional()
        .map_err(ChordStoreError::from_rusqlite)?;
    raw.map(|json| {
        serde_json::from_str(&json).map_err(|err| {
            ChordStoreError::InvalidSchema(format!("corrupt chord_tables entry for {sql_name:?}: {err}"))
        })
    })
    .transpose()
}

fn upsert_recorded_table(conn: &Connection, recorded: &RecordedTable) -> Result<(), ChordStoreError> {
    let json = serde_json::to_string(recorded)
        .map_err(|err| ChordStoreError::InvalidSchema(format!("failed to serialize table record: {err}")))?;
    conn.execute(
        "INSERT OR REPLACE INTO chord_tables (name, definition) VALUES (?1, ?2)",
        (&recorded.name, &json),
    )
    .map_err(ChordStoreError::from_rusqlite)?;
    Ok(())
}

/// Validates ALL target table plans before writing anything, then creates or migrates each table.
pub fn prepare_tables(
    conn: &Connection,
    schemas: &[StoreTableSchema],
    chunk_size: usize,
    hook: &dyn MigrationHook,
) -> Result<(), ChordStoreError> {
    if chunk_size == 0 {
        return Err(ChordStoreError::InvalidSchema(
            "migration chunk_size must be >= 1".to_owned(),
        ));
    }

    let recorded = load_recorded_tables(conn)?;
    let mut seen = BTreeSet::new();
    let mut plans = Vec::with_capacity(schemas.len());
    for schema in schemas {
        if !seen.insert(schema.sql_name.as_str()) {
            return Err(ChordStoreError::InvalidSchema(format!(
                "duplicate table declaration {:?}",
                schema.sql_name
            )));
        }
        plans.push((schema, plan_table(schema, recorded.get(&schema.sql_name))?));
    }

    let runner = MigrationRunner { conn, chunk_size, hook };
    for (schema, plan) in plans {
        match plan {
            TablePlan::Ready => {}
            TablePlan::Create => create_table_atomic(conn, schema)?,
            TablePlan::Migrate { versions, first } => {
                for (idx, version_schema) in versions.iter().enumerate() {
                    let start = if idx == 0 { first } else { MigrationStart::Begin };
                    runner.migrate_version(version_schema, start)?;
                }
            }
        }
    }
    Ok(())
}

fn create_table_atomic(conn: &Connection, schema: &StoreTableSchema) -> Result<(), ChordStoreError> {
    let tx = ImmediateTx::begin(conn)?;
    tx.conn()
        .execute_batch(&create_table_sql(schema)?)
        .map_err(ChordStoreError::from_rusqlite)?;
    for idx in &schema.indexes {
        tx.conn()
            .execute_batch(&create_index_sql(&schema.sql_name, idx, &schema.key))
            .map_err(ChordStoreError::from_rusqlite)?;
    }
    upsert_recorded_table(tx.conn(), &schema.to_recorded(TableState::Ready))?;
    tx.commit()?;
    Ok(())
}

fn apply_edits_and_record(
    conn: &Connection,
    sql_name: &str,
    first_edits: &[TableEdit],
    second_edits: &[TableEdit],
    recorded: &RecordedTable,
) -> Result<(), ChordStoreError> {
    let mut current = load_recorded_or_err(conn, sql_name)?;
    for edit in first_edits.iter().chain(second_edits.iter()) {
        edit.apply(conn, sql_name, &mut current)?;
    }
    upsert_recorded_table(conn, recorded)
}

pub(crate) fn run_update_step(
    conn: &Connection,
    target: &StoreTableSchema,
    intermediate: &StoreTableSchema,
    filter: Option<&WhereCondition>,
    set_values: &RowRecord,
    after_edits: &[TableEdit],
) -> Result<(), ChordStoreError> {
    let (mut set_clauses, mut params) = encode_patch_assignments(intermediate, set_values)?;
    params.push(SqlValue::Integer(i64::from(target.version)));
    set_clauses.push(format!("{} = ?{}", quote_ident(CHORD_ROW_VERSION_COLUMN), params.len()));

    params.push(SqlValue::Integer(i64::from(target.version)));
    let mut where_sql = format!("{} < ?{}", quote_ident(CHORD_ROW_VERSION_COLUMN), params.len());
    if let Some(cond) = filter {
        where_sql = format!(
            "({where_sql}) AND ({})",
            encode_where_condition(intermediate, cond, &mut params)?
        );
    }

    let sql = format!(
        "UPDATE {} SET {} WHERE {where_sql}",
        quote_ident(&target.sql_name),
        set_clauses.join(", ")
    );
    let tx = ImmediateTx::begin(conn)?;
    tx.conn()
        .execute(&sql, params_from_iter(params))
        .map_err(ChordStoreError::from_rusqlite)?;
    apply_edits_and_record(
        tx.conn(),
        &target.sql_name,
        after_edits,
        &[],
        &target.to_recorded(TableState::Ready),
    )?;
    tx.commit()?;
    Ok(())
}

fn fetch_unmigrated_chunk(
    conn: &Connection,
    schema: &StoreTableSchema,
    target_version: u32,
    after_key: Option<&[RowValue]>,
    chunk_size: usize,
) -> Result<Vec<RowRecord>, ChordStoreError> {
    let mut params = vec![SqlValue::Integer(i64::from(target_version))];
    let mut where_sql = format!("{} < ?1", quote_ident(CHORD_ROW_VERSION_COLUMN));

    if let Some(after) = after_key {
        let key_params = encode_key(schema, after)?;
        let lhs = schema.key.iter().map(|k| quote_ident(k)).collect::<Vec<_>>().join(", ");
        let rhs = (2..2 + key_params.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        params.extend(key_params);
        let cmp = if schema.key.len() == 1 {
            format!("{lhs} > {rhs}")
        } else {
            format!("({lhs}) > ({rhs})")
        };
        where_sql.push_str(&format!(" AND {cmp}"));
    }

    let fetch_limit = i64::try_from(chunk_size.saturating_add(1))
        .map_err(|_| ChordStoreError::InvalidSchema("chunk_size overflow".to_owned()))?;
    params.push(SqlValue::Integer(fetch_limit));

    let sql = format!(
        "SELECT {} FROM {} WHERE {where_sql} ORDER BY {} LIMIT ?{}",
        schema
            .columns
            .iter()
            .map(|c| quote_ident(&c.name))
            .collect::<Vec<_>>()
            .join(", "),
        quote_ident(&schema.sql_name),
        schema
            .key
            .iter()
            .map(|k| format!("{} ASC", quote_ident(k)))
            .collect::<Vec<_>>()
            .join(", "),
        params.len()
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(ChordStoreError::from_rusqlite)?;
    let mapped = stmt
        .query_map(params_from_iter(params), |r| Ok(decode_row(schema, r)))
        .map_err(ChordStoreError::from_rusqlite)?;
    let mut rows = Vec::with_capacity(chunk_size + 1);
    for item in mapped {
        rows.push(item.map_err(ChordStoreError::from_rusqlite)??);
    }
    Ok(rows)
}

fn apply_row_patches(
    conn: &Connection,
    schema: &StoreTableSchema,
    target_version: u32,
    updates: &[(Vec<RowValue>, RowRecord)],
) -> Result<(), ChordStoreError> {
    let Some((_, first_patch)) = updates.first() else {
        return Ok(());
    };
    if updates
        .iter()
        .all(|(_, p)| p.len() == first_patch.len() && p.keys().eq(first_patch.keys()))
    {
        return apply_uniform_row_patches(conn, schema, target_version, first_patch, updates);
    }

    let table_id = quote_ident(&schema.sql_name);
    let version_col = quote_ident(CHORD_ROW_VERSION_COLUMN);
    let version_val = SqlValue::Integer(i64::from(target_version));
    for (key_vals, patch) in updates {
        let (mut set_clauses, mut params) = encode_patch_assignments(schema, patch)?;
        params.push(version_val.clone());
        set_clauses.push(format!("{version_col} = ?{}", params.len()));
        let key_start = params.len() + 1;
        params.extend(encode_key(schema, key_vals)?);
        let where_key = schema
            .key
            .iter()
            .enumerate()
            .map(|(i, k)| format!("{} = ?{}", quote_ident(k), key_start + i))
            .collect::<Vec<_>>()
            .join(" AND ");
        let sql = format!("UPDATE {table_id} SET {} WHERE {where_key}", set_clauses.join(", "));
        let mut stmt = conn.prepare_cached(&sql).map_err(ChordStoreError::from_rusqlite)?;
        stmt.execute(params_from_iter(params))
            .map_err(ChordStoreError::from_rusqlite)?;
    }
    Ok(())
}

struct UniformUpdatePlan<'a> {
    sql: String,
    cols: Vec<(&'a crate::schema::ColumnSpec, bool)>,
}

fn build_uniform_update_plan<'a>(
    schema: &'a StoreTableSchema,
    template_patch: &RowRecord,
) -> Result<UniformUpdatePlan<'a>, ChordStoreError> {
    let indexed = schema.indexed_string_columns();
    let mut patch_cols = Vec::with_capacity(template_patch.len());
    let mut set_clauses = Vec::with_capacity(template_patch.len() + 1);
    let mut idx = 0usize;
    for name in template_patch.keys() {
        if schema.key.iter().any(|k| k == name) {
            return Err(ChordStoreError::InvalidRow(format!(
                "{}: key column {name:?} cannot be updated",
                schema.sql_name
            )));
        }
        let col = schema
            .column(name)
            .ok_or_else(|| ChordStoreError::InvalidRow(format!("{}: unknown column {name:?}", schema.sql_name)))?;
        idx += 1;
        set_clauses.push(format!("{} = ?{idx}", quote_ident(name)));
        if matches!(col.col_type, ColumnType::Json { .. }) {
            idx += 1;
            set_clauses.push(format!("{} = ?{idx}", quote_ident(&version_column(name))));
        }
        patch_cols.push((col, indexed.contains(name)));
    }
    idx += 1;
    set_clauses.push(format!("{} = ?{idx}", quote_ident(CHORD_ROW_VERSION_COLUMN)));
    let sql = format!(
        "UPDATE {} SET {} WHERE {}",
        quote_ident(&schema.sql_name),
        set_clauses.join(", "),
        schema
            .key
            .iter()
            .enumerate()
            .map(|(i, k)| format!("{} = ?{}", quote_ident(k), idx + 1 + i))
            .collect::<Vec<_>>()
            .join(" AND ")
    );
    Ok(UniformUpdatePlan { sql, cols: patch_cols })
}

fn apply_uniform_row_patches(
    conn: &Connection,
    schema: &StoreTableSchema,
    target_version: u32,
    template_patch: &RowRecord,
    updates: &[(Vec<RowValue>, RowRecord)],
) -> Result<(), ChordStoreError> {
    let plan = build_uniform_update_plan(schema, template_patch)?;
    let mut stmt = conn.prepare_cached(&plan.sql).map_err(ChordStoreError::from_rusqlite)?;
    let mut params = Vec::with_capacity(plan.cols.len() * 2 + schema.key.len() + 1);
    for (key_vals, patch) in updates {
        params.clear();
        for (col, reject_nul) in &plan.cols {
            let encoded = encode_column_value(col, patch.get(&col.name).unwrap_or(&RowValue::Null), *reject_nul)?;
            let is_null = matches!(encoded, SqlValue::Null);
            params.push(encoded);
            if let ColumnType::Json { version } = col.col_type {
                params.push(if is_null {
                    SqlValue::Null
                } else {
                    SqlValue::Integer(i64::from(version))
                });
            }
        }
        params.push(SqlValue::Integer(i64::from(target_version)));
        params.extend(encode_key(schema, key_vals)?);
        stmt.execute(params_from_iter(params.iter()))
            .map_err(ChordStoreError::from_rusqlite)?;
    }
    Ok(())
}

fn extract_key(schema: &StoreTableSchema, row: &RowRecord) -> Result<Vec<RowValue>, ChordStoreError> {
    schema
        .key
        .iter()
        .map(|col| {
            row.get(col).cloned().ok_or_else(|| {
                ChordStoreError::InvalidRow(format!("{}: row missing key column {col:?}", schema.sql_name))
            })
        })
        .collect()
}

fn encode_where_condition(
    schema: &StoreTableSchema,
    cond: &WhereCondition,
    params: &mut Vec<SqlValue>,
) -> Result<String, ChordStoreError> {
    match cond {
        WhereCondition::Eq { column, value } => {
            let col = schema.column(column).ok_or_else(|| {
                ChordStoreError::InvalidSchema(format!("{}: unknown column {column:?} in filter", schema.sql_name))
            })?;
            params.push(encode_column_value(col, value, false)?);
            Ok(format!("{} = ?{}", quote_ident(column), params.len()))
        }
        WhereCondition::IsNull(column) => {
            validate_filter_col(schema, column)?;
            Ok(format!("{} IS NULL", quote_ident(column)))
        }
        WhereCondition::IsNotNull(column) => {
            validate_filter_col(schema, column)?;
            Ok(format!("{} IS NOT NULL", quote_ident(column)))
        }
        WhereCondition::And(items) => {
            if items.is_empty() {
                return Ok("1 = 1".to_owned());
            }
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(format!("({})", encode_where_condition(schema, item, params)?));
            }
            Ok(parts.join(" AND "))
        }
    }
}

fn validate_filter_col(schema: &StoreTableSchema, column: &str) -> Result<(), ChordStoreError> {
    if schema.column(column).is_none() {
        return Err(ChordStoreError::InvalidSchema(format!(
            "{}: unknown column {column:?} in filter",
            schema.sql_name
        )));
    }
    Ok(())
}

fn load_recorded_or_err(conn: &Connection, sql_name: &str) -> Result<RecordedTable, ChordStoreError> {
    load_recorded_table(conn, sql_name)?
        .ok_or_else(|| ChordStoreError::NotFound(format!("table {sql_name:?} not recorded in chord_tables")))
}

fn apply_rename(
    conn: &Connection,
    table_id: &str,
    recorded: &mut RecordedTable,
    from: &str,
    to: &str,
) -> Result<(), ChordStoreError> {
    let is_json = recorded.columns.get(from).is_some_and(|c| c.col_type == "json");
    conn.execute_batch(&format!(
        "ALTER TABLE {table_id} RENAME COLUMN {} TO {}",
        quote_ident(from),
        quote_ident(to)
    ))
    .map_err(ChordStoreError::from_rusqlite)?;
    if is_json {
        conn.execute_batch(&format!(
            "ALTER TABLE {table_id} RENAME COLUMN {} TO {}",
            quote_ident(&version_column(from)),
            quote_ident(&version_column(to))
        ))
        .map_err(ChordStoreError::from_rusqlite)?;
    }
    if let Some(col) = recorded.columns.remove(from) {
        recorded.columns.insert(to.to_owned(), col);
    }
    for k in &mut recorded.key {
        if k == from {
            *k = to.to_owned();
        }
    }
    for idx in recorded.indexes.values_mut() {
        for c in &mut idx.columns {
            if c == from {
                *c = to.to_owned();
            }
        }
    }
    Ok(())
}

fn apply_add(
    conn: &Connection,
    table_id: &str,
    recorded: &mut RecordedTable,
    spec: &crate::schema::ColumnSpec,
    default: Option<&crate::schema::ColumnDefault>,
) -> Result<(), ChordStoreError> {
    let mut merged = spec.clone();
    if let Some(def) = default {
        merged.default = Some(def.clone());
    }
    let rec_col = merged.to_recorded();
    let col_defs = match merged.col_type {
        ColumnType::Json { version } if !merged.optional => vec![
            format!("{} TEXT NOT NULL DEFAULT 'null'", quote_ident(&merged.name)),
            format!(
                "{} INTEGER NOT NULL DEFAULT {version}",
                quote_ident(&version_column(&merged.name))
            ),
        ],
        _ => column_sql(&merged.name, &rec_col)?,
    };
    for def in col_defs {
        conn.execute_batch(&format!("ALTER TABLE {table_id} ADD COLUMN {def}"))
            .map_err(ChordStoreError::from_rusqlite)?;
    }
    recorded.columns.insert(merged.name, rec_col);
    Ok(())
}

fn apply_drop(
    conn: &Connection,
    table_id: &str,
    recorded: &mut RecordedTable,
    name: &str,
) -> Result<(), ChordStoreError> {
    let is_json = recorded.columns.get(name).is_some_and(|c| c.col_type == "json");
    conn.execute_batch(&format!("ALTER TABLE {table_id} DROP COLUMN {}", quote_ident(name)))
        .map_err(ChordStoreError::from_rusqlite)?;
    if is_json {
        conn.execute_batch(&format!(
            "ALTER TABLE {table_id} DROP COLUMN {}",
            quote_ident(&version_column(name))
        ))
        .map_err(ChordStoreError::from_rusqlite)?;
    }
    recorded.columns.remove(name);
    Ok(())
}

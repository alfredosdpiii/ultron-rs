//! Read queries over the telemetry store. A filter's `scope` pins every query to what a frozen scope saw: its
//! sessions, and in each only rows at or below the seq it recorded, so later syncs never change a scoped answer.

use crate::schema::db;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueryFilter {
    /// Substring of an action's command, input or output.
    pub search: Option<String>,
    pub tool: Option<String>,
    /// `tool` or `rlm_op`.
    pub kind: Option<String>,
    /// `ok`, `error` or `pending`.
    pub status: Option<String>,
    pub failed_only: bool,
    pub session_id: Option<String>,
    /// A frozen scope's name.
    pub scope: Option<String>,
    pub cwd: Option<String>,
    pub since_ms: Option<i64>,
    /// At most this many rows; `None`: every row.
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionRow {
    pub id: String,
    pub cwd: String,
    pub parent_session_id: Option<String>,
    pub name: Option<String>,
    pub created_at: i64,
    pub modified_at: i64,
    pub model: Option<String>,
    pub total_tokens: i64,
    pub total_cost: f64,
    /// Top-level tool calls.
    pub action_count: i64,
    pub error_count: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionRow {
    pub id: String,
    pub session_id: String,
    pub seq: i64,
    pub parent_action_id: Option<String>,
    pub kind: String,
    pub tool_name: String,
    pub command: Option<String>,
    pub normalized_command: Option<String>,
    pub input_preview: Option<String>,
    pub output_preview: Option<String>,
    pub status: String,
    pub exit_code: Option<i32>,
    pub error_text: Option<String>,
    pub duration_ms: Option<i64>,
    pub started_at: i64,
    pub span: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCount {
    pub tool_name: String,
    pub count: i64,
    pub error_count: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SummaryReport {
    pub sessions: i64,
    /// Top-level tool calls.
    pub actions: i64,
    pub rlm_ops: i64,
    pub errors: i64,
    pub pending: i64,
    pub total_tokens: i64,
    pub total_cost: f64,
    /// The ten most used tools, top-level and `rlm` operations alike.
    pub top_tools: Vec<ToolCount>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PatternRow {
    pub tool_name: String,
    pub normalized_command: String,
    pub count: i64,
    pub error_count: i64,
    pub avg_duration_ms: Option<f64>,
    pub example_command: Option<String>,
    pub example_span: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CostGroupBy {
    Model,
    Session,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CostRow {
    /// The model (`unknown` when unnamed) or session id.
    pub key: String,
    pub messages: i64,
    pub total_tokens: i64,
    pub total_cost: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CostReport {
    pub group_by: CostGroupBy,
    pub rows: Vec<CostRow>,
    pub total_tokens: i64,
    pub total_cost: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScopeRow {
    pub name: String,
    pub created_at: i64,
    pub cwd: Option<String>,
    pub session_ids: Vec<String>,
    /// Each session's highest seq at the freeze.
    pub max_seq: BTreeMap<String, i64>,
}

#[derive(Clone, Copy)]
enum Table {
    Sessions,
    Actions,
    Usage,
}

#[derive(Default)]
struct Clauses {
    sql: Vec<String>,
    params: Vec<SqlValue>,
}

impl Clauses {
    fn push(&mut self, sql: &str, values: impl IntoIterator<Item = SqlValue>) {
        self.sql.push(sql.into());
        self.params.extend(values);
    }

    fn render(&self) -> String {
        if self.sql.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", self.sql.join(" AND "))
        }
    }
}

fn text(value: &str) -> SqlValue {
    SqlValue::Text(value.into())
}

/// The conditions `filter` puts on `table` (aliased `s`, `a` or `u`).
fn clauses(conn: &Connection, filter: &QueryFilter, table: Table) -> Result<Clauses, String> {
    let mut out = Clauses::default();
    let (id, since) = match table {
        Table::Sessions => ("s.id", "s.modified_at"),
        Table::Actions => ("a.session_id", "a.started_at"),
        Table::Usage => ("u.session_id", "u.at"),
    };
    if let Some(session) = &filter.session_id {
        out.push(&format!("{id} = ?"), [text(session)]);
    }
    if let Some(cwd) = &filter.cwd {
        out.push(&format!("{id} IN (SELECT id FROM sessions WHERE cwd = ?)"), [text(cwd)]);
    }
    if let Some(since_ms) = filter.since_ms {
        out.push(&format!("{since} >= ?"), [SqlValue::Integer(since_ms)]);
    }
    if let Some(name) = &filter.scope {
        scope_clause(conn, name, table, &mut out)?;
    }
    if matches!(table, Table::Actions) {
        action_clauses(filter, &mut out);
    }
    Ok(out)
}

fn scope_clause(conn: &Connection, name: &str, table: Table, out: &mut Clauses) -> Result<(), String> {
    let scope = scope_show(conn, name)?.ok_or_else(|| format!("No scope {name}"))?;
    let max_seq = text(&serde_json::to_string(&scope.max_seq).map_err(|e| e.to_string())?);
    let (alias, extra) = match table {
        Table::Sessions => {
            out.push("s.id IN (SELECT key FROM json_each(?))", [max_seq]);
            return Ok(());
        }
        Table::Actions => ("a", "a.status != 'pending' AND "),
        Table::Usage => ("u", ""),
    };
    out.push(
        &format!(
            "{extra}EXISTS (SELECT 1 FROM json_each(?) j WHERE j.key = {alias}.session_id AND {alias}.seq <= j.value)"
        ),
        [max_seq],
    );
    Ok(())
}

fn action_clauses(filter: &QueryFilter, out: &mut Clauses) {
    if let Some(search) = &filter.search {
        let like = text(&format!("%{search}%"));
        out.push(
            "(a.command LIKE ? OR a.input_preview LIKE ? OR a.output_preview LIKE ?)",
            [like.clone(), like.clone(), like],
        );
    }
    for (column, value) in [
        ("a.tool_name", &filter.tool),
        ("a.kind", &filter.kind),
        ("a.status", &filter.status),
    ] {
        if let Some(value) = value {
            out.push(&format!("{column} = ?"), [text(value)]);
        }
    }
    if filter.failed_only {
        out.push("a.status = 'error'", []);
    }
}

fn limit_sql(limit: Option<usize>) -> String {
    limit.map_or_else(String::new, |n| format!(" LIMIT {n}"))
}

fn rows<T>(
    conn: &Connection,
    sql: &str,
    params: &[SqlValue],
    map: impl FnMut(&Row) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    let mut statement = conn.prepare(sql).map_err(db)?;
    statement
        .query_map(params_from_iter(params.iter()), map)
        .map_err(db)?
        .collect::<rusqlite::Result<Vec<T>>>()
        .map_err(db)
}

const ACTION_COLUMNS: &str = "a.id, a.session_id, a.seq, a.parent_action_id, a.kind, a.tool_name, a.command, \
    a.normalized_command, a.input_preview, a.output_preview, a.status, a.exit_code, a.error_text, a.duration_ms, \
    a.started_at, a.span";

fn action_row(row: &Row) -> rusqlite::Result<ActionRow> {
    Ok(ActionRow {
        id: row.get(0)?,
        session_id: row.get(1)?,
        seq: row.get(2)?,
        parent_action_id: row.get(3)?,
        kind: row.get(4)?,
        tool_name: row.get(5)?,
        command: row.get(6)?,
        normalized_command: row.get(7)?,
        input_preview: row.get(8)?,
        output_preview: row.get(9)?,
        status: row.get(10)?,
        exit_code: row.get(11)?,
        error_text: row.get(12)?,
        duration_ms: row.get(13)?,
        started_at: row.get(14)?,
        span: row.get(15)?,
    })
}

fn count_query<T>(
    conn: &Connection,
    sql: &str,
    clauses: &Clauses,
    map: impl FnOnce(&Row) -> rusqlite::Result<T>,
) -> Result<T, String> {
    conn.query_row(
        &format!("{sql}{}", clauses.render()),
        params_from_iter(clauses.params.iter()),
        map,
    )
    .map_err(db)
}

fn top_tools(conn: &Connection, actions: &Clauses) -> Result<Vec<ToolCount>, String> {
    let sql = format!(
        "SELECT a.tool_name, COUNT(*), SUM(a.status = 'error') FROM actions a{} \
         GROUP BY a.tool_name ORDER BY COUNT(*) DESC, a.tool_name LIMIT 10",
        actions.render()
    );
    rows(conn, &sql, &actions.params, |row| {
        Ok(ToolCount {
            tool_name: row.get(0)?,
            count: row.get(1)?,
            error_count: row.get(2)?,
        })
    })
}

pub fn summary(conn: &Connection, filter: &QueryFilter) -> Result<SummaryReport, String> {
    let actions = clauses(conn, filter, Table::Actions)?;
    let mut report = count_query(
        conn,
        "SELECT COALESCE(SUM(a.kind = 'tool'), 0), COALESCE(SUM(a.kind = 'rlm_op'), 0), \
         COALESCE(SUM(a.kind = 'tool' AND a.status = 'error'), 0), \
         COALESCE(SUM(a.kind = 'tool' AND a.status = 'pending'), 0) FROM actions a",
        &actions,
        |row| {
            Ok(SummaryReport {
                sessions: 0,
                actions: row.get(0)?,
                rlm_ops: row.get(1)?,
                errors: row.get(2)?,
                pending: row.get(3)?,
                total_tokens: 0,
                total_cost: 0.0,
                top_tools: Vec::new(),
            })
        },
    )?;
    report.top_tools = top_tools(conn, &actions)?;
    report.sessions = count_query(
        conn,
        "SELECT COUNT(*) FROM sessions s",
        &clauses(conn, filter, Table::Sessions)?,
        |row| row.get(0),
    )?;
    (report.total_tokens, report.total_cost) = count_query(
        conn,
        "SELECT COALESCE(SUM(u.total_tokens), 0), COALESCE(SUM(u.cost), 0.0) FROM usage_events u",
        &clauses(conn, filter, Table::Usage)?,
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(report)
}

/// Sessions, most recently modified first. Under a scope, the model, last activity, tokens, cost and action counts
/// come from the frozen rows only; the name is the session's current one.
pub fn sessions(conn: &Connection, filter: &QueryFilter) -> Result<Vec<SessionRow>, String> {
    let scoped = QueryFilter {
        scope: filter.scope.clone(),
        ..QueryFilter::default()
    };
    let mut columns: Vec<String> = Vec::new();
    let mut params: Vec<SqlValue> = Vec::new();
    let mut column = |table: Table, body: &str| -> Result<(), String> {
        let clauses = clauses(conn, &scoped, table)?;
        let and: String = clauses.sql.iter().map(|c| format!(" AND {c}")).collect();
        columns.push(body.replace("{and}", &and));
        params.extend(clauses.params);
        Ok(())
    };
    if filter.scope.is_some() {
        column(
            Table::Usage,
            "(SELECT MAX(u.at) FROM usage_events u WHERE u.session_id = s.id{and})",
        )?;
        column(
            Table::Usage,
            "(SELECT u.model FROM usage_events u WHERE u.session_id = s.id AND u.model IS NOT NULL{and} \
             ORDER BY u.seq DESC LIMIT 1)",
        )?;
    } else {
        column(Table::Usage, "s.modified_at")?;
        column(Table::Usage, "s.model")?;
    }
    column(
        Table::Usage,
        "(SELECT COALESCE(SUM(u.total_tokens), 0) FROM usage_events u WHERE u.session_id = s.id{and})",
    )?;
    column(
        Table::Usage,
        "(SELECT COALESCE(SUM(u.cost), 0.0) FROM usage_events u WHERE u.session_id = s.id{and})",
    )?;
    column(
        Table::Actions,
        "(SELECT COUNT(*) FROM actions a WHERE a.session_id = s.id AND a.kind = 'tool'{and})",
    )?;
    column(
        Table::Actions,
        "(SELECT COUNT(*) FROM actions a WHERE a.session_id = s.id AND a.kind = 'tool' AND a.status = 'error'{and})",
    )?;
    let where_sessions = clauses(conn, filter, Table::Sessions)?;
    params.extend(where_sessions.params.iter().cloned());
    let sql = format!(
        "SELECT s.id, s.cwd, s.parent_session_id, s.name, s.created_at, {} FROM sessions s{} \
         ORDER BY s.modified_at DESC, s.id{}",
        columns.join(", "),
        where_sessions.render(),
        limit_sql(filter.limit),
    );
    rows(conn, &sql, &params, |row| {
        Ok(SessionRow {
            id: row.get(0)?,
            cwd: row.get(1)?,
            parent_session_id: row.get(2)?,
            name: row.get(3)?,
            created_at: row.get(4)?,
            modified_at: row.get::<_, Option<i64>>(5)?.unwrap_or_default(),
            model: row.get(6)?,
            total_tokens: row.get(7)?,
            total_cost: row.get(8)?,
            action_count: row.get(9)?,
            error_count: row.get(10)?,
        })
    })
}

/// Actions matching `filter`, newest first.
pub fn actions(conn: &Connection, filter: &QueryFilter) -> Result<Vec<ActionRow>, String> {
    let clauses = clauses(conn, filter, Table::Actions)?;
    let sql = format!(
        "SELECT {ACTION_COLUMNS} FROM actions a{} ORDER BY a.started_at DESC, a.session_id, a.seq DESC, a.rowid{}",
        clauses.render(),
        limit_sql(filter.limit)
    );
    rows(conn, &sql, &clauses.params, action_row)
}

pub fn action(conn: &Connection, id: &str) -> Result<Option<ActionRow>, String> {
    conn.query_row(
        &format!("SELECT {ACTION_COLUMNS} FROM actions a WHERE a.id = ?"),
        [id],
        action_row,
    )
    .optional()
    .map_err(db)
}

/// A session's actions in journal order, each `rlm` call followed by its operations.
pub fn timeline(conn: &Connection, session_id: &str, limit: Option<usize>) -> Result<Vec<ActionRow>, String> {
    let sql = format!(
        "SELECT {ACTION_COLUMNS} FROM actions a WHERE a.session_id = ? ORDER BY a.seq, a.rowid{}",
        limit_sql(limit)
    );
    rows(conn, &sql, &[text(session_id)], action_row)
}

/// Commands repeated at least `min_count` times, grouped by tool and normalized command, most frequent first.
pub fn patterns(conn: &Connection, filter: &QueryFilter, min_count: i64) -> Result<Vec<PatternRow>, String> {
    let mut clauses = clauses(conn, filter, Table::Actions)?;
    clauses.push("a.normalized_command IS NOT NULL AND a.normalized_command != ''", []);
    let sql = format!(
        "SELECT a.tool_name, a.normalized_command, COUNT(*), SUM(a.status = 'error'), AVG(a.duration_ms), \
         MAX(a.started_at), a.command, a.span FROM actions a{} \
         GROUP BY a.tool_name, a.normalized_command HAVING COUNT(*) >= ? \
         ORDER BY COUNT(*) DESC, a.tool_name, a.normalized_command{}",
        clauses.render(),
        limit_sql(filter.limit)
    );
    clauses.params.push(SqlValue::Integer(min_count));
    rows(conn, &sql, &clauses.params, |row| {
        Ok(PatternRow {
            tool_name: row.get(0)?,
            normalized_command: row.get(1)?,
            count: row.get(2)?,
            error_count: row.get(3)?,
            avg_duration_ms: row.get(4)?,
            example_command: row.get(6)?,
            example_span: row.get(7)?,
        })
    })
}

/// Tokens and cost of assistant messages, grouped by model or session, costliest first.
pub fn cost(conn: &Connection, filter: &QueryFilter, group_by: CostGroupBy) -> Result<CostReport, String> {
    let clauses = clauses(conn, filter, Table::Usage)?;
    let key = match group_by {
        CostGroupBy::Model => "COALESCE(u.model, 'unknown')",
        CostGroupBy::Session => "u.session_id",
    };
    let sql = format!(
        "SELECT {key}, COUNT(*), SUM(u.total_tokens), SUM(u.cost) FROM usage_events u{} \
         GROUP BY 1 ORDER BY 4 DESC, 1{}",
        clauses.render(),
        limit_sql(filter.limit)
    );
    let rows = rows(conn, &sql, &clauses.params, |row| {
        Ok(CostRow {
            key: row.get(0)?,
            messages: row.get(1)?,
            total_tokens: row.get(2)?,
            total_cost: row.get(3)?,
        })
    })?;
    Ok(CostReport {
        group_by,
        total_tokens: rows.iter().map(|r| r.total_tokens).sum(),
        total_cost: rows.iter().map(|r| r.total_cost).sum(),
        rows,
    })
}

/// Freezes the sessions now stored (those started in `cwd_filter` when given) as scope `name`, each at its highest
/// stored seq. A name is frozen once: freezing it again is an error until it is deleted.
pub fn scope_freeze(conn: &Connection, name: &str, cwd_filter: Option<&str>, now_ms: i64) -> Result<ScopeRow, String> {
    if scope_show(conn, name)?.is_some() {
        return Err(format!("Scope {name} already exists"));
    }
    let max_seq: BTreeMap<String, i64> = rows(
        conn,
        "SELECT s.id, MAX( \
             COALESCE((SELECT MAX(seq) FROM actions WHERE session_id = s.id), 0), \
             COALESCE((SELECT MAX(seq) FROM usage_events WHERE session_id = s.id), 0)) \
         FROM sessions s WHERE ?1 IS NULL OR s.cwd = ?1 ORDER BY s.id",
        &[cwd_filter.map_or(SqlValue::Null, text)],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?
    .into_iter()
    .collect();
    let scope = ScopeRow {
        name: name.into(),
        created_at: now_ms,
        cwd: cwd_filter.map(str::to_string),
        session_ids: max_seq.keys().cloned().collect(),
        max_seq,
    };
    conn.execute(
        "INSERT INTO scopes (name, created_at, cwd, session_ids_json, max_seq_json) VALUES (?, ?, ?, ?, ?)",
        params![
            scope.name,
            scope.created_at,
            scope.cwd,
            serde_json::to_string(&scope.session_ids).map_err(|e| e.to_string())?,
            serde_json::to_string(&scope.max_seq).map_err(|e| e.to_string())?,
        ],
    )
    .map_err(db)?;
    Ok(scope)
}

fn scope_row(row: &Row) -> rusqlite::Result<ScopeRow> {
    let json = |index: usize| -> rusqlite::Result<String> { row.get(index) };
    let parse_error = |index: usize, e: serde_json::Error| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(e))
    };
    Ok(ScopeRow {
        name: row.get(0)?,
        created_at: row.get(1)?,
        cwd: row.get(2)?,
        session_ids: serde_json::from_str(&json(3)?).map_err(|e| parse_error(3, e))?,
        max_seq: serde_json::from_str(&json(4)?).map_err(|e| parse_error(4, e))?,
    })
}

const SCOPE_COLUMNS: &str = "name, created_at, cwd, session_ids_json, max_seq_json";

pub fn scope_list(conn: &Connection) -> Result<Vec<ScopeRow>, String> {
    rows(
        conn,
        &format!("SELECT {SCOPE_COLUMNS} FROM scopes ORDER BY created_at DESC, name"),
        &[],
        scope_row,
    )
}

pub fn scope_show(conn: &Connection, name: &str) -> Result<Option<ScopeRow>, String> {
    conn.query_row(
        &format!("SELECT {SCOPE_COLUMNS} FROM scopes WHERE name = ?"),
        [name],
        scope_row,
    )
    .optional()
    .map_err(db)
}

/// Whether scope `name` existed.
pub fn scope_delete(conn: &Connection, name: &str) -> Result<bool, String> {
    conn.execute("DELETE FROM scopes WHERE name = ?", [name])
        .map(|deleted| deleted > 0)
        .map_err(db)
}

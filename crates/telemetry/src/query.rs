//! Read queries over the telemetry store. A filter's `scope` pins every query to what a frozen
//! scope saw: its sessions, and in each only rows at or below the seq it recorded, so later syncs
//! never change a scoped answer.

use crate::schema::{db, sql_params};
use std::collections::BTreeMap;
use ultron_json::{from_json_str, impl_json_string_enum, impl_json_struct, to_json_string};
use ultron_sqlite::statement::Row;
use ultron_sqlite::{Connection, Value as SqlValue};

#[derive(Clone, Debug, Default, PartialEq)]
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

impl_json_struct!(QueryFilter {
    default search: "search" = None,
    default tool: "tool" = None,
    default kind: "kind" = None,
    default status: "status" = None,
    default failed_only: "failed_only" = false,
    default session_id: "session_id" = None,
    default scope: "scope" = None,
    default cwd: "cwd" = None,
    default since_ms: "since_ms" = None,
    default limit: "limit" = None,
});

#[derive(Clone, Debug, PartialEq)]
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

impl_json_struct!(SessionRow {
    required id: "id",
    required cwd: "cwd",
    default parent_session_id: "parent_session_id" = None,
    default name: "name" = None,
    required created_at: "created_at",
    required modified_at: "modified_at",
    default model: "model" = None,
    required total_tokens: "total_tokens",
    required total_cost: "total_cost",
    required action_count: "action_count",
    required error_count: "error_count",
});

#[derive(Clone, Debug, PartialEq)]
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

impl_json_struct!(ActionRow {
    required id: "id",
    required session_id: "session_id",
    required seq: "seq",
    default parent_action_id: "parent_action_id" = None,
    required kind: "kind",
    required tool_name: "tool_name",
    default command: "command" = None,
    default normalized_command: "normalized_command" = None,
    default input_preview: "input_preview" = None,
    default output_preview: "output_preview" = None,
    required status: "status",
    default exit_code: "exit_code" = None,
    default error_text: "error_text" = None,
    default duration_ms: "duration_ms" = None,
    required started_at: "started_at",
    required span: "span",
});

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCount {
    pub tool_name: String,
    pub count: i64,
    pub error_count: i64,
}

impl_json_struct!(ToolCount {
    required tool_name: "tool_name",
    required count: "count",
    required error_count: "error_count",
});

#[derive(Clone, Debug, PartialEq)]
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

impl_json_struct!(SummaryReport {
    required sessions: "sessions",
    required actions: "actions",
    required rlm_ops: "rlm_ops",
    required errors: "errors",
    required pending: "pending",
    required total_tokens: "total_tokens",
    required total_cost: "total_cost",
    required top_tools: "top_tools",
});

#[derive(Clone, Debug, PartialEq)]
pub struct PatternRow {
    pub tool_name: String,
    pub normalized_command: String,
    pub count: i64,
    pub error_count: i64,
    pub avg_duration_ms: Option<f64>,
    pub example_command: Option<String>,
    pub example_span: String,
}

impl_json_struct!(PatternRow {
    required tool_name: "tool_name",
    required normalized_command: "normalized_command",
    required count: "count",
    required error_count: "error_count",
    default avg_duration_ms: "avg_duration_ms" = None,
    default example_command: "example_command" = None,
    required example_span: "example_span",
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CostGroupBy {
    Model,
    Session,
}

impl_json_string_enum!(CostGroupBy {
    Model => "model",
    Session => "session",
});

#[derive(Clone, Debug, PartialEq)]
pub struct CostRow {
    /// The model (`unknown` when unnamed) or session id.
    pub key: String,
    pub messages: i64,
    pub total_tokens: i64,
    pub total_cost: f64,
}

impl_json_struct!(CostRow {
    required key: "key",
    required messages: "messages",
    required total_tokens: "total_tokens",
    required total_cost: "total_cost",
});

#[derive(Clone, Debug, PartialEq)]
pub struct CostReport {
    pub group_by: CostGroupBy,
    pub rows: Vec<CostRow>,
    pub total_tokens: i64,
    pub total_cost: f64,
}

impl_json_struct!(CostReport {
    required group_by: "group_by",
    required rows: "rows",
    required total_tokens: "total_tokens",
    required total_cost: "total_cost",
});

#[derive(Clone, Debug, PartialEq)]
pub struct ScopeRow {
    pub name: String,
    pub created_at: i64,
    pub cwd: Option<String>,
    pub session_ids: Vec<String>,
    /// Each session's highest seq at the freeze.
    pub max_seq: BTreeMap<String, i64>,
}

impl_json_struct!(ScopeRow {
    required name: "name",
    required created_at: "created_at",
    default cwd: "cwd" = None,
    required session_ids: "session_ids",
    required max_seq: "max_seq",
});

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

/// Builds WHERE conditions from `filter` for `table` (aliased `s`, `a` or `u`).
fn clauses(conn: &Connection, filter: &QueryFilter, table: Table) -> Result<Clauses, String> {
    let mut out = Clauses::default();
    let (id_col, since_col) = match table {
        Table::Sessions => ("s.id", "s.modified_at"),
        Table::Actions => ("a.session_id", "a.started_at"),
        Table::Usage => ("u.session_id", "u.at"),
    };

    if let Some(session) = &filter.session_id {
        out.push(&format!("{id_col} = ?"), [text(session)]);
    }
    if let Some(cwd) = &filter.cwd {
        out.push(
            &format!("{id_col} IN (SELECT id FROM sessions WHERE cwd = ?)"),
            [text(cwd)],
        );
    }
    if let Some(since_ms) = filter.since_ms {
        out.push(&format!("{since_col} >= ?"), [SqlValue::Integer(since_ms)]);
    }
    if let Some(name) = &filter.scope {
        scope_clause(conn, name, table, &mut out)?;
    }
    if matches!(table, Table::Actions) {
        action_clauses(filter, &mut out);
    }

    Ok(out)
}

fn scope_clause(
    conn: &Connection,
    name: &str,
    table: Table,
    out: &mut Clauses,
) -> Result<(), String> {
    let scope = scope_show(conn, name)?.ok_or_else(|| format!("No scope {name}"))?;
    let max_seq = text(&to_json_string(&scope.max_seq));

    let (alias, extra) = match table {
        Table::Sessions => {
            out.push("s.id IN (SELECT key FROM json_each(?))", [max_seq]);
            return Ok(());
        }
        Table::Actions => ("a", "a.status != 'pending' AND "),
        Table::Usage => ("u", ""),
    };

    let sql = format!(
        concat!(
            "{extra}EXISTS (SELECT 1 FROM json_each(?) j ",
            "WHERE j.key = {alias}.session_id AND {alias}.seq <= j.value)",
        ),
        extra = extra,
        alias = alias,
    );
    out.push(&sql, [max_seq]);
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
    limit.map_or_else(String::new, |count| format!(" LIMIT {count}"))
}

fn rows<T>(
    conn: &Connection,
    sql: &str,
    params: &[SqlValue],
    mut map: impl FnMut(&Row<'_>) -> ultron_sqlite::error::Result<T>,
) -> Result<Vec<T>, String> {
    let statement = conn.prepare(sql).map_err(db)?;
    let iter = statement.query(params).map_err(db)?;
    let mut out = Vec::new();
    for item in iter {
        let row = item.map_err(db)?;
        out.push(map(&row).map_err(db)?);
    }
    Ok(out)
}

const ACTION_COLUMNS: &str = concat!(
    "a.id, a.session_id, a.seq, a.parent_action_id, a.kind, a.tool_name, a.command, ",
    "a.normalized_command, a.input_preview, a.output_preview, a.status, a.exit_code, ",
    "a.error_text, a.duration_ms, a.started_at, a.span",
);

fn action_row(row: &Row<'_>) -> ultron_sqlite::error::Result<ActionRow> {
    let id = row.get(0)?;
    let session_id = row.get(1)?;
    let seq = row.get(2)?;
    let parent_action_id = row.get(3)?;
    let kind = row.get(4)?;
    let tool_name = row.get(5)?;
    let command = row.get(6)?;
    let normalized_command = row.get(7)?;

    Ok(ActionRow {
        id,
        session_id,
        seq,
        parent_action_id,
        kind,
        tool_name,
        command,
        normalized_command,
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
    map: impl FnOnce(&Row<'_>) -> ultron_sqlite::error::Result<T>,
) -> Result<T, String> {
    let full_sql = format!("{sql}{}", clauses.render());
    conn.query_row(&full_sql, &clauses.params, map)
        .map_err(db)?
        .ok_or_else(|| "Telemetry database error: aggregate query returned no rows".to_string())
}

fn top_tools(conn: &Connection, actions: &Clauses) -> Result<Vec<ToolCount>, String> {
    let sql = format!(
        concat!(
            "SELECT a.tool_name, COUNT(*), SUM(a.status = 'error') FROM actions a{} ",
            "GROUP BY a.tool_name ORDER BY COUNT(*) DESC, a.tool_name LIMIT 10",
        ),
        actions.render(),
    );
    rows(conn, &sql, &actions.params, |row| {
        Ok(ToolCount {
            tool_name: row.get(0)?,
            count: row.get(1)?,
            error_count: row.get(2)?,
        })
    })
}

const SUMMARY_ACTIONS_SQL: &str = concat!(
    "SELECT COALESCE(SUM(a.kind = 'tool'), 0), ",
    "COALESCE(SUM(a.kind = 'rlm_op'), 0), ",
    "COALESCE(SUM(a.kind = 'tool' AND a.status = 'error'), 0), ",
    "COALESCE(SUM(a.kind = 'tool' AND a.status = 'pending'), 0) ",
    "FROM actions a",
);

pub fn summary(conn: &Connection, filter: &QueryFilter) -> Result<SummaryReport, String> {
    let actions = clauses(conn, filter, Table::Actions)?;
    let mut report = count_query(conn, SUMMARY_ACTIONS_SQL, &actions, |row| {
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
    })?;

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

/// Sessions, most recently modified first. Under a scope, the model, last activity, tokens, cost
/// and action counts come from the frozen rows only; the name is the session's current one.
pub fn sessions(conn: &Connection, filter: &QueryFilter) -> Result<Vec<SessionRow>, String> {
    let scoped = QueryFilter {
        scope: filter.scope.clone(),
        ..QueryFilter::default()
    };
    let mut columns: Vec<String> = Vec::new();
    let mut params: Vec<SqlValue> = Vec::new();

    let mut add_column = |table: Table, body: &str| -> Result<(), String> {
        let clause_set = clauses(conn, &scoped, table)?;
        let and: String = clause_set.sql.iter().map(|sql| format!(" AND {sql}")).collect();
        columns.push(body.replace("{and}", &and));
        params.extend(clause_set.params);
        Ok(())
    };

    if filter.scope.is_some() {
        add_column(
            Table::Usage,
            "(SELECT MAX(u.at) FROM usage_events u WHERE u.session_id = s.id{and})",
        )?;
        add_column(
            Table::Usage,
            "(SELECT u.model FROM usage_events u \
              WHERE u.session_id = s.id AND u.model IS NOT NULL{and} \
              ORDER BY u.seq DESC LIMIT 1)",
        )?;
    } else {
        add_column(Table::Usage, "s.modified_at")?;
        add_column(Table::Usage, "s.model")?;
    }

    add_column(
        Table::Usage,
        "(SELECT COALESCE(SUM(u.total_tokens), 0) FROM usage_events u \
          WHERE u.session_id = s.id{and})",
    )?;
    add_column(
        Table::Usage,
        "(SELECT COALESCE(SUM(u.cost), 0.0) FROM usage_events u WHERE u.session_id = s.id{and})",
    )?;
    add_column(
        Table::Actions,
        "(SELECT COUNT(*) FROM actions a WHERE a.session_id = s.id AND a.kind = 'tool'{and})",
    )?;
    add_column(
        Table::Actions,
        "(SELECT COUNT(*) FROM actions a \
          WHERE a.session_id = s.id AND a.kind = 'tool' AND a.status = 'error'{and})",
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
    rows(conn, &sql, &params, session_row)
}

fn session_row(row: &Row<'_>) -> ultron_sqlite::error::Result<SessionRow> {
    Ok(SessionRow {
        id: row.get(0)?,
        cwd: row.get(1)?,
        parent_session_id: row.get(2)?,
        name: row.get(3)?,
        created_at: row.get(4)?,
        modified_at: row.get::<Option<i64>>(5)?.unwrap_or_default(),
        model: row.get(6)?,
        total_tokens: row.get(7)?,
        total_cost: row.get(8)?,
        action_count: row.get(9)?,
        error_count: row.get(10)?,
    })
}

/// Actions matching `filter`, newest first.
pub fn actions(conn: &Connection, filter: &QueryFilter) -> Result<Vec<ActionRow>, String> {
    let clause_set = clauses(conn, filter, Table::Actions)?;
    let sql = format!(
        "SELECT {ACTION_COLUMNS} FROM actions a{} \
         ORDER BY a.started_at DESC, a.session_id, a.seq DESC, a.rowid{}",
        clause_set.render(),
        limit_sql(filter.limit)
    );
    rows(conn, &sql, &clause_set.params, action_row)
}

pub fn action(conn: &Connection, id: &str) -> Result<Option<ActionRow>, String> {
    conn.query_row(
        &format!("SELECT {ACTION_COLUMNS} FROM actions a WHERE a.id = ?"),
        sql_params![id],
        action_row,
    )
    .map_err(db)
}

/// A session's actions in journal order, each `rlm` call followed by its operations.
pub fn timeline(
    conn: &Connection,
    session_id: &str,
    limit: Option<usize>,
) -> Result<Vec<ActionRow>, String> {
    let sql = format!(
        "SELECT {ACTION_COLUMNS} FROM actions a WHERE a.session_id = ? ORDER BY a.seq, a.rowid{}",
        limit_sql(limit)
    );
    rows(conn, &sql, &[text(session_id)], action_row)
}

/// Commands repeated at least `min_count` times, grouped by tool and normalized command, most
/// frequent first.
pub fn patterns(
    conn: &Connection,
    filter: &QueryFilter,
    min_count: i64,
) -> Result<Vec<PatternRow>, String> {
    let mut clause_set = clauses(conn, filter, Table::Actions)?;
    clause_set.push(
        "a.normalized_command IS NOT NULL AND a.normalized_command != ''",
        [],
    );

    let sql = format!(
        concat!(
            "SELECT a.tool_name, a.normalized_command, COUNT(*), SUM(a.status = 'error'), ",
            "AVG(a.duration_ms), MAX(a.started_at), a.command, a.span FROM actions a{} ",
            "GROUP BY a.tool_name, a.normalized_command HAVING COUNT(*) >= ? ",
            "ORDER BY COUNT(*) DESC, a.tool_name, a.normalized_command{}",
        ),
        clause_set.render(),
        limit_sql(filter.limit),
    );
    clause_set.params.push(SqlValue::Integer(min_count));

    rows(conn, &sql, &clause_set.params, |row| {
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
pub fn cost(
    conn: &Connection,
    filter: &QueryFilter,
    group_by: CostGroupBy,
) -> Result<CostReport, String> {
    let clause_set = clauses(conn, filter, Table::Usage)?;
    let key = match group_by {
        CostGroupBy::Model => "COALESCE(u.model, 'unknown')",
        CostGroupBy::Session => "u.session_id",
    };

    let sql = format!(
        "SELECT {key}, COUNT(*), SUM(u.total_tokens), SUM(u.cost) FROM usage_events u{} \
         GROUP BY 1 ORDER BY 4 DESC, 1{}",
        clause_set.render(),
        limit_sql(filter.limit)
    );
    let cost_rows = rows(conn, &sql, &clause_set.params, |row| {
        Ok(CostRow {
            key: row.get(0)?,
            messages: row.get(1)?,
            total_tokens: row.get(2)?,
            total_cost: row.get(3)?,
        })
    })?;

    Ok(CostReport {
        group_by,
        total_tokens: cost_rows.iter().map(|row| row.total_tokens).sum(),
        total_cost: cost_rows.iter().map(|row| row.total_cost).sum(),
        rows: cost_rows,
    })
}

const SCOPE_FREEZE_SQL: &str = concat!(
    "SELECT s.id, MAX(",
    "COALESCE((SELECT MAX(seq) FROM actions WHERE session_id = s.id), 0), ",
    "COALESCE((SELECT MAX(seq) FROM usage_events WHERE session_id = s.id), 0)) ",
    "FROM sessions s WHERE ?1 IS NULL OR s.cwd = ?1 ORDER BY s.id",
);

const INSERT_SCOPE_SQL: &str = concat!(
    "INSERT INTO scopes (name, created_at, cwd, session_ids_json, max_seq_json) ",
    "VALUES (?1, ?2, ?3, ?4, ?5)",
);

/// Freezes the stored sessions (optionally filtered by `cwd_filter`) as scope `name`, each at its
/// highest stored seq. A name freezes once until deleted.
pub fn scope_freeze(
    conn: &Connection,
    name: &str,
    cwd_filter: Option<&str>,
    now_ms: i64,
) -> Result<ScopeRow, String> {
    if scope_show(conn, name)?.is_some() {
        return Err(format!("Scope {name} already exists"));
    }

    let max_seq: BTreeMap<String, i64> = rows(
        conn,
        SCOPE_FREEZE_SQL,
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
        INSERT_SCOPE_SQL,
        sql_params![
            &scope.name,
            scope.created_at,
            scope.cwd.as_deref(),
            to_json_string(&scope.session_ids),
            to_json_string(&scope.max_seq),
        ],
    )
    .map_err(db)?;

    Ok(scope)
}

struct RawScopeRow {
    name: String,
    created_at: i64,
    cwd: Option<String>,
    session_ids_json: String,
    max_seq_json: String,
}

fn raw_scope_row(row: &Row<'_>) -> ultron_sqlite::error::Result<RawScopeRow> {
    Ok(RawScopeRow {
        name: row.get(0)?,
        created_at: row.get(1)?,
        cwd: row.get(2)?,
        session_ids_json: row.get(3)?,
        max_seq_json: row.get(4)?,
    })
}

fn decode_scope_row(raw: RawScopeRow) -> Result<ScopeRow, String> {
    let session_ids = from_json_str(&raw.session_ids_json)
        .map_err(|error| format!("Telemetry database error: invalid scope session_ids: {error}"))?;
    let max_seq = from_json_str(&raw.max_seq_json)
        .map_err(|error| format!("Telemetry database error: invalid scope max_seq: {error}"))?;

    Ok(ScopeRow {
        name: raw.name,
        created_at: raw.created_at,
        cwd: raw.cwd,
        session_ids,
        max_seq,
    })
}

const SCOPE_COLUMNS: &str = "name, created_at, cwd, session_ids_json, max_seq_json";

pub fn scope_list(conn: &Connection) -> Result<Vec<ScopeRow>, String> {
    let raw_rows = rows(
        conn,
        &format!("SELECT {SCOPE_COLUMNS} FROM scopes ORDER BY created_at DESC, name"),
        &[],
        raw_scope_row,
    )?;
    raw_rows.into_iter().map(decode_scope_row).collect()
}

pub fn scope_show(conn: &Connection, name: &str) -> Result<Option<ScopeRow>, String> {
    let raw = conn
        .query_row(
            &format!("SELECT {SCOPE_COLUMNS} FROM scopes WHERE name = ?"),
            sql_params![name],
            raw_scope_row,
        )
        .map_err(db)?;
    raw.map(decode_scope_row).transpose()
}

/// Deletes scope `name`, returning whether it existed.
pub fn scope_delete(conn: &Connection, name: &str) -> Result<bool, String> {
    conn.execute("DELETE FROM scopes WHERE name = ?", sql_params![name])
        .map(|deleted| deleted > 0)
        .map_err(db)
}

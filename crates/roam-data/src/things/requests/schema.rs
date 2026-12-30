//! SQLite schema and row persistence helpers for Things requests (`request-tables.ts`).

use crate::things::requests::contract::{
    AddresseeReply, RequestError, RequestId, RequestOutcome, RequestTallyVisibility,
};
use crate::things::requests::rules::RequestRule;
use crate::things::schema::map_sql_err;
use roam_core::access::Rung;
use roam_core::id::{PrincipalId, WorkspaceId};
use roam_core::world::{NO_TIME, Party, WorldError};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;

pub(crate) const REQUESTS_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS things_requests (
    request TEXT PRIMARY KEY,
    workspace TEXT NOT NULL,
    session TEXT,
    attention_at TEXT NOT NULL,
    request_type TEXT NOT NULL,
    version INTEGER NOT NULL,
    input_json TEXT NOT NULL,
    why TEXT NOT NULL,
    by_json TEXT NOT NULL,
    by_key TEXT NOT NULL,
    dedup_key TEXT NOT NULL,
    origin_json TEXT,
    rule_json TEXT NOT NULL,
    at_least TEXT NOT NULL,
    tally TEXT NOT NULL,
    raised_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    closed_at_ms INTEGER NOT NULL DEFAULT 0,
    outcome_json TEXT,
    removed_count INTEGER NOT NULL DEFAULT 0,
    notice INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS idx_things_requests_place
    ON things_requests (workspace, closed_at_ms, request);

CREATE INDEX IF NOT EXISTS idx_things_requests_session
    ON things_requests (session, closed_at_ms, request);

CREATE INDEX IF NOT EXISTS idx_things_requests_open_key
    ON things_requests (by_key, workspace, request_type, dedup_key, closed_at_ms);

CREATE INDEX IF NOT EXISTS idx_things_requests_deadline
    ON things_requests (closed_at_ms, expires_at_ms, request);

CREATE TABLE IF NOT EXISTS things_request_addressees (
    request TEXT NOT NULL,
    person TEXT NOT NULL,
    eligible INTEGER NOT NULL,
    closed INTEGER NOT NULL DEFAULT 0,
    reply_json TEXT,
    responded_at_ms INTEGER,
    PRIMARY KEY (request, person)
);

CREATE INDEX IF NOT EXISTS idx_things_request_addressees_inbox
    ON things_request_addressees (person, closed, request);

CREATE TABLE IF NOT EXISTS things_request_forms (
    request_type TEXT PRIMARY KEY,
    version INTEGER NOT NULL,
    fingerprint TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS things_role_request_invocations (
    session TEXT NOT NULL,
    workspace TEXT NOT NULL,
    role TEXT NOT NULL,
    invocation TEXT NOT NULL,
    request TEXT NOT NULL,
    PRIMARY KEY (session, workspace, role, invocation)
);

CREATE INDEX IF NOT EXISTS idx_things_role_invocations_req
    ON things_role_request_invocations (request);

CREATE TABLE IF NOT EXISTS things_elevation_approvals (
    session TEXT PRIMARY KEY,
    request TEXT NOT NULL,
    workspace TEXT NOT NULL,
    lasted_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS things_request_conversations (
    request TEXT NOT NULL,
    conversation TEXT NOT NULL,
    tool_call TEXT NOT NULL,
    card_status TEXT NOT NULL,
    PRIMARY KEY (request, conversation)
);

CREATE TABLE IF NOT EXISTS things_request_waiters (
    session TEXT NOT NULL,
    task TEXT NOT NULL,
    request TEXT NOT NULL,
    conversation TEXT NOT NULL,
    waiter_key TEXT NOT NULL,
    PRIMARY KEY (session, task)
);
";

pub fn init_requests_schema(conn: &Connection) -> Result<(), WorldError> {
    conn.execute_batch(REQUESTS_SCHEMA_SQL).map_err(map_sql_err)
}

pub(crate) fn req_sql_err(err: rusqlite::Error) -> RequestError {
    RequestError::World(map_sql_err(err))
}

pub(crate) fn req_json_err(err: serde_json::Error) -> RequestError {
    RequestError::World(WorldError::Storage(err.to_string()))
}

pub(crate) fn with_req_tx<T, F>(conn: &mut Connection, f: F) -> Result<T, RequestError>
where
    F: FnOnce(&Transaction<'_>) -> Result<T, RequestError>,
{
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(req_sql_err)?;
    let out = f(&tx)?;
    tx.commit().map_err(req_sql_err)?;
    Ok(out)
}

#[derive(Clone, Debug)]
pub(crate) struct StoredRequestRow {
    pub request: RequestId,
    pub workspace: WorkspaceId,
    pub session: Option<WorkspaceId>,
    pub request_type: String,
    pub version: u64,
    pub input: Value,
    pub why: String,
    pub by: Party,
    pub rule: RequestRule,
    pub at_least: Rung,
    pub raised_at_ms: i64,
    pub expires_at_ms: i64,
    pub closed_at_ms: i64,
    pub outcome: Option<RequestOutcome>,
    pub removed_count: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct StoredAddresseeRow {
    pub person: PrincipalId,
    pub eligible: bool,
    pub reply: Option<AddresseeReply>,
    pub responded_at_ms: Option<i64>,
}

pub(crate) fn encode_rung(rung: Rung) -> &'static str {
    match rung {
        Rung::Viewer => "viewer",
        Rung::Participant => "participant",
        Rung::Editor => "editor",
        Rung::Admin => "admin",
    }
}

pub(crate) fn parse_rung(raw: &str) -> Result<Rung, RequestError> {
    match raw {
        "viewer" => Ok(Rung::Viewer),
        "participant" => Ok(Rung::Participant),
        "editor" => Ok(Rung::Editor),
        "admin" => Ok(Rung::Admin),
        other => Err(RequestError::World(WorldError::Storage(format!(
            "invalid rung: {other}"
        )))),
    }
}

pub(crate) fn encode_tally(tally: RequestTallyVisibility) -> &'static str {
    match tally {
        RequestTallyVisibility::Hidden => "hidden",
        RequestTallyVisibility::Counts => "counts",
        RequestTallyVisibility::Full => "full",
    }
}

struct RawRequestRow {
    request: String,
    workspace: String,
    session: Option<String>,
    request_type: String,
    version: i64,
    input_json: String,
    why: String,
    by_json: String,
    rule_json: String,
    at_least: String,
    raised_at_ms: i64,
    expires_at_ms: i64,
    closed_at_ms: i64,
    outcome_json: Option<String>,
    removed_count: i64,
}

fn extract_raw_request(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawRequestRow> {
    Ok(RawRequestRow {
        request: row.get(0)?,
        workspace: row.get(1)?,
        session: row.get(2)?,
        request_type: row.get(3)?,
        version: row.get(4)?,
        input_json: row.get(5)?,
        why: row.get(6)?,
        by_json: row.get(7)?,
        rule_json: row.get(8)?,
        at_least: row.get(9)?,
        raised_at_ms: row.get(10)?,
        expires_at_ms: row.get(11)?,
        closed_at_ms: row.get(12)?,
        outcome_json: row.get(13)?,
        removed_count: row.get(14)?,
    })
}

fn parse_raw_request(raw: RawRequestRow) -> Result<StoredRequestRow, RequestError> {
    let storage_err = |e: roam_core::IdError| RequestError::World(WorldError::Storage(e.to_string()));
    let request = RequestId::parse(raw.request)?;
    let workspace = WorkspaceId::try_from(raw.workspace).map_err(storage_err)?;
    let session = raw
        .session
        .map(WorkspaceId::try_from)
        .transpose()
        .map_err(storage_err)?;
    Ok(StoredRequestRow {
        request,
        workspace,
        session,
        request_type: raw.request_type,
        version: u64::try_from(raw.version).unwrap_or(1),
        input: serde_json::from_str(&raw.input_json).map_err(req_json_err)?,
        why: raw.why,
        by: serde_json::from_str(&raw.by_json).map_err(req_json_err)?,
        rule: serde_json::from_str(&raw.rule_json).map_err(req_json_err)?,
        at_least: parse_rung(&raw.at_least)?,
        raised_at_ms: raw.raised_at_ms,
        expires_at_ms: raw.expires_at_ms,
        closed_at_ms: raw.closed_at_ms,
        outcome: raw
            .outcome_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(req_json_err)?,
        removed_count: usize::try_from(raw.removed_count).unwrap_or(0),
    })
}

const SELECT_REQUEST_COLS: &str = "SELECT request, workspace, session, request_type, version, input_json, why,
    by_json, rule_json, at_least, raised_at_ms, expires_at_ms, closed_at_ms, outcome_json, removed_count
    FROM things_requests";

pub(crate) fn load_request(conn: &Connection, request: &RequestId) -> Result<Option<StoredRequestRow>, RequestError> {
    let sql = format!("{SELECT_REQUEST_COLS} WHERE request = ?1");
    let raw = conn
        .query_row(&sql, [request.as_str()], extract_raw_request)
        .optional()
        .map_err(req_sql_err)?;
    raw.map(parse_raw_request).transpose()
}

pub(crate) fn load_open_by_key(
    conn: &Connection,
    by_key: &str,
    workspace: &WorkspaceId,
    request_type: &str,
    dedup_key: &str,
) -> Result<Option<StoredRequestRow>, RequestError> {
    let sql = format!(
        "{SELECT_REQUEST_COLS} WHERE by_key = ?1 AND workspace = ?2 AND request_type = ?3 AND dedup_key = ?4 AND closed_at_ms = ?5 LIMIT 1"
    );
    let raw = conn
        .query_row(
            &sql,
            params![by_key, workspace.as_str(), request_type, dedup_key, NO_TIME],
            extract_raw_request,
        )
        .optional()
        .map_err(req_sql_err)?;
    raw.map(parse_raw_request).transpose()
}

type RawAddr = (String, i64, Option<String>, Option<i64>);

fn parse_raw_addressee(raw: RawAddr) -> Result<StoredAddresseeRow, RequestError> {
    let person = PrincipalId::try_from(raw.0).map_err(|e| RequestError::World(WorldError::Storage(e.to_string())))?;
    let reply = raw
        .2
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(req_json_err)?;
    Ok(StoredAddresseeRow {
        person,
        eligible: raw.1 != 0,
        reply,
        responded_at_ms: raw.3,
    })
}

pub(crate) fn load_addressees(conn: &Connection, request: &RequestId) -> Result<Vec<StoredAddresseeRow>, RequestError> {
    let mut stmt = conn
        .prepare(
            "SELECT person, eligible, reply_json, responded_at_ms
             FROM things_request_addressees WHERE request = ?1 ORDER BY person ASC",
        )
        .map_err(req_sql_err)?;
    let raw_rows = stmt
        .query_map([request.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(req_sql_err)?;
    let mut out = Vec::new();
    for item in raw_rows {
        out.push(parse_raw_addressee(item.map_err(req_sql_err)?)?);
    }
    Ok(out)
}

/// Atomically settles an open request (`WHERE closed_at_ms = 0`); returns `AlreadySettled` if raced.
pub(crate) fn settle_request_tx(
    tx: &Transaction<'_>,
    request: &RequestId,
    outcome: &RequestOutcome,
) -> Result<(), RequestError> {
    let outcome_json = serde_json::to_string(outcome).map_err(req_json_err)?;
    let closed_at = outcome.at_ms().max(1);
    let updated = tx
        .execute(
            "UPDATE things_requests SET closed_at_ms = ?1, outcome_json = ?2
             WHERE request = ?3 AND closed_at_ms = ?4",
            params![closed_at, &outcome_json, request.as_str(), NO_TIME],
        )
        .map_err(req_sql_err)?;
    if updated != 1 {
        return Err(RequestError::AlreadySettled);
    }
    tx.execute(
        "UPDATE things_request_addressees SET closed = 1 WHERE request = ?1",
        [request.as_str()],
    )
    .map_err(req_sql_err)?;
    Ok(())
}

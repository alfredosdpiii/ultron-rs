//! Read and scan queries for the SQLite Durable store, matching upstream `sqlite/storage.ts`.

use crate::durable_store::rows::{
    AddressParts, decode_ops_json, decode_record_json, is_alive_at, is_current_only, scope_columns,
    submission_status_str, task_status_str, to_i64,
};
use crate::durable_store::schema::SqliteSchema;
use crate::sqlite::pragma::ReadTx;
use chord_delta::{Op, apply_immutable_batches};
use durable::{
    ConversationId, ConversationQuery, ConversationRecord, Cursor, DocumentAddress, DocumentId, DocumentPoint,
    DocumentQuery, DocumentRecord, EntryId, EntryQuery, EntryRecord, JsonObject, MAX_SAFE_ID, Page, ScanOrder, Seq,
    StorageError, StoredDocument, StoredEntry, SubmissionId, SubmissionQuery, SubmissionRecord, TaskId, TaskQuery,
    TaskRecord,
};
use rusqlite::{Connection, OptionalExtension, params_from_iter, types::Value as SqlValue};
use serde_json::{Value, json};

fn sql_err(err: rusqlite::Error) -> StorageError {
    StorageError::Failed(format!("sqlite query error: {err}"))
}

#[derive(Clone, Copy, Debug)]
struct ScanStart {
    order: ScanOrder,
    after: Option<i64>,
}

struct WhereBuilder {
    clauses: Vec<&'static str>,
    params: Vec<SqlValue>,
}

impl WhereBuilder {
    fn new(first_clause: &'static str, first_param: SqlValue) -> Self {
        Self {
            clauses: vec![first_clause],
            params: vec![first_param],
        }
    }

    fn push(&mut self, clause: &'static str, param: SqlValue) {
        self.clauses.push(clause);
        self.params.push(param);
    }

    fn push_clause(&mut self, clause: &'static str) {
        self.clauses.push(clause);
    }

    fn run_paged<T: serde::de::DeserializeOwned>(
        mut self,
        conn: &Connection,
        table: &str,
        direction: &str,
        limit: usize,
    ) -> Result<Vec<T>, StorageError> {
        self.params.push(SqlValue::Integer((limit + 1) as i64));
        let sql = format!(
            "SELECT record FROM {table} WHERE {} ORDER BY id {direction} LIMIT ?",
            self.clauses.join(" AND ")
        );
        query_json_rows(conn, &sql, &self.params)
    }
}

fn parse_cursor_after(cursor: &Cursor) -> Result<Option<i64>, StorageError> {
    match cursor.get("after") {
        None => Ok(None),
        Some(after) => match after.as_i64() {
            Some(after) if after.unsigned_abs() <= MAX_SAFE_ID => Ok(Some(after)),
            _ => Err(StorageError::Request("Invalid storage cursor".to_owned())),
        },
    }
}

fn resolve_scan_start(
    requested: Option<ScanOrder>,
    cursor: Option<&Cursor>,
    fallback: ScanOrder,
) -> Result<ScanStart, StorageError> {
    let Some(cursor) = cursor else {
        return Ok(ScanStart {
            order: requested.unwrap_or(fallback),
            after: None,
        });
    };
    let Some(after) = parse_cursor_after(cursor)? else {
        return Err(StorageError::Request("Invalid storage cursor".to_owned()));
    };
    let order = match cursor.get("order") {
        None => fallback,
        Some(val) => serde_json::from_value::<ScanOrder>(val.clone())
            .map_err(|_| StorageError::Request("Invalid storage cursor".to_owned()))?,
    };
    if let Some(req) = requested
        && req != order
    {
        return Err(StorageError::Request(format!(
            "The cursor continues a {} scan; the query asks for {}",
            order.as_str(),
            req.as_str()
        )));
    }
    Ok(ScanStart {
        order,
        after: Some(after),
    })
}

fn make_cursor(id: u64, order: ScanOrder) -> Cursor {
    let mut map = JsonObject::new();
    map.insert("after".to_owned(), json!(id));
    map.insert("order".to_owned(), json!(order.as_str()));
    map
}

fn build_page<T>(mut items: Vec<T>, limit: usize, order: ScanOrder, id_of: impl Fn(&T) -> u64) -> Page<T> {
    if items.len() <= limit {
        return Page { items, next: None };
    }
    items.truncate(limit);
    let next = items.last().map(|last| make_cursor(id_of(last), order));
    Page { items, next }
}

fn scan_bound(start: ScanStart) -> (&'static str, i64, &'static str) {
    match start.order {
        ScanOrder::Ascending => ("id > ?", start.after.unwrap_or(-1), "ASC"),
        ScanOrder::Descending => ("id < ?", start.after.unwrap_or(MAX_SAFE_ID as i64), "DESC"),
    }
}

fn query_json_rows<T: serde::de::DeserializeOwned>(
    conn: &Connection,
    sql: &str,
    params: &[SqlValue],
) -> Result<Vec<T>, StorageError> {
    let mut stmt = conn.prepare_cached(sql).map_err(sql_err)?;
    let rows = stmt
        .query_map(params_from_iter(params.iter()), |row| row.get::<_, String>(0))
        .map_err(sql_err)?;
    let mut out = Vec::new();
    for raw in rows {
        out.push(decode_record_json(&raw.map_err(sql_err)?)?);
    }
    Ok(out)
}

pub fn read_conversation(
    conn: &Connection,
    schema: &SqliteSchema,
    id: ConversationId,
) -> Result<Option<ConversationRecord>, StorageError> {
    let sql = format!("SELECT record FROM {} WHERE id = ?1", schema.tables.conversations);
    let raw: Option<String> = conn
        .prepare_cached(&sql)
        .map_err(sql_err)?
        .query_row([to_i64(id.0)?], |row| row.get(0))
        .optional()
        .map_err(sql_err)?;
    raw.map(|r| decode_record_json(&r)).transpose()
}

fn require_conversation(
    conn: &Connection,
    schema: &SqliteSchema,
    id: ConversationId,
) -> Result<ConversationRecord, StorageError> {
    read_conversation(conn, schema, id)?.ok_or_else(|| StorageError::Request(format!("Unknown conversation: {}", id.0)))
}

pub fn scan_conversations(
    conn: &Connection,
    schema: &SqliteSchema,
    query: &ConversationQuery,
    limit: usize,
    cursor: Option<&Cursor>,
) -> Result<Page<ConversationRecord>, StorageError> {
    let start = resolve_scan_start(query.order, cursor, ScanOrder::Ascending)?;
    let (clause, bound, dir) = scan_bound(start);
    let mut wb = WhereBuilder::new(clause, SqlValue::Integer(bound));
    if let Some(owner_conv) = query.owner_conversation_id {
        wb.push("owner_conversation_id = ?", SqlValue::Integer(to_i64(owner_conv.0)?));
    }
    if let Some(owner_task) = query.owner_task_id {
        wb.push("owner_task_id = ?", SqlValue::Integer(to_i64(owner_task.0)?));
    }
    let rows = wb.run_paged(conn, &schema.tables.conversations, dir, limit)?;
    Ok(build_page(rows, limit, start.order, |c: &ConversationRecord| c.id.0))
}

pub fn read_entry(conn: &Connection, schema: &SqliteSchema, id: EntryId) -> Result<Option<StoredEntry>, StorageError> {
    let sql = format!("SELECT record, commit_seq FROM {} WHERE id = ?1", schema.tables.entries);
    let row: Option<(String, i64)> = conn
        .prepare_cached(&sql)
        .map_err(sql_err)?
        .query_row([to_i64(id.0)?], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()
        .map_err(sql_err)?;
    let Some((raw, seq)) = row else {
        return Ok(None);
    };
    let entry: EntryRecord = decode_record_json(&raw)?;
    let commit_seq = u64::try_from(seq)
        .map(Seq)
        .map_err(|_| StorageError::Corrupt(format!("negative commit_seq {seq}")))?;
    Ok(Some(StoredEntry { entry, commit_seq }))
}

pub fn read_visible_entry(
    conn: &Connection,
    schema: &SqliteSchema,
    conversation_id: ConversationId,
    id: EntryId,
) -> Result<Option<StoredEntry>, StorageError> {
    let mut conversation = require_conversation(conn, schema, conversation_id)?;
    let Some(stored) = read_entry(conn, schema, id)? else {
        return Ok(None);
    };
    let mut upper = u64::MAX;
    while conversation.id != stored.entry.conversation_id {
        let Some(parent) = conversation.parent else {
            return Ok(None);
        };
        upper = upper.min(parent.at.0);
        conversation = require_conversation(conn, schema, parent.conversation_id)?;
    }
    if stored.entry.id.0 > upper {
        return Ok(None);
    }
    Ok(Some(stored))
}

fn query_head_in_conversation(
    conn: &Connection,
    schema: &SqliteSchema,
    conversation_id: ConversationId,
    upper: Option<u64>,
) -> Result<Option<EntryRecord>, StorageError> {
    let raw: Option<String> = match upper {
        None => {
            let sql = format!(
                "SELECT record FROM {} WHERE conversation_id = ?1 AND head IS NOT NULL ORDER BY id DESC LIMIT 1",
                schema.tables.entries
            );
            conn.prepare_cached(&sql)
                .map_err(sql_err)?
                .query_row([to_i64(conversation_id.0)?], |row| row.get(0))
                .optional()
                .map_err(sql_err)?
        }
        Some(cap) => {
            let sql = format!(
                "SELECT record FROM {} WHERE conversation_id = ?1 AND head IS NOT NULL AND id <= ?2 ORDER BY id DESC LIMIT 1",
                schema.tables.entries
            );
            conn.prepare_cached(&sql)
                .map_err(sql_err)?
                .query_row([to_i64(conversation_id.0)?, to_i64(cap)?], |row| row.get(0))
                .optional()
                .map_err(sql_err)?
        }
    };
    raw.map(|r| decode_record_json(&r)).transpose()
}

pub fn find_latest_head_marker(
    conn: &Connection,
    schema: &SqliteSchema,
    conversation_id: ConversationId,
    at_or_before: Option<EntryId>,
) -> Result<Option<EntryRecord>, StorageError> {
    let mut conversation = require_conversation(conn, schema, conversation_id)?;
    let mut upper = at_or_before.map(|id| id.0);
    loop {
        if let Some(found) = query_head_in_conversation(conn, schema, conversation.id, upper)? {
            return Ok(Some(found));
        }
        let Some(parent) = conversation.parent else {
            return Ok(None);
        };
        upper = Some(upper.map_or(parent.at.0, |u| u.min(parent.at.0)));
        conversation = require_conversation(conn, schema, parent.conversation_id)?;
    }
}

struct EntryWindow {
    order: ScanOrder,
    lower: Option<i64>,
    upper: Option<i64>,
}

impl EntryWindow {
    fn resolve(query: &EntryQuery, cursor: Option<&Cursor>) -> Result<Self, StorageError> {
        let start = resolve_scan_start(query.order, cursor, ScanOrder::Descending)?;
        let min_id = query.min_entry_id.map(|id| to_i64(id.0)).transpose()?;
        let max_id = query.max_entry_id.map(|id| to_i64(id.0)).transpose()?;
        let (lower, upper) = match start.order {
            ScanOrder::Descending => (min_id, opt_min(max_id, start.after.map(|a| a.saturating_sub(1)))),
            ScanOrder::Ascending => (opt_max(min_id, start.after.map(|a| a.saturating_add(1))), max_id),
        };
        Ok(Self {
            order: start.order,
            lower,
            upper,
        })
    }

    fn direction(&self) -> &'static str {
        match self.order {
            ScanOrder::Descending => "DESC",
            ScanOrder::Ascending => "ASC",
        }
    }

    fn segments(
        &self,
        conn: &Connection,
        schema: &SqliteSchema,
        conversation_id: ConversationId,
    ) -> Result<Vec<(ConversationId, Option<i64>)>, StorageError> {
        let mut conversation = require_conversation(conn, schema, conversation_id)?;
        let mut upper = self.upper;
        let mut out = Vec::new();
        loop {
            if self.lower.is_some_and(|min| upper.is_some_and(|u| u < min)) {
                break;
            }
            out.push((conversation.id, upper));
            let Some(parent) = conversation.parent else {
                break;
            };
            upper = opt_min(upper, Some(to_i64(parent.at.0)?));
            conversation = require_conversation(conn, schema, parent.conversation_id)?;
        }
        if self.order == ScanOrder::Ascending {
            out.reverse();
        }
        Ok(out)
    }
}

fn opt_min(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

fn opt_max(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, y) => x.or(y),
    }
}

pub fn scan_entries(
    conn: &Connection,
    schema: &SqliteSchema,
    query: &EntryQuery,
    limit: usize,
    cursor: Option<&Cursor>,
) -> Result<Page<EntryRecord>, StorageError> {
    let window = EntryWindow::resolve(query, cursor)?;
    let segments = window.segments(conn, schema, query.conversation_id)?;
    let mut values = Vec::new();
    for (conv_id, seg_upper) in segments {
        let mut wb = WhereBuilder::new("conversation_id = ?", SqlValue::Integer(to_i64(conv_id.0)?));
        if let Some(min_id) = window.lower {
            wb.push("id >= ?", SqlValue::Integer(min_id));
        }
        if let Some(max_id) = seg_upper {
            wb.push("id <= ?", SqlValue::Integer(max_id));
        }
        let rows = wb.run_paged(conn, &schema.tables.entries, window.direction(), limit - values.len())?;
        values.extend(rows);
        if values.len() > limit {
            break;
        }
    }
    Ok(build_page(values, limit, window.order, |e| e.id.0))
}

pub fn read_task(conn: &Connection, schema: &SqliteSchema, id: TaskId) -> Result<Option<TaskRecord>, StorageError> {
    let sql = format!("SELECT record FROM {} WHERE id = ?1", schema.tables.tasks);
    let raw: Option<String> = conn
        .prepare_cached(&sql)
        .map_err(sql_err)?
        .query_row([to_i64(id.0)?], |row| row.get(0))
        .optional()
        .map_err(sql_err)?;
    raw.map(|r| decode_record_json(&r)).transpose()
}

pub fn scan_tasks(
    conn: &Connection,
    schema: &SqliteSchema,
    query: &TaskQuery,
    limit: usize,
    cursor: Option<&Cursor>,
) -> Result<Page<TaskRecord>, StorageError> {
    let start = resolve_scan_start(query.order, cursor, ScanOrder::Ascending)?;
    let (clause, bound, dir) = scan_bound(start);
    let mut wb = WhereBuilder::new(clause, SqlValue::Integer(bound));
    if let Some(conv) = query.conversation_id {
        wb.push("conversation_id = ?", SqlValue::Integer(to_i64(conv.0)?));
    }
    if let Some(kind) = &query.kind {
        wb.push("kind = ?", SqlValue::Text(kind.clone()));
    }
    if let Some(status) = query.status {
        wb.push("status = ?", SqlValue::Text(task_status_str(status).to_owned()));
    }
    if let Some(abort) = query.abort_requested {
        wb.push("abort_requested = ?", SqlValue::Integer(i64::from(abort)));
    }
    if let Some(bg) = query.background {
        wb.push("background = ?", SqlValue::Integer(i64::from(bg)));
    }
    let rows = wb.run_paged(conn, &schema.tables.tasks, dir, limit)?;
    Ok(build_page(rows, limit, start.order, |t: &TaskRecord| t.id.0))
}

pub fn read_submission(
    conn: &Connection,
    schema: &SqliteSchema,
    id: SubmissionId,
) -> Result<Option<SubmissionRecord>, StorageError> {
    let sql = format!("SELECT record FROM {} WHERE id = ?1", schema.tables.submissions);
    let raw: Option<String> = conn
        .prepare_cached(&sql)
        .map_err(sql_err)?
        .query_row([to_i64(id.0)?], |row| row.get(0))
        .optional()
        .map_err(sql_err)?;
    raw.map(|r| decode_record_json(&r)).transpose()
}

pub fn scan_submissions(
    conn: &Connection,
    schema: &SqliteSchema,
    query: &SubmissionQuery,
    limit: usize,
    cursor: Option<&Cursor>,
) -> Result<Page<SubmissionRecord>, StorageError> {
    let start = resolve_scan_start(query.order, cursor, ScanOrder::Ascending)?;
    let (clause, bound, dir) = scan_bound(start);
    let mut wb = WhereBuilder::new(clause, SqlValue::Integer(bound));
    if let Some(conv) = query.conversation_id {
        wb.push("conversation_id = ?", SqlValue::Integer(to_i64(conv.0)?));
    }
    if let Some(status) = query.status {
        wb.push("status = ?", SqlValue::Text(submission_status_str(status).to_owned()));
    }
    let rows = wb.run_paged(conn, &schema.tables.submissions, dir, limit)?;
    Ok(build_page(rows, limit, start.order, |s: &SubmissionRecord| s.id.0))
}

pub fn read_submission_by_request(
    conn: &Connection,
    schema: &SqliteSchema,
    conversation_id: ConversationId,
    request_id: &str,
) -> Result<Option<SubmissionRecord>, StorageError> {
    let sql = format!(
        "SELECT record FROM {} WHERE conversation_id = ?1 AND request_id = ?2",
        schema.tables.submissions
    );
    let raw: Option<String> = conn
        .prepare_cached(&sql)
        .map_err(sql_err)?
        .query_row(rusqlite::params![to_i64(conversation_id.0)?, request_id], |row| {
            row.get(0)
        })
        .optional()
        .map_err(sql_err)?;
    raw.map(|r| decode_record_json(&r)).transpose()
}

pub fn find_document(
    conn: &Connection,
    schema: &SqliteSchema,
    address: &DocumentAddress,
    at: DocumentPoint,
) -> Result<Option<DocumentRecord>, StorageError> {
    let parts = AddressParts::from_address(address);
    let mut wb = WhereBuilder::new("kind = ?", SqlValue::Text(parts.kind));
    wb.push("scope_kind = ?", SqlValue::Text(parts.scope_kind.to_owned()));
    wb.push("owner_id = ?", SqlValue::Integer(parts.owner_id));
    wb.push("family = ?", SqlValue::Integer(parts.family));
    wb.push("key_value = ?", SqlValue::Text(parts.key_value));
    match at {
        DocumentPoint::Current => wb.push_clause("retired_at IS NULL"),
        DocumentPoint::At(seq) => {
            let seq_i64 = to_i64(seq.0)?;
            wb.push("created_at <= ?", SqlValue::Integer(seq_i64));
            wb.push("(retired_at IS NULL OR retired_at > ?)", SqlValue::Integer(seq_i64));
        }
    }
    wb.params.push(SqlValue::Integer(1));
    let sql = format!(
        "SELECT record FROM {} WHERE {} ORDER BY created_at DESC LIMIT ?",
        schema.tables.documents,
        wb.clauses.join(" AND ")
    );
    let mut rows = query_json_rows::<DocumentRecord>(conn, &sql, &wb.params)?;
    Ok(rows.pop())
}

fn load_base_revision(
    conn: &Connection,
    schema: &SqliteSchema,
    id: DocumentId,
    upper: i64,
) -> Result<(i64, u64, JsonObject), StorageError> {
    let sql = format!(
        "SELECT seq, version, content FROM {}
         WHERE document_id = ?1 AND kind = 'base' AND seq <= ?2 ORDER BY seq DESC LIMIT 1",
        schema.tables.document_revisions
    );
    let base: Option<(i64, i64, String)> = conn
        .prepare_cached(&sql)
        .map_err(sql_err)?
        .query_row([to_i64(id.0)?, upper], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()
        .map_err(sql_err)?;
    let Some((base_seq, ver_i64, content)) = base else {
        return Err(StorageError::Failed(format!(
            "Document {} is missing a required base",
            id.0
        )));
    };
    let version =
        u64::try_from(ver_i64).map_err(|_| StorageError::Corrupt(format!("negative document version {ver_i64}")))?;
    Ok((base_seq, version, decode_record_json(&content)?))
}

fn load_delta_tail(
    conn: &Connection,
    schema: &SqliteSchema,
    id: DocumentId,
    base_seq: i64,
    upper: i64,
    expected_version: u64,
) -> Result<Vec<Vec<Op>>, StorageError> {
    let sql = format!(
        "SELECT kind, version, content FROM {}
         WHERE document_id = ?1 AND seq > ?2 AND seq <= ?3 ORDER BY seq ASC",
        schema.tables.document_revisions
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(sql_err)?;
    let rows = stmt
        .query_map([to_i64(id.0)?, base_seq, upper], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sql_err)?;
    let expected_i64 = to_i64(expected_version)?;
    let mut batches = Vec::new();
    for row in rows {
        let (kind, ver_i64, content) = row.map_err(sql_err)?;
        if kind != "delta" || ver_i64 != expected_i64 {
            return Err(StorageError::Failed(format!(
                "Document {} crosses a stored version boundary without a base",
                id.0
            )));
        }
        batches.push(decode_ops_json(&content)?);
    }
    Ok(batches)
}

/// Materialize one document inside an existing transaction (`BEGIN DEFERRED` or `BEGIN IMMEDIATE`).
pub fn materialize_document_in_tx(
    conn: &Connection,
    schema: &SqliteSchema,
    id: DocumentId,
    at: DocumentPoint,
) -> Result<Option<StoredDocument>, StorageError> {
    let doc_sql = format!("SELECT record FROM {} WHERE id = ?1", schema.tables.documents);
    let raw: Option<String> = conn
        .prepare_cached(&doc_sql)
        .map_err(sql_err)?
        .query_row([to_i64(id.0)?], |row| row.get(0))
        .optional()
        .map_err(sql_err)?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let record: DocumentRecord = decode_record_json(&raw)?;
    if at != DocumentPoint::Current && is_current_only(&record) {
        return Err(StorageError::Request(format!(
            "Document {} does not retain historical content",
            id.0
        )));
    }
    if !is_alive_at(&record, at) {
        return Ok(None);
    }
    let upper = match at {
        DocumentPoint::Current => MAX_SAFE_ID as i64,
        DocumentPoint::At(seq) => to_i64(seq.0)?,
    };
    let (base_seq, version, base_obj) = load_base_revision(conn, schema, id, upper)?;
    let tail = load_delta_tail(conn, schema, id, base_seq, upper, version)?;
    let refs: Vec<&[Op]> = tail.iter().map(Vec::as_slice).collect();
    let value = match apply_immutable_batches(&Value::Object(base_obj), refs) {
        Ok(Value::Object(obj)) => obj,
        Ok(_) => return Err(StorageError::Failed(format!("Document {} is not an object", id.0))),
        Err(err) => return Err(StorageError::Failed(err.to_string())),
    };
    Ok(Some(StoredDocument {
        record,
        version,
        value,
        deltas_since_base: tail.len(),
    }))
}

pub fn read_document(
    conn: &Connection,
    schema: &SqliteSchema,
    id: DocumentId,
    at: DocumentPoint,
) -> Result<Option<StoredDocument>, StorageError> {
    let tx = ReadTx::begin(conn).map_err(|err| StorageError::Failed(err.to_string()))?;
    materialize_document_in_tx(tx.conn(), schema, id, at)
}

pub fn scan_documents(
    conn: &Connection,
    schema: &SqliteSchema,
    query: &DocumentQuery,
    limit: usize,
    cursor: Option<&Cursor>,
) -> Result<Page<DocumentRecord>, StorageError> {
    let scope = scope_columns(query.scope);
    let after = match cursor {
        Some(cursor) => parse_cursor_after(cursor)?,
        None => None,
    };
    let mut wb = WhereBuilder::new("scope_kind = ?", SqlValue::Text(scope.scope_kind.to_owned()));
    wb.push("owner_id = ?", SqlValue::Integer(scope.owner_id));
    wb.push("id > ?", SqlValue::Integer(after.unwrap_or(-1)));
    if let Some(kind) = &query.kind {
        wb.push("kind = ?", SqlValue::Text(kind.clone()));
    }
    match query.at {
        DocumentPoint::Current => wb.push_clause("retired_at IS NULL"),
        DocumentPoint::At(seq) => {
            let seq_i64 = to_i64(seq.0)?;
            wb.push("created_at <= ?", SqlValue::Integer(seq_i64));
            wb.push("(retired_at IS NULL OR retired_at > ?)", SqlValue::Integer(seq_i64));
        }
    }
    let rows = wb.run_paged(conn, &schema.tables.documents, "ASC", limit)?;
    Ok(build_page(rows, limit, ScanOrder::Ascending, |d: &DocumentRecord| {
        d.identity.id.0
    }))
}

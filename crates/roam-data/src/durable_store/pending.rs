//! Buffered per-table writes flushed inside one SQLite `BEGIN IMMEDIATE` commit transaction.

use crate::durable_store::rows::{
    AddressParts, encode_ops_json, encode_record_json, is_current_only, submission_status_str, task_status_str, to_i64,
    write_claim,
};
use crate::durable_store::schema::SqliteSchema;
use durable::{DocumentContent, DocumentRecord, Seq, StorageError, StorageWrite};
use rusqlite::{Connection, Statement, params};
use std::collections::{BTreeMap, BTreeSet};

fn sql_err(err: rusqlite::Error) -> StorageError {
    StorageError::Failed(format!("sqlite commit error: {err}"))
}

fn exec_rows<T>(
    conn: &Connection,
    sql: &str,
    rows: impl IntoIterator<Item = T>,
    mut run: impl FnMut(&mut Statement<'_>, T) -> Result<(), StorageError>,
) -> Result<(), StorageError> {
    let mut iter = rows.into_iter().peekable();
    if iter.peek().is_none() {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(sql).map_err(sql_err)?;
    for row in iter {
        run(&mut stmt, row)?;
    }
    Ok(())
}

struct ConversationRow {
    id: i64,
    owner_conv: Option<i64>,
    owner_task: Option<i64>,
    record: String,
}

impl ConversationRow {
    fn execute(&self, stmt: &mut Statement<'_>) -> Result<(), StorageError> {
        stmt.execute(params![self.id, self.owner_conv, self.owner_task, self.record])
            .map(|_| ())
            .map_err(sql_err)
    }
}

struct EntryRow {
    id: i64,
    conv_id: i64,
    head: Option<i64>,
    seq: i64,
    record: String,
}

impl EntryRow {
    fn execute(&self, stmt: &mut Statement<'_>) -> Result<(), StorageError> {
        stmt.execute(params![self.id, self.conv_id, self.head, self.seq, self.record])
            .map(|_| ())
            .map_err(sql_err)
    }
}

struct TaskRow {
    id: i64,
    conv_id: i64,
    kind: String,
    status: &'static str,
    abort: i64,
    background: i64,
    record: String,
}

impl TaskRow {
    fn execute(&self, stmt: &mut Statement<'_>) -> Result<(), StorageError> {
        stmt.execute(params![
            self.id,
            self.conv_id,
            self.kind,
            self.status,
            self.abort,
            self.background,
            self.record
        ])
        .map(|_| ())
        .map_err(sql_err)
    }
}

struct SubmissionRow {
    id: i64,
    conv_id: i64,
    request_id: Option<String>,
    status: &'static str,
    record: String,
}

impl SubmissionRow {
    fn execute(&self, stmt: &mut Statement<'_>) -> Result<(), StorageError> {
        stmt.execute(params![
            self.id,
            self.conv_id,
            self.request_id,
            self.status,
            self.record
        ])
        .map(|_| ())
        .map_err(sql_err)
    }
}

struct RevisionRow {
    doc_id: i64,
    seq: i64,
    kind: &'static str,
    version: i64,
    content: String,
}

impl RevisionRow {
    fn execute(&self, stmt: &mut Statement<'_>) -> Result<(), StorageError> {
        stmt.execute(params![self.doc_id, self.seq, self.kind, self.version, self.content])
            .map(|_| ())
            .map_err(sql_err)
    }
}

fn execute_document_row(stmt: &mut Statement<'_>, id: i64, record: &DocumentRecord) -> Result<(), StorageError> {
    let parts = AddressParts::from_record(record);
    stmt.execute(params![
        id,
        parts.kind,
        parts.family,
        parts.key_value,
        parts.scope_kind,
        parts.owner_id,
        to_i64(record.created_at.0)?,
        record.retired_at.map(|s| to_i64(s.0)).transpose()?,
        encode_record_json(record)?
    ])
    .map(|_| ())
    .map_err(sql_err)
}

#[derive(Default)]
pub(crate) struct PendingWrites {
    record_ids: BTreeMap<i64, &'static str>,
    conversations: Vec<ConversationRow>,
    entries: Vec<EntryRow>,
    tasks: BTreeMap<i64, TaskRow>,
    submissions: BTreeMap<i64, SubmissionRow>,
    documents: BTreeMap<i64, DocumentRecord>,
    cleared_docs: BTreeSet<i64>,
    revisions: BTreeMap<i64, Vec<RevisionRow>>,
}

impl PendingWrites {
    pub(crate) fn is_empty(&self) -> bool {
        self.record_ids.is_empty()
            && self.conversations.is_empty()
            && self.entries.is_empty()
            && self.tasks.is_empty()
            && self.submissions.is_empty()
            && self.documents.is_empty()
            && self.cleared_docs.is_empty()
            && self.revisions.is_empty()
    }

    pub(crate) fn record_write(&mut self, write: &StorageWrite, seq: Seq) -> Result<(), StorageError> {
        if let Some((id, table)) = write_claim(write) {
            self.record_ids.insert(to_i64(id)?, table.as_str());
        }
        match write {
            StorageWrite::Conversation { value } => {
                self.conversations.push(ConversationRow {
                    id: to_i64(value.id.0)?,
                    owner_conv: value.owner.map(|o| to_i64(o.conversation_id.0)).transpose()?,
                    owner_task: value.owner.map(|o| to_i64(o.task_id.0)).transpose()?,
                    record: encode_record_json(value)?,
                });
            }
            StorageWrite::Entry { value } => {
                self.entries.push(EntryRow {
                    id: to_i64(value.id.0)?,
                    conv_id: to_i64(value.conversation_id.0)?,
                    head: value.head.map(|h| to_i64(h.0)).transpose()?,
                    seq: to_i64(seq.0)?,
                    record: encode_record_json(value)?,
                });
            }
            StorageWrite::Task { value } => {
                let id = to_i64(value.id.0)?;
                self.tasks.insert(
                    id,
                    TaskRow {
                        id,
                        conv_id: to_i64(value.conversation_id.0)?,
                        kind: value.kind.clone(),
                        status: task_status_str(value.state.status()),
                        abort: i64::from(value.abort_requested),
                        background: i64::from(value.background),
                        record: encode_record_json(value)?,
                    },
                );
            }
            StorageWrite::Submission { value } => {
                let id = to_i64(value.id.0)?;
                self.submissions.insert(
                    id,
                    SubmissionRow {
                        id,
                        conv_id: to_i64(value.conversation_id.0)?,
                        request_id: value.request_id.clone(),
                        status: submission_status_str(value.status),
                        record: encode_record_json(value)?,
                    },
                );
            }
            StorageWrite::DocumentCreate { .. }
            | StorageWrite::DocumentCopy { .. }
            | StorageWrite::DocumentChange { .. }
            | StorageWrite::DocumentRetire { .. } => {}
        }
        Ok(())
    }

    pub(crate) fn record_document(
        &mut self,
        record: &DocumentRecord,
        content: Option<&DocumentContent>,
        created_or_retired: bool,
        retired: bool,
        seq: Seq,
    ) -> Result<(), StorageError> {
        let doc_id = to_i64(record.identity.id.0)?;
        let current_only = is_current_only(record);
        if created_or_retired {
            self.documents.insert(doc_id, record.clone());
        }
        if let Some(content) = content {
            if current_only && matches!(content, DocumentContent::Base { .. }) {
                self.clear_doc(doc_id);
            }
            self.revisions
                .entry(doc_id)
                .or_default()
                .push(build_revision_row(doc_id, seq, content)?);
        }
        if retired && current_only {
            self.clear_doc(doc_id);
        }
        Ok(())
    }

    fn clear_doc(&mut self, doc_id: i64) {
        self.cleared_docs.insert(doc_id);
        self.revisions.remove(&doc_id);
    }

    fn flush_core_tables(&mut self, conn: &Connection, schema: &SqliteSchema) -> Result<(), StorageError> {
        let t = &schema.tables;
        exec_rows(
            conn,
            &format!(
                "INSERT INTO {} (id, record_type) VALUES (?1, ?2) ON CONFLICT(id) DO NOTHING",
                t.record_ids
            ),
            std::mem::take(&mut self.record_ids),
            |stmt, (id, kind)| stmt.execute(params![id, kind]).map(|_| ()).map_err(sql_err),
        )?;
        exec_rows(
            conn,
            &format!(
                "INSERT INTO {} (id, owner_conversation_id, owner_task_id, record) VALUES (?1, ?2, ?3, ?4)",
                t.conversations
            ),
            std::mem::take(&mut self.conversations),
            |stmt, row| row.execute(stmt),
        )?;
        exec_rows(
            conn,
            &format!(
                "INSERT INTO {} (id, conversation_id, head, commit_seq, record) VALUES (?1, ?2, ?3, ?4, ?5)",
                t.entries
            ),
            std::mem::take(&mut self.entries),
            |stmt, row| row.execute(stmt),
        )?;
        Ok(())
    }

    fn flush_mutable_tables(&mut self, conn: &Connection, schema: &SqliteSchema) -> Result<(), StorageError> {
        let t = &schema.tables;
        exec_rows(
            conn,
            &format!(
                "INSERT INTO {} (id, conversation_id, kind, status, abort_requested, background, record)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET conversation_id = excluded.conversation_id, kind = excluded.kind,
                 status = excluded.status, abort_requested = excluded.abort_requested,
                 background = excluded.background, record = excluded.record",
                t.tasks
            ),
            std::mem::take(&mut self.tasks).into_values(),
            |stmt, row| row.execute(stmt),
        )?;
        exec_rows(
            conn,
            &format!(
                "INSERT INTO {} (id, conversation_id, request_id, status, record)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET conversation_id = excluded.conversation_id,
                 request_id = excluded.request_id, status = excluded.status, record = excluded.record",
                t.submissions
            ),
            std::mem::take(&mut self.submissions).into_values(),
            |stmt, row| row.execute(stmt),
        )?;
        Ok(())
    }

    fn flush_document_tables(&mut self, conn: &Connection, schema: &SqliteSchema) -> Result<(), StorageError> {
        let t = &schema.tables;
        exec_rows(
            conn,
            &format!(
                "INSERT INTO {} (id, kind, family, key_value, scope_kind, owner_id, created_at, retired_at, record)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(id) DO UPDATE SET retired_at = excluded.retired_at, record = excluded.record",
                t.documents
            ),
            std::mem::take(&mut self.documents),
            |stmt, (id, record)| execute_document_row(stmt, id, &record),
        )?;
        exec_rows(
            conn,
            &format!("DELETE FROM {} WHERE document_id = ?1", t.document_revisions),
            std::mem::take(&mut self.cleared_docs),
            |stmt, doc_id| stmt.execute([doc_id]).map(|_| ()).map_err(sql_err),
        )?;
        exec_rows(
            conn,
            &format!(
                "INSERT INTO {} (document_id, seq, kind, version, content) VALUES (?1, ?2, ?3, ?4, ?5)",
                t.document_revisions
            ),
            std::mem::take(&mut self.revisions).into_values().flatten(),
            |stmt, row| row.execute(stmt),
        )?;
        Ok(())
    }

    pub(crate) fn flush(&mut self, conn: &Connection, schema: &SqliteSchema) -> Result<(), StorageError> {
        if self.is_empty() {
            return Ok(());
        }
        self.flush_core_tables(conn, schema)?;
        self.flush_mutable_tables(conn, schema)?;
        self.flush_document_tables(conn, schema)?;
        Ok(())
    }
}

fn build_revision_row(doc_id: i64, seq: Seq, content: &DocumentContent) -> Result<RevisionRow, StorageError> {
    let (kind, version, encoded) = match content {
        DocumentContent::Base { version, value } => ("base", to_i64(*version)?, encode_record_json(value)?),
        DocumentContent::Delta { version, ops } => ("delta", to_i64(*version)?, encode_ops_json(ops)?),
    };
    Ok(RevisionRow {
        doc_id,
        seq: to_i64(seq.0)?,
        kind,
        version,
        content: encoded,
    })
}

//! SQLite-backed versioned document operations over `chord_documents`, `chord_revisions`, and `chord_meta`.

use crate::schema::ChordStoreError;
use crate::sqlite::pragma::ImmediateTx;
use chord_delta::Op;
use rusqlite::{Connection, OptionalExtension, Params, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const RECORD_COLS: &str =
    "id, owner, namespace, kind, key, history, created_at, retired_at, meta, host, revision, version, fingerprint";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentAddress {
    pub owner: String,
    pub namespace: String,
    pub kind: String,
    pub key: String,
}

impl DocumentAddress {
    pub fn new(
        owner: impl Into<String>,
        namespace: impl Into<String>,
        kind: impl Into<String>,
        key: impl Into<String>,
    ) -> Self {
        Self {
            owner: owner.into(),
            namespace: namespace.into(),
            kind: kind.into(),
            key: key.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentHistory {
    None,
    Latest,
    Rewindable,
}

impl DocumentHistory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Latest => "latest",
            Self::Rewindable => "rewindable",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, ChordStoreError> {
        match raw {
            "none" => Ok(Self::None),
            "latest" => Ok(Self::Latest),
            "rewindable" => Ok(Self::Rewindable),
            other => Err(ChordStoreError::InvalidSchema(format!(
                "unknown document history rule {other:?}"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionKind {
    Base,
    Delta,
}

impl RevisionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Delta => "delta",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentSpec {
    pub version: u32,
    pub fingerprint: String,
    pub history: DocumentHistory,
    pub host_keyed: bool,
    pub checkpoint_every: usize,
}

impl DocumentSpec {
    pub fn new(version: u32, fingerprint: impl Into<String>, history: DocumentHistory) -> Self {
        Self {
            version,
            fingerprint: fingerprint.into(),
            history,
            host_keyed: false,
            checkpoint_every: 32,
        }
    }

    pub fn with_host_keyed(mut self, host_keyed: bool) -> Self {
        self.host_keyed = host_keyed;
        self
    }

    pub fn with_checkpoint_every(mut self, checkpoint_every: usize) -> Self {
        self.checkpoint_every = checkpoint_every;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentRecord {
    pub id: i64,
    pub owner: String,
    pub namespace: String,
    pub kind: String,
    pub key: String,
    pub history: DocumentHistory,
    pub created_at: i64,
    pub retired_at: Option<i64>,
    pub meta: Option<String>,
    pub host: Option<String>,
    pub revision: i64,
    pub version: u32,
    pub fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentRevision {
    pub document_id: i64,
    pub seq: i64,
    pub kind: RevisionKind,
    pub version: u32,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoadedDocument {
    pub id: i64,
    pub revision: i64,
    pub version: u32,
    pub fingerprint: String,
    pub value: Value,
    pub deltas_since_base: usize,
}

fn decode_record(row: &Row<'_>) -> Result<DocumentRecord, ChordStoreError> {
    let history_raw: String = row.get(5).map_err(ChordStoreError::from_rusqlite)?;
    let version_i64: i64 = row.get(11).map_err(ChordStoreError::from_rusqlite)?;
    let version = u32::try_from(version_i64)
        .map_err(|_| ChordStoreError::InvalidSchema(format!("invalid document version {version_i64}")))?;
    Ok(DocumentRecord {
        id: row.get(0).map_err(ChordStoreError::from_rusqlite)?,
        owner: row.get(1).map_err(ChordStoreError::from_rusqlite)?,
        namespace: row.get(2).map_err(ChordStoreError::from_rusqlite)?,
        kind: row.get(3).map_err(ChordStoreError::from_rusqlite)?,
        key: row.get(4).map_err(ChordStoreError::from_rusqlite)?,
        history: DocumentHistory::parse(&history_raw)?,
        created_at: row.get(6).map_err(ChordStoreError::from_rusqlite)?,
        retired_at: row.get(7).map_err(ChordStoreError::from_rusqlite)?,
        meta: row.get(8).map_err(ChordStoreError::from_rusqlite)?,
        host: row.get(9).map_err(ChordStoreError::from_rusqlite)?,
        revision: row.get(10).map_err(ChordStoreError::from_rusqlite)?,
        version,
        fingerprint: row.get(12).map_err(ChordStoreError::from_rusqlite)?,
    })
}

fn query_records(conn: &Connection, sql: &str, args: impl Params) -> Result<Vec<DocumentRecord>, ChordStoreError> {
    let mut stmt = conn.prepare_cached(sql).map_err(ChordStoreError::from_rusqlite)?;
    let rows = stmt
        .query_map(args, |r| Ok(decode_record(r)))
        .map_err(ChordStoreError::from_rusqlite)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(ChordStoreError::from_rusqlite)??);
    }
    Ok(out)
}

fn validate_readable(record: &DocumentRecord, spec: &DocumentSpec) -> Result<(), ChordStoreError> {
    if spec.host_keyed != record.host.is_some() {
        return Err(ChordStoreError::HostMismatch(format!(
            "document {} ({}/{}/{}): host_keyed={} disagrees with stored host={:?}",
            record.id, record.owner, record.namespace, record.kind, spec.host_keyed, record.host
        )));
    }
    if record.version > spec.version {
        return Err(ChordStoreError::DowngradeRefused {
            target: format!("{}/{}/{}:{}", record.owner, record.namespace, record.kind, record.key),
            stored_version: record.version,
            code_version: spec.version,
        });
    }
    if record.version == spec.version && record.fingerprint != spec.fingerprint {
        return Err(ChordStoreError::FingerprintMismatch {
            target: format!("{}/{}/{}:{}", record.owner, record.namespace, record.kind, record.key),
            version: record.version,
            stored: record.fingerprint.clone(),
            expected: spec.fingerprint.clone(),
        });
    }
    Ok(())
}

fn next_seq(conn: &Connection) -> Result<i64, ChordStoreError> {
    conn.query_row(
        "UPDATE chord_meta SET last_seq = last_seq + 1 WHERE singleton = 1 RETURNING last_seq",
        [],
        |row| row.get(0),
    )
    .map_err(ChordStoreError::from_rusqlite)
}

fn allocate_id_and_seq(conn: &Connection) -> Result<(i64, i64), ChordStoreError> {
    conn.query_row(
        "UPDATE chord_meta SET last_seq = last_seq + 1, next_id = next_id + 1
         WHERE singleton = 1 RETURNING next_id - 1, last_seq",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .map_err(ChordStoreError::from_rusqlite)
}

fn read_live_at_revision(
    conn: &Connection,
    document_id: i64,
    expected_revision: i64,
) -> Result<DocumentRecord, ChordStoreError> {
    let sql = format!("SELECT {RECORD_COLS} FROM chord_documents WHERE id = ?1");
    let rec = conn
        .query_row(&sql, [document_id], |r| Ok(decode_record(r)))
        .optional()
        .map_err(ChordStoreError::from_rusqlite)?
        .transpose()?;
    match rec {
        Some(record) if record.retired_at.is_none() && record.revision == expected_revision => Ok(record),
        _ => Err(ChordStoreError::RevisionConflict {
            document_id,
            expected_revision,
        }),
    }
}

pub fn create_document(
    conn: &Connection,
    address: &DocumentAddress,
    spec: &DocumentSpec,
    initial_value: &Value,
    meta: Option<&str>,
) -> Result<DocumentRecord, ChordStoreError> {
    if spec.version < 1 {
        return Err(ChordStoreError::InvalidSchema(
            "document version must be >= 1".to_owned(),
        ));
    }
    let host = if spec.host_keyed {
        if address.key.is_empty() {
            return Err(ChordStoreError::HostMismatch(
                "host-keyed document requires a non-empty key".to_owned(),
            ));
        }
        Some(address.key.as_str())
    } else {
        None
    };

    let (id, seq) = {
        let tx = ImmediateTx::begin(conn)?;
        let (id, seq) = allocate_id_and_seq(tx.conn())?;
        tx.conn()
            .execute(
                "INSERT INTO chord_documents
                 (id, owner, namespace, kind, key, history, created_at, retired_at, meta, host, revision, version, fingerprint)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, 1, ?10, ?11)",
                params![
                    id,
                    &address.owner,
                    &address.namespace,
                    &address.kind,
                    &address.key,
                    spec.history.as_str(),
                    seq,
                    meta,
                    host,
                    i64::from(spec.version),
                    &spec.fingerprint,
                ],
            )
            .map_err(ChordStoreError::from_rusqlite)?;
        tx.conn()
            .execute(
                "INSERT INTO chord_revisions (document_id, seq, kind, version, content) VALUES (?1, ?2, 'base', ?3, ?4)",
                params![id, seq, i64::from(spec.version), initial_value.to_string()],
            )
            .map_err(ChordStoreError::from_rusqlite)?;
        tx.commit()?;
        (id, seq)
    };

    Ok(DocumentRecord {
        id,
        owner: address.owner.clone(),
        namespace: address.namespace.clone(),
        kind: address.kind.clone(),
        key: address.key.clone(),
        history: spec.history,
        created_at: seq,
        retired_at: None,
        meta: meta.map(str::to_owned),
        host: host.map(str::to_owned),
        revision: 1,
        version: spec.version,
        fingerprint: spec.fingerprint.clone(),
    })
}

pub fn find_document(conn: &Connection, address: &DocumentAddress) -> Result<Option<DocumentRecord>, ChordStoreError> {
    let sql = format!(
        "SELECT {RECORD_COLS} FROM chord_documents
         WHERE owner = ?1 AND namespace = ?2 AND kind = ?3 AND key = ?4 AND retired_at IS NULL"
    );
    conn.query_row(
        &sql,
        params![&address.owner, &address.namespace, &address.kind, &address.key],
        |r| Ok(decode_record(r)),
    )
    .optional()
    .map_err(ChordStoreError::from_rusqlite)?
    .transpose()
}

pub fn find_document_at_seq(
    conn: &Connection,
    address: &DocumentAddress,
    seq: i64,
) -> Result<Option<DocumentRecord>, ChordStoreError> {
    let sql = format!(
        "SELECT {RECORD_COLS} FROM chord_documents
         WHERE owner = ?1 AND namespace = ?2 AND kind = ?3 AND key = ?4
           AND created_at <= ?5 AND (retired_at IS NULL OR retired_at > ?5)
         ORDER BY created_at DESC LIMIT 1"
    );
    conn.query_row(
        &sql,
        params![&address.owner, &address.namespace, &address.kind, &address.key, seq],
        |r| Ok(decode_record(r)),
    )
    .optional()
    .map_err(ChordStoreError::from_rusqlite)?
    .transpose()
}

pub fn load_document(
    conn: &Connection,
    address: &DocumentAddress,
    spec: &DocumentSpec,
) -> Result<Option<LoadedDocument>, ChordStoreError> {
    let Some(record) = find_document(conn, address)? else {
        return Ok(None);
    };
    load_record_at(conn, &record, spec, i64::MAX).map(Some)
}

pub fn load_document_at_seq(
    conn: &Connection,
    address: &DocumentAddress,
    spec: &DocumentSpec,
    seq: i64,
) -> Result<Option<LoadedDocument>, ChordStoreError> {
    let Some(record) = find_document_at_seq(conn, address, seq)? else {
        return Ok(None);
    };
    load_record_at(conn, &record, spec, seq).map(Some)
}

fn load_record_at(
    conn: &Connection,
    record: &DocumentRecord,
    spec: &DocumentSpec,
    max_seq: i64,
) -> Result<LoadedDocument, ChordStoreError> {
    validate_readable(record, spec)?;

    let (base_seq, base_ver, mut value) = load_latest_base(conn, record.id, max_seq)?;
    let deltas_since_base = replay_deltas_after(conn, record.id, base_seq, max_seq, &mut value)?;

    Ok(LoadedDocument {
        id: record.id,
        revision: record.revision,
        version: base_ver,
        fingerprint: record.fingerprint.clone(),
        value,
        deltas_since_base,
    })
}

fn load_latest_base(conn: &Connection, document_id: i64, max_seq: i64) -> Result<(i64, u32, Value), ChordStoreError> {
    let base: Option<(i64, i64, String)> = conn
        .query_row(
            "SELECT seq, version, content FROM chord_revisions
             WHERE document_id = ?1 AND kind = 'base' AND seq <= ?2
             ORDER BY seq DESC LIMIT 1",
            params![document_id, max_seq],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(ChordStoreError::from_rusqlite)?;
    let Some((seq, ver_i64, content)) = base else {
        return Err(ChordStoreError::NotFound(format!(
            "document {document_id} has no base revision at seq <= {max_seq}"
        )));
    };
    let ver = u32::try_from(ver_i64)
        .map_err(|_| ChordStoreError::InvalidSchema(format!("invalid base version {ver_i64}")))?;
    let val: Value = serde_json::from_str(&content)
        .map_err(|err| ChordStoreError::InvalidRow(format!("corrupt base json for doc {document_id}: {err}")))?;
    Ok((seq, ver, val))
}

fn replay_deltas_after(
    conn: &Connection,
    document_id: i64,
    base_seq: i64,
    max_seq: i64,
    value: &mut Value,
) -> Result<usize, ChordStoreError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT content FROM chord_revisions
             WHERE document_id = ?1 AND kind = 'delta' AND seq > ?2 AND seq <= ?3
             ORDER BY seq ASC",
        )
        .map_err(ChordStoreError::from_rusqlite)?;
    let rows = stmt
        .query_map(params![document_id, base_seq, max_seq], |r| r.get::<_, String>(0))
        .map_err(ChordStoreError::from_rusqlite)?;

    let mut count = 0usize;
    for row_res in rows {
        let ops = parse_delta_ops(&row_res.map_err(ChordStoreError::from_rusqlite)?)?;
        let current = std::mem::replace(value, Value::Null);
        *value = chord_delta::apply(current, ops).map_err(|err| ChordStoreError::Delta(err.to_string()))?;
        count += 1;
    }
    Ok(count)
}

fn parse_delta_ops(json_text: &str) -> Result<Vec<Op>, ChordStoreError> {
    let raw: Value =
        serde_json::from_str(json_text).map_err(|err| ChordStoreError::Delta(format!("invalid delta json: {err}")))?;
    let Some(items) = raw.as_array() else {
        return Err(ChordStoreError::Delta(
            "delta revision must be a JSON array of ops".to_owned(),
        ));
    };
    items
        .iter()
        .map(|item| Op::from_json(item).map_err(|err| ChordStoreError::Delta(err.to_string())))
        .collect()
}

/// Applies an optimistic-concurrency document change (delta or new base revision) at `expected_revision`.
pub fn change_document(
    conn: &Connection,
    document_id: i64,
    expected_revision: i64,
    spec: &DocumentSpec,
    ops: &[Op],
    new_value: &Value,
    force_base: bool,
) -> Result<(i64, DocumentRecord), ChordStoreError> {
    let tx = ImmediateTx::begin(conn)?;
    let mut record = read_live_at_revision(tx.conn(), document_id, expected_revision)?;
    validate_readable(&record, spec)?;

    let write_base = should_write_base(tx.conn(), &record, spec, force_base)?;
    let seq = next_seq(tx.conn())?;
    let (rev_kind, content) = if write_base {
        (RevisionKind::Base, new_value.to_string())
    } else {
        (
            RevisionKind::Delta,
            Value::Array(ops.iter().map(Op::to_json).collect()).to_string(),
        )
    };

    tx.conn()
        .execute(
            "INSERT INTO chord_revisions (document_id, seq, kind, version, content) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![document_id, seq, rev_kind.as_str(), i64::from(spec.version), content],
        )
        .map_err(ChordStoreError::from_rusqlite)?;

    apply_conditional_doc_update(tx.conn(), &record, spec, write_base)?;
    if write_base && record.history != DocumentHistory::Rewindable {
        tx.conn()
            .execute(
                "DELETE FROM chord_revisions WHERE document_id = ?1 AND seq < ?2",
                params![document_id, seq],
            )
            .map_err(ChordStoreError::from_rusqlite)?;
    }

    tx.commit()?;
    record.revision += 1;
    record.version = spec.version;
    record.fingerprint = spec.fingerprint.clone();
    Ok((seq, record))
}

fn should_write_base(
    conn: &Connection,
    record: &DocumentRecord,
    spec: &DocumentSpec,
    force_base: bool,
) -> Result<bool, ChordStoreError> {
    if force_base || record.version != spec.version {
        return Ok(true);
    }
    if spec.checkpoint_every == 0 {
        return Ok(false);
    }
    let deltas: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM chord_revisions
             WHERE document_id = ?1 AND kind = 'delta'
               AND seq > COALESCE(
                   (SELECT MAX(seq) FROM chord_revisions WHERE document_id = ?1 AND kind = 'base'),
                   0
               )",
            [record.id],
            |r| r.get(0),
        )
        .map_err(ChordStoreError::from_rusqlite)?;
    Ok(deltas >= spec.checkpoint_every as i64)
}

fn apply_conditional_doc_update(
    conn: &Connection,
    record: &DocumentRecord,
    spec: &DocumentSpec,
    write_base: bool,
) -> Result<(), ChordStoreError> {
    let changed = if write_base {
        conn.execute(
            "UPDATE chord_documents SET revision = revision + 1, version = ?1, fingerprint = ?2
             WHERE id = ?3 AND revision = ?4 AND retired_at IS NULL",
            params![i64::from(spec.version), &spec.fingerprint, record.id, record.revision],
        )
    } else {
        conn.execute(
            "UPDATE chord_documents SET revision = revision + 1
             WHERE id = ?1 AND revision = ?2 AND version = ?3 AND retired_at IS NULL",
            params![record.id, record.revision, i64::from(spec.version)],
        )
    }
    .map_err(ChordStoreError::from_rusqlite)?;
    if changed != 1 {
        return Err(ChordStoreError::RevisionConflict {
            document_id: record.id,
            expected_revision: record.revision,
        });
    }
    Ok(())
}

/// Retires a live document at `expected_revision`, freeing its address for a future incarnation.
pub fn retire_document(conn: &Connection, document_id: i64, expected_revision: i64) -> Result<i64, ChordStoreError> {
    let tx = ImmediateTx::begin(conn)?;
    let record = read_live_at_revision(tx.conn(), document_id, expected_revision)?;
    let seq = next_seq(tx.conn())?;

    let updated = match record.history {
        DocumentHistory::None => tx
            .conn()
            .execute(
                "DELETE FROM chord_documents WHERE id = ?1 AND revision = ?2 AND retired_at IS NULL",
                params![document_id, expected_revision],
            )
            .map_err(ChordStoreError::from_rusqlite)?,
        DocumentHistory::Latest | DocumentHistory::Rewindable => tx
            .conn()
            .execute(
                "UPDATE chord_documents SET retired_at = ?1 WHERE id = ?2 AND revision = ?3 AND retired_at IS NULL",
                params![seq, document_id, expected_revision],
            )
            .map_err(ChordStoreError::from_rusqlite)?,
    };
    if updated != 1 {
        return Err(ChordStoreError::RevisionConflict {
            document_id,
            expected_revision,
        });
    }
    if record.history != DocumentHistory::Rewindable {
        tx.conn()
            .execute("DELETE FROM chord_revisions WHERE document_id = ?1", [document_id])
            .map_err(ChordStoreError::from_rusqlite)?;
    }
    tx.commit()?;
    Ok(seq)
}

pub fn list_documents_by_scope(
    conn: &Connection,
    owner: &str,
    namespace: &str,
    kind: Option<&str>,
    after_id: i64,
    limit: usize,
) -> Result<Vec<DocumentRecord>, ChordStoreError> {
    let limit_i64 =
        i64::try_from(limit).map_err(|_| ChordStoreError::InvalidRow(format!("limit {limit} out of range")))?;
    if let Some(k) = kind {
        let sql = format!(
            "SELECT {RECORD_COLS} FROM chord_documents
             WHERE owner = ?1 AND namespace = ?2 AND kind = ?3 AND id > ?4 AND retired_at IS NULL
             ORDER BY id ASC LIMIT ?5"
        );
        query_records(conn, &sql, params![owner, namespace, k, after_id, limit_i64])
    } else {
        let sql = format!(
            "SELECT {RECORD_COLS} FROM chord_documents
             WHERE owner = ?1 AND namespace = ?2 AND id > ?3 AND retired_at IS NULL
             ORDER BY id ASC LIMIT ?4"
        );
        query_records(conn, &sql, params![owner, namespace, after_id, limit_i64])
    }
}

pub fn list_documents_by_host(
    conn: &Connection,
    host: &str,
    after_id: i64,
    limit: usize,
) -> Result<Vec<DocumentRecord>, ChordStoreError> {
    let limit_i64 =
        i64::try_from(limit).map_err(|_| ChordStoreError::InvalidRow(format!("limit {limit} out of range")))?;
    let sql = format!(
        "SELECT {RECORD_COLS} FROM chord_documents
         WHERE host = ?1 AND id > ?2 AND retired_at IS NULL
         ORDER BY id ASC LIMIT ?3"
    );
    query_records(conn, &sql, params![host, after_id, limit_i64])
}

pub fn list_document_incarnations(
    conn: &Connection,
    address: &DocumentAddress,
) -> Result<Vec<DocumentRecord>, ChordStoreError> {
    let sql = format!(
        "SELECT {RECORD_COLS} FROM chord_documents
         WHERE owner = ?1 AND namespace = ?2 AND kind = ?3 AND key = ?4
         ORDER BY created_at ASC"
    );
    query_records(
        conn,
        &sql,
        params![&address.owner, &address.namespace, &address.kind, &address.key],
    )
}

//! Atomic multi-batch SQLite commit engine matching upstream `sqlite/commit.ts`.

use crate::durable_store::pending::PendingWrites;
use crate::durable_store::queries::materialize_document_in_tx;
use crate::durable_store::rows::{
    AddressParts, RecordTable, decode_record_json, to_i64, validate_write_indexed_strings, write_claim,
};
use crate::durable_store::schema::SqliteSchema;
use crate::sqlite::pragma::ImmediateTx;
use durable::{
    DocumentContent, DocumentCopySource, DocumentCreate, DocumentRecord, DocumentScope, MAX_SAFE_ID, Seq, StorageError,
    StorageWrite,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

fn sql_err(err: rusqlite::Error) -> StorageError {
    StorageError::Failed(format!("sqlite commit error: {err}"))
}

fn load_map_by_id<V>(
    conn: &Connection,
    sql: &str,
    ids: &BTreeSet<u64>,
    mut decode: impl FnMut(&Row<'_>) -> Result<V, StorageError>,
) -> Result<HashMap<u64, V>, StorageError> {
    let mut out = HashMap::with_capacity(ids.len());
    if ids.is_empty() {
        return Ok(out);
    }
    let mut stmt = conn.prepare_cached(sql).map_err(sql_err)?;
    for &id in ids {
        let mut rows = stmt.query([to_i64(id)?]).map_err(sql_err)?;
        if let Some(row) = rows.next().map_err(sql_err)? {
            out.insert(id, decode(row)?);
        }
    }
    Ok(out)
}

#[derive(Default)]
struct DocumentAction {
    create: Option<DocumentCreate>,
    copy: Option<DocumentCopySource>,
    content: Option<DocumentContent>,
    retire: bool,
}

impl DocumentAction {
    fn has_content_command(&self) -> bool {
        self.create.is_some() || self.content.is_some() || self.copy.is_some()
    }

    fn apply_write(&mut self, id: u64, write: &StorageWrite) -> Result<(), StorageError> {
        match write {
            StorageWrite::DocumentCreate { record, content } => {
                if self.has_content_command() {
                    return Err(StorageError::Failed(format!(
                        "Document {id} has more than one content command"
                    )));
                }
                self.create = Some(record.clone());
                self.content = Some(content.clone());
            }
            StorageWrite::DocumentCopy { record, source } => {
                if self.has_content_command() {
                    return Err(StorageError::Failed(format!(
                        "Document {id} has more than one content command"
                    )));
                }
                self.create = Some(record.clone());
                self.copy = Some(*source);
            }
            StorageWrite::DocumentChange { content, .. } => {
                if self.has_content_command() {
                    return Err(StorageError::Failed(format!(
                        "Document {id} has more than one content command"
                    )));
                }
                self.content = Some(content.clone());
            }
            StorageWrite::DocumentRetire { .. } => {
                if self.retire {
                    return Err(StorageError::Failed(format!("Document {id} is retired more than once")));
                }
                self.retire = true;
            }
            _ => {}
        }
        Ok(())
    }
}

fn prepare_document_actions(writes: &[StorageWrite]) -> Result<BTreeMap<u64, DocumentAction>, StorageError> {
    let mut actions: BTreeMap<u64, DocumentAction> = BTreeMap::new();
    for write in writes {
        let id = match write {
            StorageWrite::DocumentCreate { record, .. } | StorageWrite::DocumentCopy { record, .. } => record.id.0,
            StorageWrite::DocumentChange { id, .. } | StorageWrite::DocumentRetire { id } => id.0,
            _ => continue,
        };
        actions.entry(id).or_default().apply_write(id, write)?;
    }
    Ok(actions)
}

fn fork_source_matches(from: &DocumentCreate, target: &DocumentCreate) -> bool {
    matches!(from.scope, DocumentScope::Conversation { .. })
        && matches!(target.scope, DocumentScope::Conversation { .. })
        && from.kind == target.kind
        && from.key == target.key
        && from.history == target.history
        && from.fork == target.fork
}

struct CommitState {
    record_ids: HashMap<u64, RecordTable>,
    documents: HashMap<u64, DocumentRecord>,
    versions: HashMap<u64, u64>,
    current: HashMap<AddressParts, Option<u64>>,
}

#[derive(Default)]
struct TouchedKeys {
    ids: BTreeSet<u64>,
    doc_ids: BTreeSet<u64>,
    delta_ids: BTreeSet<u64>,
    addresses: HashSet<AddressParts>,
}

impl TouchedKeys {
    fn from_batches(batches: &[Vec<StorageWrite>]) -> Self {
        let mut keys = Self::default();
        for write in batches.iter().flatten() {
            if let Some((id, _)) = write_claim(write) {
                keys.ids.insert(id);
            }
            match write {
                StorageWrite::DocumentCreate { record, .. } | StorageWrite::DocumentCopy { record, .. } => {
                    keys.doc_ids.insert(record.id.0);
                    keys.addresses.insert(AddressParts::from_create(record));
                }
                StorageWrite::DocumentChange { id, content } => {
                    keys.doc_ids.insert(id.0);
                    if matches!(content, DocumentContent::Delta { .. }) {
                        keys.delta_ids.insert(id.0);
                    }
                }
                StorageWrite::DocumentRetire { id } => {
                    keys.doc_ids.insert(id.0);
                }
                _ => {}
            }
        }
        keys
    }
}

impl CommitState {
    fn read(conn: &Connection, schema: &SqliteSchema, batches: &[Vec<StorageWrite>]) -> Result<Self, StorageError> {
        let keys = TouchedKeys::from_batches(batches);
        let t = &schema.tables;
        let record_ids = load_map_by_id(
            conn,
            &format!("SELECT record_type FROM {} WHERE id = ?1", t.record_ids),
            &keys.ids,
            |row| RecordTable::parse(&row.get::<_, String>(0).map_err(sql_err)?),
        )?;
        let documents = load_map_by_id(
            conn,
            &format!("SELECT record FROM {} WHERE id = ?1", t.documents),
            &keys.doc_ids,
            |row| decode_record_json(&row.get::<_, String>(0).map_err(sql_err)?),
        )?;
        let versions = load_map_by_id(
            conn,
            &format!(
                "SELECT version FROM {} WHERE document_id = ?1 ORDER BY seq DESC LIMIT 1",
                t.document_revisions
            ),
            &keys.delta_ids,
            |row| {
                let v = row.get::<_, i64>(0).map_err(sql_err)?;
                u64::try_from(v).map_err(|_| StorageError::Corrupt(format!("negative version {v}")))
            },
        )?;
        let current = load_current_incarnations(conn, &t.documents, &keys.addresses)?;
        Ok(Self {
            record_ids,
            documents,
            versions,
            current,
        })
    }

    fn check_ids(&self, writes: &[StorageWrite]) -> Result<(), StorageError> {
        let mut claimed: HashMap<u64, RecordTable> = HashMap::new();
        for write in writes {
            let Some((id, table)) = write_claim(write) else {
                continue;
            };
            let existing = self.record_ids.get(&id).copied();
            let earlier = claimed.get(&id).copied();
            let immutable = matches!(
                table,
                RecordTable::Conversation | RecordTable::Entry | RecordTable::Document
            );
            if immutable {
                if let Some(ex) = existing {
                    return Err(StorageError::Failed(format!(
                        "ID {id} already belongs to {}",
                        ex.as_str()
                    )));
                }
                if earlier.is_some() {
                    return Err(StorageError::Failed(format!("ID {id} is written more than once")));
                }
            } else {
                if let Some(ex) = existing.filter(|e| *e != table) {
                    return Err(StorageError::Failed(format!(
                        "ID {id} already belongs to {}",
                        ex.as_str()
                    )));
                }
                if earlier.is_some_and(|e| e != table) {
                    return Err(StorageError::Failed(format!("ID {id} is written as two record types")));
                }
            }
            claimed.insert(id, table);
        }
        Ok(())
    }

    fn check_delta_version(&self, id: u64, content: Option<&DocumentContent>) -> Result<(), StorageError> {
        let Some(DocumentContent::Delta { version, .. }) = content else {
            return Ok(());
        };
        let Some(&prev) = self.versions.get(&id) else {
            return Err(StorageError::Failed(format!("Document {id} delta has no base")));
        };
        if prev != *version {
            return Err(StorageError::Failed(format!(
                "Document {id} version transition requires a base"
            )));
        }
        Ok(())
    }

    fn check_documents(&self, actions: &BTreeMap<u64, DocumentAction>) -> Result<(), StorageError> {
        let mut live_counts: HashMap<AddressParts, i64> = HashMap::new();
        for (&id, action) in actions {
            if action.copy.is_some_and(|copy| actions.contains_key(&copy.id.0)) {
                return Err(StorageError::Failed(format!("Document copy {id} was rejected")));
            }
            let existing = self.documents.get(&id);
            validate_doc_existence(id, action, existing)?;
            self.check_delta_version(id, action.content.as_ref())?;
            if action.create.is_none() && !action.retire {
                continue;
            }
            let addr = action
                .create
                .as_ref()
                .map(AddressParts::from_create)
                .or_else(|| existing.map(AddressParts::from_record));
            if let Some(addr) = addr {
                let has_current = self.current.get(&addr).copied().flatten().is_some();
                let live = live_counts.entry(addr).or_insert_with(|| i64::from(has_current));
                *live += i64::from(action.create.is_some() && !action.retire)
                    - i64::from(action.retire && existing.is_some());
            }
        }
        if live_counts.values().any(|&live| live > 1) {
            return Err(StorageError::Failed(
                "Document address already has a current incarnation".to_owned(),
            ));
        }
        Ok(())
    }

    fn apply(&mut self, writes: &[StorageWrite], actions: &BTreeMap<u64, DocumentAction>, seq: Seq) {
        for write in writes {
            if let Some((id, table)) = write_claim(write) {
                self.record_ids.insert(id, table);
            }
        }
        for (&id, action) in actions {
            if let Some(create) = &action.create {
                let record = DocumentRecord {
                    identity: create.clone(),
                    created_at: seq,
                    retired_at: action.retire.then_some(seq),
                };
                if !action.retire {
                    self.current.insert(AddressParts::from_record(&record), Some(id));
                }
                self.documents.insert(id, record);
            } else if action.retire
                && let Some(doc) = self.documents.get_mut(&id)
            {
                doc.retired_at = Some(seq);
                let addr = AddressParts::from_record(doc);
                if self.current.get(&addr).copied().flatten() == Some(id) {
                    self.current.insert(addr, None);
                }
            }
            if let Some(content) = &action.content {
                self.versions.insert(id, content.version());
            }
        }
    }
}

fn load_current_incarnations(
    conn: &Connection,
    table: &str,
    addresses: &HashSet<AddressParts>,
) -> Result<HashMap<AddressParts, Option<u64>>, StorageError> {
    let mut current = HashMap::with_capacity(addresses.len());
    if addresses.is_empty() {
        return Ok(current);
    }
    let sql = format!(
        "SELECT id FROM {table}
         WHERE kind = ?1 AND scope_kind = ?2 AND owner_id = ?3 AND family = ?4 AND key_value = ?5
         AND retired_at IS NULL ORDER BY created_at DESC LIMIT 1"
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(sql_err)?;
    for addr in addresses {
        let found: Option<i64> = stmt
            .query_row(
                params![addr.kind, addr.scope_kind, addr.owner_id, addr.family, addr.key_value],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_err)?;
        let id = found
            .map(|v| u64::try_from(v).map_err(|_| StorageError::Corrupt(format!("negative doc id {v}"))))
            .transpose()?;
        current.insert(addr.clone(), id);
    }
    Ok(current)
}

fn validate_doc_existence(
    id: u64,
    action: &DocumentAction,
    existing: Option<&DocumentRecord>,
) -> Result<(), StorageError> {
    match (&action.create, existing) {
        (None, None) => Err(StorageError::Failed(format!("Unknown document: {id}"))),
        (Some(_), Some(_)) => Err(StorageError::Failed(format!("Document {id} already exists"))),
        (Some(_), None) if action.copy.is_none() && !matches!(action.content, Some(DocumentContent::Base { .. })) => {
            Err(StorageError::Failed(format!("Document {id} is created without a base")))
        }
        (None, Some(doc)) if doc.retired_at.is_some() => Err(StorageError::Failed(format!("Document {id} is retired"))),
        _ => Ok(()),
    }
}

pub fn read_durable_metadata(conn: &Connection, schema: &SqliteSchema) -> Result<(u64, u64), StorageError> {
    let sql = format!(
        "SELECT next_id, next_seq FROM {} WHERE singleton = 1",
        schema.tables.durable_metadata
    );
    let (next_id_str, next_seq_i64): (String, i64) = conn
        .prepare_cached(&sql)
        .map_err(sql_err)?
        .query_row([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|_| StorageError::Corrupt("Durable SQLite metadata is missing".to_owned()))?;
    let next_id = next_id_str
        .parse::<u64>()
        .map_err(|_| StorageError::Corrupt(format!("invalid durable next_id: {next_id_str}")))?;
    let next_seq = u64::try_from(next_seq_i64)
        .map_err(|_| StorageError::Corrupt(format!("invalid durable next_seq: {next_seq_i64}")))?;
    Ok((next_id, next_seq))
}

fn write_durable_metadata(
    conn: &Connection,
    schema: &SqliteSchema,
    next_id: u64,
    next_seq: u64,
) -> Result<(), StorageError> {
    let sql = format!(
        "UPDATE {} SET next_id = ?1, next_seq = ?2 WHERE singleton = 1",
        schema.tables.durable_metadata
    );
    conn.prepare_cached(&sql)
        .map_err(sql_err)?
        .execute(params![next_id.to_string(), to_i64(next_seq)?])
        .map_err(sql_err)?;
    Ok(())
}

fn candidate_next_id(base: u64, writes: &[StorageWrite]) -> u64 {
    writes
        .iter()
        .filter_map(write_claim)
        .fold(base, |acc, (id, _)| acc.max(id.saturating_add(1)))
}

fn check_single_batch(
    conn: &Connection,
    schema: &SqliteSchema,
    state: &CommitState,
    pending: &mut PendingWrites,
    writes: &[StorageWrite],
) -> Result<BTreeMap<u64, DocumentAction>, StorageError> {
    for write in writes {
        validate_write_indexed_strings(write)?;
    }
    let mut actions = prepare_document_actions(writes)?;
    state.check_ids(writes)?;
    state.check_documents(&actions)?;
    if actions.values().any(|a| a.copy.is_some()) {
        pending.flush(conn, schema)?;
        for (&id, action) in actions.iter_mut() {
            let Some(source) = action.copy else {
                continue;
            };
            let Some(create) = &action.create else {
                return Err(StorageError::Failed(format!("Document copy {id} was rejected")));
            };
            let Ok(Some(stored)) = materialize_document_in_tx(conn, schema, source.id, source.at) else {
                return Err(StorageError::Failed(format!("Document copy {id} was rejected")));
            };
            if !fork_source_matches(&stored.record.identity, create) {
                return Err(StorageError::Failed(format!("Document copy {id} was rejected")));
            }
            action.content = Some(DocumentContent::Base {
                version: stored.version,
                value: stored.value,
            });
        }
    }
    Ok(actions)
}

fn stage_accepted_batch(
    pending: &mut PendingWrites,
    state: &CommitState,
    writes: &[StorageWrite],
    actions: &BTreeMap<u64, DocumentAction>,
    seq: Seq,
) -> Result<(), StorageError> {
    for write in writes {
        pending.record_write(write, seq)?;
    }
    for (&id, action) in actions {
        if let Some(record) = state.documents.get(&id) {
            pending.record_document(
                record,
                action.content.as_ref(),
                action.create.is_some() || action.retire,
                action.retire,
                seq,
            )?;
        }
    }
    Ok(())
}

pub struct DurableCommitOutcome {
    pub seqs: Vec<Seq>,
    pub refused: Option<StorageError>,
    pub next_id: u64,
}

struct CommitCursor {
    next_id: u64,
    next_seq: u64,
    seqs: Vec<Seq>,
    refused: Option<StorageError>,
}

/// Commit `batches` inside one `BEGIN IMMEDIATE` transaction, storing the accepted prefix before the
/// first refused batch and returning the assigned sequences plus any refusal error.
pub fn execute_commit_batches(
    conn: &Connection,
    schema: &SqliteSchema,
    current_next_id: u64,
    batches: &[Vec<StorageWrite>],
) -> Result<DurableCommitOutcome, StorageError> {
    let tx = ImmediateTx::begin(conn).map_err(|err| StorageError::Failed(err.to_string()))?;
    let (meta_next_id, next_seq) = read_durable_metadata(tx.conn(), schema)?;
    let mut state = CommitState::read(tx.conn(), schema, batches)?;
    let mut pending = PendingWrites::default();
    let mut cursor = CommitCursor {
        next_id: current_next_id.max(meta_next_id),
        next_seq,
        seqs: Vec::with_capacity(batches.len()),
        refused: None,
    };

    for writes in batches {
        match check_single_batch(tx.conn(), schema, &state, &mut pending, writes) {
            Err(err) => {
                cursor.refused = Some(err);
                break;
            }
            Ok(_actions) if cursor.next_seq > MAX_SAFE_ID => {
                cursor.refused = Some(StorageError::Failed("Commit sequence space is exhausted".to_owned()));
                break;
            }
            Ok(actions) => {
                let seq = Seq(cursor.next_seq);
                cursor.next_seq += 1;
                state.apply(writes, &actions, seq);
                stage_accepted_batch(&mut pending, &state, writes, &actions, seq)?;
                cursor.seqs.push(seq);
                cursor.next_id = candidate_next_id(cursor.next_id, writes);
            }
        }
    }

    pending.flush(tx.conn(), schema)?;
    if !cursor.seqs.is_empty() {
        write_durable_metadata(tx.conn(), schema, cursor.next_id, cursor.next_seq)?;
    }
    tx.commit().map_err(|err| StorageError::Failed(err.to_string()))?;
    Ok(DurableCommitOutcome {
        seqs: cursor.seqs,
        refused: cursor.refused,
        next_id: cursor.next_id,
    })
}

/// Execute an uncommitted write transaction and abort the process mid-commit for crash-recovery testing.
pub fn abort_mid_commit_for_recovery_test(
    conn: &Connection,
    schema: &SqliteSchema,
    writes: &[StorageWrite],
) -> Result<(), StorageError> {
    let tx = ImmediateTx::begin(conn).map_err(|err| StorageError::Failed(err.to_string()))?;
    let (meta_next_id, next_seq) = read_durable_metadata(tx.conn(), schema)?;
    let batch = vec![writes.to_vec()];
    let mut state = CommitState::read(tx.conn(), schema, &batch)?;
    let mut pending = PendingWrites::default();
    let actions = check_single_batch(tx.conn(), schema, &state, &mut pending, writes)?;
    let seq = Seq(next_seq);
    state.apply(writes, &actions, seq);
    stage_accepted_batch(&mut pending, &state, writes, &actions, seq)?;
    pending.flush(tx.conn(), schema)?;
    write_durable_metadata(tx.conn(), schema, candidate_next_id(meta_next_id, writes), next_seq + 1)?;
    std::process::abort();
}

#![forbid(unsafe_code)]

//! Acceptance CLI for Ultron Roam Durable SQLite WAL crash-recovery, integrity checks, and benchmarks.

use chord_delta::{Op, Seg};
use durable::{
    ConversationId, ConversationParent, ConversationQuery, ConversationRecord, EntryId, EntryQuery, EntryRecord,
    ROOT_CONVERSATION_ID, ScanOrder, Storage, StorageWrite,
};
use roam_data::sqlite::{SqliteDurability, SqliteOpenOptions, snapshot_path_read_only};
use roam_data::{
    ChordSqliteStore, ChordStoreError, ColumnDefault, ColumnSpec, DataStep, DocumentAddress, DocumentHistory,
    DocumentSpec, IndexSpec, MigrationHook, RowRecord, RowValue, SqliteDurableStore, StoreTableSchema, TableEdit,
    TableEvolution, TableMigration, schema_fingerprint,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

fn fnv1a_hex(data: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &byte in data {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn make_entry(id: u64, conversation_id: ConversationId, payload: Value) -> EntryRecord {
    EntryRecord {
        id: EntryId(id),
        conversation_id,
        kind: "cli.entry".to_owned(),
        model: None,
        data: Some(payload),
        head: None,
        edits: None,
        by_task_id: None,
    }
}

fn ensure_root(store: &mut SqliteDurableStore) -> Result<(), String> {
    if store
        .conversation(ROOT_CONVERSATION_ID)
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Ok(());
    }
    store
        .commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn list_conversation_ids(store: &SqliteDurableStore) -> Result<Vec<ConversationId>, String> {
    let mut ids = Vec::new();
    let mut cursor = None;
    loop {
        let page = store
            .scan_conversations(&ConversationQuery::default(), 256, cursor.as_ref())
            .map_err(|e| e.to_string())?;
        ids.extend(page.items.into_iter().map(|c| c.id));
        match page.next {
            Some(next) => cursor = Some(next),
            None => return Ok(ids),
        }
    }
}

fn append_conversation_digest(
    store: &SqliteDurableStore,
    conv_id: ConversationId,
    transcript: &mut Vec<u8>,
) -> Result<usize, String> {
    let mut owned = 0usize;
    let mut cursor = None;
    loop {
        let page = store
            .scan_entries(
                &EntryQuery {
                    conversation_id: conv_id,
                    min_entry_id: None,
                    max_entry_id: None,
                    order: Some(ScanOrder::Ascending),
                },
                512,
                cursor.as_ref(),
            )
            .map_err(|e| e.to_string())?;
        for entry in page.items {
            owned += usize::from(entry.conversation_id == conv_id);
            let line =
                serde_json::to_string(&(conv_id.0, entry.id.0, &entry.kind, &entry.data)).map_err(|e| e.to_string())?;
            transcript.extend_from_slice(line.as_bytes());
            transcript.push(b'\n');
        }
        match page.next {
            Some(next) => cursor = Some(next),
            None => return Ok(owned),
        }
    }
}

fn replay_summary(store: &SqliteDurableStore) -> Result<(usize, usize, String), String> {
    let conv_ids = list_conversation_ids(store)?;
    let mut transcript = Vec::new();
    let mut total_entries = 0usize;
    for &conv_id in &conv_ids {
        total_entries += append_conversation_digest(store, conv_id, &mut transcript)?;
    }
    Ok((conv_ids.len(), total_entries, fnv1a_hex(&transcript)))
}

fn commit_fork(store: &mut SqliteDurableStore, at: EntryId) -> Result<(), String> {
    let fork_id = ConversationId(store.mint_id().map_err(|e| e.to_string())?);
    let fork_entry_id = store.mint_id().map_err(|e| e.to_string())?;
    store
        .commit(vec![
            StorageWrite::Conversation {
                value: ConversationRecord {
                    id: fork_id,
                    parent: Some(ConversationParent {
                        conversation_id: ROOT_CONVERSATION_ID,
                        at,
                    }),
                    owner: None,
                },
            },
            StorageWrite::Entry {
                value: make_entry(fork_entry_id, fork_id, json!({ "branch": "fork" })),
            },
        ])
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn cmd_commit_history(db_path: &Path, count: usize) -> Result<Value, String> {
    let mut store = SqliteDurableStore::open(db_path, SqliteOpenOptions::full()).map_err(|e| e.to_string())?;
    ensure_root(&mut store)?;
    let mut fork_at = None;
    for idx in 0..count {
        let id = store.mint_id().map_err(|e| e.to_string())?;
        let entry = make_entry(id, ROOT_CONVERSATION_ID, json!({ "seq": idx, "branch": "root" }));
        store
            .commit(vec![StorageWrite::Entry { value: entry }])
            .map_err(|e| e.to_string())?;
        if idx == count / 2 {
            fork_at = Some(EntryId(id));
        }
    }
    if let Some(at) = fork_at {
        commit_fork(&mut store, at)?;
    }
    let (conversations, entries, digest) = replay_summary(&store)?;
    store.close().map_err(|e| e.to_string())?;
    Ok(json!({ "conversations": conversations, "entries": entries, "digest": digest }))
}

fn cmd_crash_mid_commit(db_path: &Path) -> Result<Value, String> {
    let mut store = SqliteDurableStore::open(db_path, SqliteOpenOptions::full()).map_err(|e| e.to_string())?;
    let poison_id = store.mint_id().map_err(|e| e.to_string())?;
    let writes = vec![StorageWrite::Entry {
        value: make_entry(poison_id, ROOT_CONVERSATION_ID, json!({ "poison": true })),
    }];
    store.abort_mid_commit(&writes).map_err(|e| e.to_string())?;
    Ok(json!({ "unexpected": true }))
}

fn cmd_verify_integrity(db_path: &Path) -> Result<Value, String> {
    let mut store = SqliteDurableStore::open(db_path, SqliteOpenOptions::normal()).map_err(|e| e.to_string())?;
    let integrity = store.integrity_check().map_err(|e| e.to_string())?;
    let (conversations, entries, digest) = replay_summary(&store)?;
    store.close().map_err(|e| e.to_string())?;
    Ok(json!({ "integrity": integrity, "conversations": conversations, "entries": entries, "digest": digest }))
}

fn seed_entries(db_path: &Path, seed_count: usize) -> Result<f64, String> {
    let started = Instant::now();
    let mut store = SqliteDurableStore::open(db_path, SqliteOpenOptions::normal()).map_err(|e| e.to_string())?;
    ensure_root(&mut store)?;
    let body = "x".repeat(256);
    let mut done = 0usize;
    while done < seed_count {
        let take = 1_000usize.min(seed_count - done);
        let mut writes = Vec::with_capacity(take);
        for offset in 0..take {
            let id = store.mint_id().map_err(|e| e.to_string())?;
            writes.push(StorageWrite::Entry {
                value: make_entry(
                    id,
                    ROOT_CONVERSATION_ID,
                    json!({ "seed": done + offset, "body": &body }),
                ),
            });
        }
        store.commit(writes).map_err(|e| e.to_string())?;
        done += take;
    }
    store.close().map_err(|e| e.to_string())?;
    Ok(started.elapsed().as_secs_f64() * 1000.0)
}

fn measure_fsync_commits(db_path: &Path, measure_count: usize) -> Result<Vec<f64>, String> {
    let mut store = SqliteDurableStore::open(db_path, SqliteOpenOptions::full()).map_err(|e| e.to_string())?;
    let blob = "A".repeat(4096);
    let mut samples = Vec::with_capacity(measure_count);
    for idx in 0..measure_count {
        let id = store.mint_id().map_err(|e| e.to_string())?;
        let writes = vec![StorageWrite::Entry {
            value: make_entry(id, ROOT_CONVERSATION_ID, json!({ "idx": idx, "blob": &blob })),
        }];
        let t0 = Instant::now();
        store.commit(writes).map_err(|e| e.to_string())?;
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    store.close().map_err(|e| e.to_string())?;
    samples.sort_by(f64::total_cmp);
    Ok(samples)
}

fn percentile_ms(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 * p).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

fn cmd_bench_100k(db_path: &Path, seed_count: usize, measure_count: usize) -> Result<Value, String> {
    let seed_ms = seed_entries(db_path, seed_count)?;
    let samples = measure_fsync_commits(db_path, measure_count)?;
    Ok(json!({
        "seed_entries": seed_count,
        "seed_ms": seed_ms,
        "measured_commits": measure_count,
        "payload_bytes": 4096,
        "synchronous": "FULL",
        "p50_ms": percentile_ms(&samples, 0.50),
        "p95_ms": percentile_ms(&samples, 0.95),
        "p99_ms": percentile_ms(&samples, 0.99),
        "max_ms": samples.last().copied().unwrap_or(0.0),
    }))
}

fn parse_usize_arg(args: &[String], idx: usize, default: usize) -> Result<usize, String> {
    args.get(idx)
        .map(|s| s.parse::<usize>().map_err(|e| e.to_string()))
        .transpose()
        .map(|opt| opt.unwrap_or(default))
}

fn base_v1_cols() -> Vec<ColumnSpec> {
    vec![
        ColumnSpec::int("id"),
        ColumnSpec::str("label"),
        ColumnSpec::int("score"),
    ]
}

fn tier_col() -> ColumnSpec {
    ColumnSpec::str("tier").with_default(ColumnDefault::Str(String::new()))
}

fn summary_col() -> ColumnSpec {
    ColumnSpec::str("summary").with_default(ColumnDefault::Str(String::new()))
}

fn cli_table_v1() -> Result<StoreTableSchema, String> {
    StoreTableSchema::define(
        "cli",
        "items",
        1,
        base_v1_cols(),
        vec!["id".to_owned()],
        vec![IndexSpec::new("by_label", vec!["label".to_owned()])],
    )
    .map_err(|e| e.to_string())
}

fn patch_v2_row(row: &RowRecord) -> Result<RowRecord, ChordStoreError> {
    let score = match row.get("score") {
        Some(RowValue::Int(n)) => *n,
        _ => 0,
    };
    let mut out = RowRecord::new();
    out.insert(
        "tier".to_owned(),
        RowValue::str(if score >= 50 { "high" } else { "low" }),
    );
    Ok(out)
}

fn patch_v3_row(row: &RowRecord) -> Result<RowRecord, ChordStoreError> {
    let tier = match row.get("tier") {
        Some(RowValue::Str(s)) => s.as_str(),
        _ => "",
    };
    let label = match row.get("label") {
        Some(RowValue::Str(s)) => s.as_str(),
        _ => "",
    };
    let mut out = RowRecord::new();
    out.insert("summary".to_owned(), RowValue::str(format!("{tier}:{label}")));
    Ok(out)
}

fn cli_table_v2(v1: StoreTableSchema) -> Result<StoreTableSchema, String> {
    let mut cols = base_v1_cols();
    cols.push(tier_col());
    let inter = StoreTableSchema::define(
        "cli",
        "items",
        2,
        cols.clone(),
        vec!["id".to_owned()],
        vec![IndexSpec::new("by_label", vec!["label".to_owned()])],
    )
    .map_err(|e| e.to_string())?;

    let evolution = TableEvolution {
        previous: v1,
        migration: TableMigration {
            before: vec![TableEdit::AddColumn {
                spec: tier_col(),
                default: Some(ColumnDefault::Str(String::new())),
            }],
            step: Some(DataStep::Rows {
                intermediate_schema: inter,
                patch: Arc::new(patch_v2_row),
            }),
            after: vec![TableEdit::CreateIndex(IndexSpec::new(
                "by_tier",
                vec!["tier".to_owned()],
            ))],
        },
    };
    StoreTableSchema::with_evolution(
        "cli",
        "items",
        2,
        cols,
        vec!["id".to_owned()],
        vec![
            IndexSpec::new("by_label", vec!["label".to_owned()]),
            IndexSpec::new("by_tier", vec!["tier".to_owned()]),
        ],
        evolution,
    )
    .map_err(|e| e.to_string())
}

fn cli_table_v3() -> Result<StoreTableSchema, String> {
    let v2 = cli_table_v2(cli_table_v1()?)?;
    let mut cols = base_v1_cols();
    cols.push(tier_col());
    cols.push(summary_col());
    let inter = StoreTableSchema::define(
        "cli",
        "items",
        3,
        cols.clone(),
        vec!["id".to_owned()],
        vec![
            IndexSpec::new("by_label", vec!["label".to_owned()]),
            IndexSpec::new("by_tier", vec!["tier".to_owned()]),
        ],
    )
    .map_err(|e| e.to_string())?;

    let evolution = TableEvolution {
        previous: v2,
        migration: TableMigration {
            before: vec![TableEdit::AddColumn {
                spec: summary_col(),
                default: Some(ColumnDefault::Str(String::new())),
            }],
            step: Some(DataStep::Rows {
                intermediate_schema: inter,
                patch: Arc::new(patch_v3_row),
            }),
            after: vec![TableEdit::CreateIndex(IndexSpec::new(
                "by_score",
                vec!["score".to_owned()],
            ))],
        },
    };
    StoreTableSchema::with_evolution(
        "cli",
        "items",
        3,
        cols,
        vec!["id".to_owned()],
        vec![
            IndexSpec::new("by_label", vec!["label".to_owned()]),
            IndexSpec::new("by_tier", vec!["tier".to_owned()]),
            IndexSpec::new("by_score", vec!["score".to_owned()]),
        ],
        evolution,
    )
    .map_err(|e| e.to_string())
}

fn cli_doc_address() -> DocumentAddress {
    DocumentAddress::new("cli", "state", "config", "main")
}

fn cli_doc_spec() -> DocumentSpec {
    let fp = schema_fingerprint(&json!({ "kind": "object", "fields": { "step": "int", "tag": "str" } }));
    DocumentSpec::new(1, fp, DocumentHistory::Rewindable)
}

fn make_v1_rows(count: usize) -> Vec<RowRecord> {
    (0..count)
        .map(|idx| {
            let mut row = RowRecord::new();
            row.insert("id".to_owned(), RowValue::int(idx as i64));
            row.insert("label".to_owned(), RowValue::str(format!("item-{idx:05}")));
            row.insert("score".to_owned(), RowValue::int((idx % 100) as i64));
            row
        })
        .collect()
}

fn digest_rows(rows: &[RowRecord]) -> Result<String, String> {
    let mut buf = Vec::new();
    for row in rows {
        let line = serde_json::to_string(row).map_err(|e| e.to_string())?;
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\n');
    }
    Ok(fnv1a_hex(&buf))
}

fn seed_v1_store(db_path: &Path, v1: &StoreTableSchema, rows: &[RowRecord]) -> Result<ChordSqliteStore, String> {
    let store = ChordSqliteStore::open(db_path, SqliteOpenOptions::normal()).map_err(|e| e.to_string())?;
    store
        .prepare_tables(std::slice::from_ref(v1))
        .map_err(|e| e.to_string())?;
    for chunk in rows.chunks(5_000) {
        store.insert_rows_batch(v1, chunk).map_err(|e| e.to_string())?;
    }
    Ok(store)
}

fn cmd_chord_seed(db_path: &Path, row_count: usize) -> Result<Value, String> {
    let v1 = cli_table_v1()?;
    let rows = make_v1_rows(row_count);
    let mut store = seed_v1_store(db_path, &v1, &rows)?;
    let addr = cli_doc_address();
    let spec = cli_doc_spec();

    let inc1 = store
        .create_document(&addr, &spec, &json!({ "step": 1, "tag": "alpha" }), None)
        .map_err(|e| e.to_string())?;
    let (seq_d1, inc1_r2) = store
        .change_document(
            inc1.id,
            inc1.revision,
            &spec,
            &[Op::Set(vec![Seg::Key("step".to_owned())], json!(2))],
            &json!({ "step": 2, "tag": "alpha" }),
            false,
        )
        .map_err(|e| e.to_string())?;
    let retire_seq = store
        .retire_document(inc1_r2.id, inc1_r2.revision)
        .map_err(|e| e.to_string())?;
    let inc2 = store
        .create_document(&addr, &spec, &json!({ "step": 10, "tag": "beta" }), None)
        .map_err(|e| e.to_string())?;
    store.close().map_err(|e| e.to_string())?;

    Ok(json!({
        "table": v1.sql_name,
        "version": v1.version,
        "fingerprint": v1.fingerprint,
        "rows": row_count,
        "digest": digest_rows(&rows)?,
        "doc_incarnation_1_id": inc1.id,
        "doc_incarnation_1_seq": seq_d1,
        "doc_retire_seq": retire_seq,
        "doc_incarnation_2_id": inc2.id,
    }))
}

struct AbortAfterFirstChunk;

impl MigrationHook for AbortAfterFirstChunk {
    fn on_chunk_committed(
        &self,
        _table: &str,
        _version: u32,
        chunk_index: usize,
        _rows_in_chunk: usize,
    ) -> Result<(), ChordStoreError> {
        if chunk_index >= 1 {
            std::process::abort();
        }
        Ok(())
    }
}

fn cmd_chord_migrate_crash(db_path: &Path) -> Result<Value, String> {
    let store = ChordSqliteStore::open(db_path, SqliteOpenOptions::full()).map_err(|e| e.to_string())?;
    let v3 = cli_table_v3()?;
    store
        .prepare_tables_with_hook(std::slice::from_ref(&v3), &AbortAfterFirstChunk)
        .map_err(|e| e.to_string())?;
    Ok(json!({ "unexpected_completion": true }))
}

fn verify_v3_rows(rows: &[RowRecord]) -> Result<(), String> {
    for (idx, row) in rows.iter().enumerate() {
        let tier = if (idx % 100) >= 50 { "high" } else { "low" };
        let expected = format!("{tier}:item-{idx:05}");
        if row.get("summary") != Some(&RowValue::str(expected.clone())) {
            return Err(format!(
                "row {idx} summary mismatch: got {:?}, want {expected}",
                row.get("summary")
            ));
        }
    }
    Ok(())
}

fn verify_cli_doc_lineage(store: &ChordSqliteStore) -> Result<(usize, Value, Value), String> {
    let addr = cli_doc_address();
    let spec = cli_doc_spec();
    let live = store
        .load_document(&addr, &spec)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "missing live document incarnation 2".to_owned())?;
    let incarnations = store.list_document_incarnations(&addr).map_err(|e| e.to_string())?;
    let hist_seq = incarnations
        .first()
        .and_then(|r| r.retired_at.map(|ret| ret - 1))
        .ok_or_else(|| "missing historical incarnation 1".to_owned())?;
    let historical = store
        .load_document_at_seq(&addr, &spec, hist_seq)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "missing historical document state at seq".to_owned())?;
    Ok((incarnations.len(), live.value, historical.value))
}

fn cmd_chord_reopen_verify(db_path: &Path) -> Result<Value, String> {
    let mut store = ChordSqliteStore::open(db_path, SqliteOpenOptions::full()).map_err(|e| e.to_string())?;
    let integrity = store.integrity_check().map_err(|e| e.to_string())?;
    if integrity != vec!["ok".to_owned()] {
        return Err(format!("integrity_check failed: {integrity:?}"));
    }

    let v3 = cli_table_v3()?;
    let before = store
        .recorded_table(&v3.sql_name)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "missing cli:items in chord_tables".to_owned())?;
    store
        .prepare_tables(std::slice::from_ref(&v3))
        .map_err(|e| e.to_string())?;
    let after = store
        .recorded_table(&v3.sql_name)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "missing cli:items after resume".to_owned())?;
    if after.version != 3 || after.fingerprint != v3.fingerprint {
        return Err(format!("unexpected post-resume catalog record: {after:?}"));
    }

    let rows = store
        .scan_rows_key_ordered(&v3, None, None)
        .map_err(|e| e.to_string())?;
    verify_v3_rows(&rows)?;
    let (doc_count, live_doc, hist_doc) = verify_cli_doc_lineage(&store)?;
    store.close().map_err(|e| e.to_string())?;

    Ok(json!({
        "integrity": integrity,
        "pre_resume_version": before.version,
        "pre_resume_state": before.state,
        "post_resume_version": after.version,
        "post_resume_state": after.state,
        "fingerprint": after.fingerprint,
        "rows": rows.len(),
        "digest": digest_rows(&rows)?,
        "doc_incarnations": doc_count,
        "doc_live_value": live_doc,
        "doc_historical_value": hist_doc,
    }))
}

fn remove_sqlite_files(db_path: &Path) -> Result<(), String> {
    let wal = PathBuf::from(format!("{}-wal", db_path.display()));
    let shm = PathBuf::from(format!("{}-shm", db_path.display()));
    for path in [db_path, wal.as_path(), shm.as_path()] {
        if let Err(err) = std::fs::remove_file(path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("failed to remove {}: {err}", path.display()));
        }
    }
    Ok(())
}

struct BenchConfig {
    durability: SqliteDurability,
    chunk_size: usize,
    row_count: usize,
    runs: usize,
}

impl BenchConfig {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut cfg = Self {
            durability: SqliteDurability::Full,
            chunk_size: roam_core::ports::CHORD_MIGRATION_CHUNK_SIZE,
            row_count: 50_000,
            runs: 5,
        };
        let mut idx = 3usize;
        while let Some(flag) = args.get(idx).map(String::as_str) {
            let val = args.get(idx + 1).ok_or_else(|| format!("missing value after {flag}"))?;
            match flag {
                "--sync" => cfg.durability = parse_sync_mode(val)?,
                "--chunk-size" => cfg.chunk_size = val.parse::<usize>().map_err(|e| e.to_string())?,
                "--rows" => cfg.row_count = val.parse::<usize>().map_err(|e| e.to_string())?,
                "--runs" => cfg.runs = val.parse::<usize>().map_err(|e| e.to_string())?.max(1),
                other => return Err(format!("unknown bench flag: {other}")),
            }
            idx += 2;
        }
        Ok(cfg)
    }
}

fn parse_sync_mode(mode: &str) -> Result<SqliteDurability, String> {
    match mode.to_ascii_lowercase().as_str() {
        "full" => Ok(SqliteDurability::Full),
        "normal" => Ok(SqliteDurability::Normal),
        other => Err(format!("invalid --sync mode: {other}")),
    }
}

fn cmd_chord_bench_50k(db_path: &Path, args: &[String]) -> Result<Value, String> {
    let cfg = BenchConfig::parse(args)?;
    let v1 = cli_table_v1()?;
    let v3 = cli_table_v3()?;
    let seed_rows = make_v1_rows(cfg.row_count);
    let mut samples = Vec::with_capacity(cfg.runs);

    for _ in 0..cfg.runs {
        remove_sqlite_files(db_path)?;
        seed_v1_store(db_path, &v1, &seed_rows)?
            .close()
            .map_err(|e| e.to_string())?;

        let mut store = ChordSqliteStore::open(db_path, SqliteOpenOptions::default().with_durability(cfg.durability))
            .map_err(|e| e.to_string())?;
        store.set_migration_chunk_size(cfg.chunk_size);
        let t0 = Instant::now();
        store
            .prepare_tables(std::slice::from_ref(&v3))
            .map_err(|e| e.to_string())?;
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        store.close().map_err(|e| e.to_string())?;
    }

    let mut sorted = samples.clone();
    sorted.sort_by(f64::total_cmp);
    let sync_str = match cfg.durability {
        SqliteDurability::Full => "FULL",
        SqliteDurability::Normal => "NORMAL",
    };
    Ok(json!({
        "rows": cfg.row_count,
        "versions_migrated": 2,
        "synchronous": sync_str,
        "chunk_size": cfg.chunk_size,
        "runs": cfg.runs,
        "samples_ms": samples,
        "p50_ms": percentile_ms(&sorted, 0.50),
        "p95_ms": percentile_ms(&sorted, 0.95),
        "p99_ms": percentile_ms(&sorted, 0.99),
        "max_ms": sorted.last().copied().unwrap_or(0.0),
    }))
}

fn run_cli(args: &[String]) -> Result<Value, String> {
    let Some(cmd) = args.get(1).map(String::as_str) else {
        return Err(
            "usage: roam-durable-cli <commit-history|crash-mid-commit|verify-integrity|snapshot|bench-100k|chord-seed|chord-migrate-crash|chord-reopen-verify|chord-bench-50k|chord-serve|chord-bench> ..."
                .to_owned(),
        );
    };
    if cmd == "chord-serve" {
        let port = parse_usize_arg(args, 2, 0)? as u16;
        let retention = parse_usize_arg(args, 3, 4)?;
        let window = parse_usize_arg(args, 4, 1)?;
        let compress = args.get(5).map(String::as_str) != Some("no-compress");
        return roam_data::sync::serve_chord_demo(port, retention, window, compress);
    }
    if cmd == "chord-bench" {
        return roam_data::sync::bench_chord_fanout(roam_data::sync::BenchFanoutConfig {
            subscribers: parse_usize_arg(args, 2, 100)?,
            writes: parse_usize_arg(args, 3, 60)?,
            hz: parse_usize_arg(args, 4, 20)? as u64,
            payload_bytes: parse_usize_arg(args, 5, 1024)?,
        });
    }
    if cmd == "ephemeral-bench" {
        return roam_data::sync::bench_chord_ephemeral(roam_data::sync::BenchEphemeralConfig {
            links: parse_usize_arg(args, 2, 20)?,
            presence_updates: parse_usize_arg(args, 3, 1_000)?,
            attachment_bytes: parse_usize_arg(args, 4, 10 * 1024 * 1024)?,
            chunk_bytes: parse_usize_arg(args, 5, 256 * 1024)?,
        });
    }
    if cmd == "access-bench" {
        return roam_data::things::run_access_bench(roam_data::things::AccessBenchConfig {
            depth: parse_usize_arg(args, 2, 12)?,
            groups: parse_usize_arg(args, 3, 100)?,
            things: parse_usize_arg(args, 4, 10_000)?,
            iterations: parse_usize_arg(args, 5, 30)?,
        });
    }
    if cmd == "control-bench" {
        return roam_data::things::run_control_bench(roam_data::things::ControlBenchConfig {
            things: parse_usize_arg(args, 2, 2_000)?,
            requests: parse_usize_arg(args, 3, 100)?,
            pulses: parse_usize_arg(args, 4, 100)?,
            iterations: parse_usize_arg(args, 5, 30)?,
        });
    }
    if cmd == "text-bench" {
        let report = roam_data::things::run_text_bench(roam_data::things::TextBenchConfig {
            rounds: parse_usize_arg(args, 2, 50)?,
            ops_per_client_per_round: parse_usize_arg(args, 3, 10)?,
            anchors: parse_usize_arg(args, 4, 200)?,
            iterations: parse_usize_arg(args, 5, 15)?,
            cap_ms: Some(20.0),
        })?;
        return serde_json::to_value(report).map_err(|err| err.to_string());
    }
    let db_path = PathBuf::from(args.get(2).ok_or_else(|| "missing <db-path> argument".to_owned())?);
    match cmd {
        "commit-history" => cmd_commit_history(&db_path, parse_usize_arg(args, 3, 20)?),
        "crash-mid-commit" => cmd_crash_mid_commit(&db_path),
        "verify-integrity" => cmd_verify_integrity(&db_path),
        "snapshot" => {
            let dst = PathBuf::from(args.get(3).ok_or_else(|| "missing <dest-path> argument".to_owned())?);
            snapshot_path_read_only(&db_path, &dst, 5_000).map_err(|e| e.to_string())?;
            Ok(json!({ "snapshot": dst.display().to_string() }))
        }
        "bench-100k" => cmd_bench_100k(
            &db_path,
            parse_usize_arg(args, 3, 100_000)?,
            parse_usize_arg(args, 4, 200)?,
        ),
        "chord-seed" => cmd_chord_seed(&db_path, parse_usize_arg(args, 3, 350)?),
        "chord-migrate-crash" => cmd_chord_migrate_crash(&db_path),
        "chord-reopen-verify" => cmd_chord_reopen_verify(&db_path),
        "chord-bench-50k" => cmd_chord_bench_50k(&db_path, args),
        other => Err(format!("unknown subcommand: {other}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match run_cli(&args) {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

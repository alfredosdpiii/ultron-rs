use super::{AbortAtChunkHook, chord_tempdir, make_item_row, sample_v1, sample_v2, sample_v3};
use chord_delta::{Op, Seg};
use roam_data::{
    ChordSqliteStore, ChordStoreError, DocumentAddress, DocumentHistory, DocumentSpec, RowRecord, RowValue,
    SqliteOpenOptions, StoreTableSchema, TableState, schema_fingerprint,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

#[derive(Clone)]
struct DocModel {
    id: i64,
    revision: i64,
    value: Value,
    snapshots: Vec<(i64, Value)>,
}

struct FuzzState {
    schema_ver: u32,
    rows: BTreeMap<i64, RowRecord>,
    docs: BTreeMap<String, Option<DocModel>>,
    retired_snapshots: Vec<(String, i64, Value)>,
}

impl FuzzState {
    fn new() -> Self {
        Self {
            schema_ver: 1,
            rows: BTreeMap::new(),
            docs: BTreeMap::new(),
            retired_snapshots: Vec::new(),
        }
    }
}

pub fn run_chord_stateful_property_fuzzer() {
    const SEEDS: u64 = 60;
    const OPS_PER_SEED: usize = 250;
    let mut total_ops = 0usize;

    for seed in 0..SEEDS {
        let mut rng = SplitMix64(0xC40D_0000_0000_0001 ^ (seed.wrapping_mul(0x517C_C1B7_2722_0A95)));
        let dir = chord_tempdir();
        let db_path = dir.path().join("fuzz.sqlite");

        let v1 = sample_v1();
        let v2 = sample_v2(v1.clone());
        let v3 = sample_v3();
        let doc_spec = DocumentSpec::new(
            1,
            schema_fingerprint(&json!({ "kind": "fuzz_doc" })),
            DocumentHistory::Rewindable,
        )
        .with_checkpoint_every(3);

        let mut store = ChordSqliteStore::open(&db_path, SqliteOpenOptions::normal()).expect("open fuzz");
        store.set_migration_chunk_size(5);
        store.prepare_tables(std::slice::from_ref(&v1)).expect("prep v1");
        let mut model = FuzzState::new();

        for step in 0..OPS_PER_SEED {
            total_ops += 1;
            let active = match model.schema_ver {
                1 => &v1,
                2 => &v2,
                _ => &v3,
            };
            match rng.range(10) {
                0..=2 => step_insert_or_upsert(&store, active, &mut model, &mut rng),
                3 => step_update_row(&store, active, &mut model, &mut rng),
                4 => step_delete_row(&store, active, &mut model, &mut rng),
                5 if model.schema_ver < 3 && step >= 40 => {
                    let target = if model.schema_ver == 1 { &v2 } else { &v3 };
                    step_migrate_interrupt_resume(&mut store, &db_path, target, &mut model, &mut rng, seed, step);
                }
                6..=8 => step_document_op(&store, &doc_spec, &mut model, &mut rng, seed, step),
                _ => step_reopen_and_verify(&mut store, &db_path, active, &doc_spec, &model, seed, step),
            }
        }
        store.close().expect("final close");
    }
    assert_eq!(total_ops, (SEEDS as usize) * OPS_PER_SEED);
}

fn step_insert_or_upsert(
    store: &ChordSqliteStore,
    schema: &StoreTableSchema,
    model: &mut FuzzState,
    rng: &mut SplitMix64,
) {
    let id = rng.range(30) as i64;
    let label = format!("lbl-{}", rng.range(25));
    let score = rng.range(100) as i64;
    let active = rng.range(2) == 1;
    let row = build_row_for_ver(model.schema_ver, id, &label, score, active);

    let label_conflict = model
        .rows
        .iter()
        .any(|(&other_id, r)| other_id != id && r.get("label") == Some(&RowValue::str(label.clone())));
    let pk_exists = model.rows.contains_key(&id);
    let is_upsert = rng.range(2) == 1;

    let res = if is_upsert {
        store.upsert_row(schema, &row)
    } else {
        store.insert_row(schema, &row)
    };
    if !is_upsert && pk_exists {
        assert!(matches!(res, Err(ChordStoreError::PrimaryKeyViolation(_))));
    } else if label_conflict {
        assert!(matches!(res, Err(ChordStoreError::UniqueViolation(_))));
    } else {
        res.expect("row write must succeed");
        model.rows.insert(id, row);
    }
}

fn step_update_row(store: &ChordSqliteStore, schema: &StoreTableSchema, model: &mut FuzzState, rng: &mut SplitMix64) {
    let id = rng.range(30) as i64;
    let new_score = rng.range(100) as i64;
    let mut patch = RowRecord::new();
    patch.insert("score".to_owned(), RowValue::int(new_score));
    if model.schema_ver >= 2 {
        let tier = if new_score >= 50 { "gold" } else { "silver" };
        patch.insert("tier".to_owned(), RowValue::str(tier));
        if model.schema_ver >= 3 {
            let label = model.rows.get(&id).and_then(|r| match r.get("label") {
                Some(RowValue::Str(s)) => Some(s.as_str()),
                _ => None,
            });
            if let Some(lbl) = label {
                patch.insert("tag".to_owned(), RowValue::str(format!("{tier}:{lbl}")));
            }
        }
    }
    let updated = store
        .update_row(schema, &[RowValue::int(id)], &patch)
        .expect("update_row");
    if let Some(existing) = model.rows.get_mut(&id) {
        assert!(updated);
        for (k, v) in patch {
            existing.insert(k, v);
        }
    } else {
        assert!(!updated);
    }
}

fn step_delete_row(store: &ChordSqliteStore, schema: &StoreTableSchema, model: &mut FuzzState, rng: &mut SplitMix64) {
    let id = rng.range(30) as i64;
    let deleted = store.delete_row(schema, &[RowValue::int(id)]).expect("delete");
    assert_eq!(deleted, model.rows.remove(&id).is_some());
}

fn step_migrate_interrupt_resume(
    store: &mut ChordSqliteStore,
    db_path: &Path,
    target: &StoreTableSchema,
    model: &mut FuzzState,
    rng: &mut SplitMix64,
    seed: u64,
    step: usize,
) {
    let next_ver = target.version;
    let hook = AbortAtChunkHook {
        target_version: Some(next_ver),
        abort_chunk: 1 + rng.range(3),
    };
    let res = store.prepare_tables_with_hook(std::slice::from_ref(target), &hook);
    if let Err(ChordStoreError::MigrationAborted(_)) = res {
        let mid = store.recorded_table(&target.sql_name).expect("rec").expect("exists");
        assert_eq!(mid.version, next_ver);
        assert!(matches!(mid.state, TableState::Migrating | TableState::Ready));
        store.close().expect("close before resume");
        *store = ChordSqliteStore::open(db_path, SqliteOpenOptions::normal()).expect("reopen");
        store.set_migration_chunk_size(5);
        store.prepare_tables(std::slice::from_ref(target)).expect("resume");
    } else {
        res.expect("migration completed cleanly");
    }

    for row in model.rows.values_mut() {
        apply_model_migration(row, next_ver);
    }
    model.schema_ver = next_ver;

    let actual = store
        .scan_rows_key_ordered(target, None, None)
        .expect("scan after migrate");
    let expected: Vec<RowRecord> = model.rows.values().cloned().collect();
    assert_eq!(actual, expected, "seed {seed} step {step}: migration state mismatch");
}

fn apply_model_migration(row: &mut RowRecord, next_ver: u32) {
    if next_ver == 2 {
        let score = match row.get("score") {
            Some(RowValue::Int(n)) => *n,
            _ => 0,
        };
        row.insert(
            "tier".to_owned(),
            RowValue::str(if score >= 50 { "gold" } else { "silver" }),
        );
    } else if next_ver == 3 {
        let tier = match row.get("tier") {
            Some(RowValue::Str(s)) => s.clone(),
            _ => String::new(),
        };
        let label = match row.get("label") {
            Some(RowValue::Str(s)) => s.clone(),
            _ => String::new(),
        };
        row.insert("tag".to_owned(), RowValue::str(format!("{tier}:{label}")));
    }
}

fn step_document_op(
    store: &ChordSqliteStore,
    doc_spec: &DocumentSpec,
    model: &mut FuzzState,
    rng: &mut SplitMix64,
    seed: u64,
    step: usize,
) {
    let key = format!("doc-{}", rng.range(6));
    let addr = DocumentAddress::new("fuzz", "ns", "item", &key);
    let Some(mut dm) = model.docs.get(&key).cloned().flatten() else {
        let val = json!({ "n": step, "seed": seed });
        let rec = store.create_document(&addr, doc_spec, &val, None).expect("doc create");
        model.docs.insert(
            key,
            Some(DocModel {
                id: rec.id,
                revision: rec.revision,
                value: val.clone(),
                snapshots: vec![(rec.created_at, val)],
            }),
        );
        return;
    };

    if rng.range(4) == 0 {
        let _ = store.retire_document(dm.id, dm.revision).expect("retire");
        if let Some((s, v)) = dm.snapshots.last() {
            model.retired_snapshots.push((key.clone(), *s, v.clone()));
        }
        model.docs.insert(key, None);
        return;
    }

    let next_n = step as i64 + 1000;
    let mut next_val = dm.value.clone();
    if let Some(obj) = next_val.as_object_mut() {
        obj.insert("n".to_owned(), json!(next_n));
    }
    let ops = [Op::Set(vec![Seg::Key("n".to_owned())], json!(next_n))];
    let (seq, updated) = store
        .change_document(dm.id, dm.revision, doc_spec, &ops, &next_val, false)
        .expect("doc delta");
    dm.revision = updated.revision;
    dm.value = next_val.clone();
    dm.snapshots.push((seq, next_val));
    model.docs.insert(key, Some(dm));
}

fn step_reopen_and_verify(
    store: &mut ChordSqliteStore,
    db_path: &Path,
    schema: &StoreTableSchema,
    doc_spec: &DocumentSpec,
    model: &FuzzState,
    seed: u64,
    step: usize,
) {
    store.close().expect("close for reopen");
    *store = ChordSqliteStore::open(db_path, SqliteOpenOptions::normal()).expect("reopen");
    store.set_migration_chunk_size(5);
    assert_eq!(store.integrity_check().expect("integrity"), vec!["ok".to_owned()]);
    let actual = store.scan_rows_key_ordered(schema, None, None).expect("scan");
    let expected: Vec<RowRecord> = model.rows.values().cloned().collect();
    assert_eq!(actual, expected, "seed {seed} step {step}: reopen row mismatch");

    for (k, dm_opt) in &model.docs {
        let addr = DocumentAddress::new("fuzz", "ns", "item", k);
        let loaded = store.load_document(&addr, doc_spec).expect("load doc");
        match dm_opt {
            Some(dm) => assert_eq!(loaded.expect("live doc").value, dm.value),
            None => assert!(loaded.is_none()),
        }
    }
    if let Some((k, seq, expected_val)) = model.retired_snapshots.last() {
        let addr = DocumentAddress::new("fuzz", "ns", "item", k);
        let hist = store
            .load_document_at_seq(&addr, doc_spec, *seq)
            .expect("hist load")
            .expect("hist present");
        assert_eq!(&hist.value, expected_val);
    }
}

fn build_row_for_ver(ver: u32, id: i64, label: &str, score: i64, active: bool) -> RowRecord {
    let mut row = make_item_row(id, label, score, active);
    if ver >= 2 {
        let tier = if score >= 50 { "gold" } else { "silver" };
        row.insert("tier".to_owned(), RowValue::str(tier));
        if ver >= 3 {
            row.insert("tag".to_owned(), RowValue::str(format!("{tier}:{label}")));
        }
    }
    row
}

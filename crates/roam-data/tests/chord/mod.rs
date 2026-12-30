pub mod documents;
pub mod fuzzer;
pub mod migrations;
pub mod schema_rows;

use roam_data::{
    ChordStoreError, ColumnDefault, ColumnSpec, DataStep, IndexSpec, MigrationHook, RowRecord, RowValue,
    StoreTableSchema, TableEdit, TableEvolution, TableMigration,
};

pub struct AbortAtChunkHook {
    pub target_version: Option<u32>,
    pub abort_chunk: usize,
}

impl MigrationHook for AbortAtChunkHook {
    fn on_chunk_committed(
        &self,
        _table: &str,
        version: u32,
        chunk_index: usize,
        _rows_in_chunk: usize,
    ) -> Result<(), ChordStoreError> {
        let ver_match = self.target_version.is_none_or(|v| v == version);
        if ver_match && chunk_index == self.abort_chunk {
            return Err(ChordStoreError::MigrationAborted(format!(
                "injected abort at v{version} chunk {chunk_index}"
            )));
        }
        Ok(())
    }
}
use std::sync::Arc;
use tempfile::TempDir;

pub fn chord_tempdir() -> TempDir {
    TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir")
}

pub fn make_item_row(id: i64, label: &str, score: i64, active: bool) -> RowRecord {
    let mut row = RowRecord::new();
    row.insert("id".to_owned(), RowValue::int(id));
    row.insert("label".to_owned(), RowValue::str(label));
    row.insert("score".to_owned(), RowValue::int(score));
    row.insert("active".to_owned(), RowValue::bool(active));
    row
}

pub fn sample_v1() -> StoreTableSchema {
    StoreTableSchema::define(
        "app",
        "items",
        1,
        vec![
            ColumnSpec::int("id"),
            ColumnSpec::str("label"),
            ColumnSpec::int("score"),
            ColumnSpec::bool("active").with_default(ColumnDefault::Bool(true)),
        ],
        vec!["id".to_owned()],
        vec![
            IndexSpec::unique("uniq_label", vec!["label".to_owned()]),
            IndexSpec::new("by_active_score", vec!["active".to_owned(), "score".to_owned()]),
        ],
    )
    .expect("v1 schema")
}

pub fn sample_v2(v1: StoreTableSchema) -> StoreTableSchema {
    let tier = ColumnSpec::str("tier").with_default(ColumnDefault::Str(String::new()));
    let inter = StoreTableSchema::define(
        "app",
        "items",
        2,
        vec![
            ColumnSpec::int("id"),
            ColumnSpec::str("label"),
            ColumnSpec::int("score"),
            ColumnSpec::bool("active").with_default(ColumnDefault::Bool(true)),
            tier.clone(),
        ],
        vec!["id".to_owned()],
        vec![
            IndexSpec::unique("uniq_label", vec!["label".to_owned()]),
            IndexSpec::new("by_active_score", vec!["active".to_owned(), "score".to_owned()]),
        ],
    )
    .expect("v2 intermediate");

    let patch = Arc::new(|row: &RowRecord| -> Result<RowRecord, ChordStoreError> {
        let score = match row.get("score") {
            Some(RowValue::Int(n)) => *n,
            _ => 0,
        };
        let mut out = RowRecord::new();
        out.insert(
            "tier".to_owned(),
            RowValue::str(if score >= 50 { "gold" } else { "silver" }),
        );
        Ok(out)
    });

    StoreTableSchema::with_evolution(
        "app",
        "items",
        2,
        vec![
            ColumnSpec::int("id"),
            ColumnSpec::str("label"),
            ColumnSpec::int("score"),
            ColumnSpec::bool("active").with_default(ColumnDefault::Bool(true)),
            tier.clone(),
        ],
        vec!["id".to_owned()],
        vec![
            IndexSpec::unique("uniq_label", vec!["label".to_owned()]),
            IndexSpec::new("by_active_score", vec!["active".to_owned(), "score".to_owned()]),
            IndexSpec::new("by_tier", vec!["tier".to_owned()]),
        ],
        TableEvolution {
            previous: v1,
            migration: TableMigration {
                before: vec![TableEdit::AddColumn {
                    spec: tier,
                    default: Some(ColumnDefault::Str(String::new())),
                }],
                step: Some(DataStep::Rows {
                    intermediate_schema: inter,
                    patch,
                }),
                after: vec![TableEdit::CreateIndex(IndexSpec::new(
                    "by_tier",
                    vec!["tier".to_owned()],
                ))],
            },
        },
    )
    .expect("v2 schema")
}

pub fn sample_v3() -> StoreTableSchema {
    let v2 = sample_v2(sample_v1());
    let tier = ColumnSpec::str("tier").with_default(ColumnDefault::Str(String::new()));
    let tag = ColumnSpec::str("tag").with_default(ColumnDefault::Str(String::new()));
    let inter = StoreTableSchema::define(
        "app",
        "items",
        3,
        vec![
            ColumnSpec::int("id"),
            ColumnSpec::str("label"),
            ColumnSpec::int("score"),
            ColumnSpec::bool("active").with_default(ColumnDefault::Bool(true)),
            tier.clone(),
            tag.clone(),
        ],
        vec!["id".to_owned()],
        vec![
            IndexSpec::unique("uniq_label", vec!["label".to_owned()]),
            IndexSpec::new("by_active_score", vec!["active".to_owned(), "score".to_owned()]),
            IndexSpec::new("by_tier", vec!["tier".to_owned()]),
        ],
    )
    .expect("v3 intermediate");

    let patch = Arc::new(|row: &RowRecord| -> Result<RowRecord, ChordStoreError> {
        let t = match row.get("tier") {
            Some(RowValue::Str(s)) => s.as_str(),
            _ => "",
        };
        let l = match row.get("label") {
            Some(RowValue::Str(s)) => s.as_str(),
            _ => "",
        };
        let mut out = RowRecord::new();
        out.insert("tag".to_owned(), RowValue::str(format!("{t}:{l}")));
        Ok(out)
    });

    StoreTableSchema::with_evolution(
        "app",
        "items",
        3,
        vec![
            ColumnSpec::int("id"),
            ColumnSpec::str("label"),
            ColumnSpec::int("score"),
            ColumnSpec::bool("active").with_default(ColumnDefault::Bool(true)),
            tier,
            tag.clone(),
        ],
        vec!["id".to_owned()],
        vec![
            IndexSpec::unique("uniq_label", vec!["label".to_owned()]),
            IndexSpec::new("by_active_score", vec!["active".to_owned(), "score".to_owned()]),
            IndexSpec::new("by_tier", vec!["tier".to_owned()]),
            IndexSpec::new("by_tag", vec!["tag".to_owned()]),
        ],
        TableEvolution {
            previous: v2,
            migration: TableMigration {
                before: vec![TableEdit::AddColumn {
                    spec: tag,
                    default: Some(ColumnDefault::Str(String::new())),
                }],
                step: Some(DataStep::Rows {
                    intermediate_schema: inter,
                    patch,
                }),
                after: vec![TableEdit::CreateIndex(IndexSpec::new("by_tag", vec!["tag".to_owned()]))],
            },
        },
    )
    .expect("v3 schema")
}

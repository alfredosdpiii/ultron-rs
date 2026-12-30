//! Deterministic canonical fingerprints matching upstream `@earendil-works/chord`.

use super::table_def::{RecordedColumn, RecordedIndex};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub const TABLE_FORM_VERSION: u32 = 1;
pub const NORMAL_FORM_VERSION: u32 = 2;

/// 16 lowercase hex characters from two 32-bit FNV-1a lanes over UTF-8 bytes,
/// matching upstream `packages/chord/src/contracts/fingerprint.ts::hash64`.
pub fn hash64(text: &str) -> String {
    let mut low: u32 = 0x811c_9dc5;
    let mut high: u32 = 0xcbf2_9ce4;
    for &byte in text.as_bytes() {
        low = (low ^ u32::from(byte)).wrapping_mul(0x0100_0193);
        high = (high ^ u32::from(byte)).wrapping_mul(0x0100_0197);
    }
    format!("{high:08x}{low:08x}")
}

/// Deterministic fingerprint of a table's columns, primary key, and indexes.
pub fn table_fingerprint(
    columns: &BTreeMap<String, RecordedColumn>,
    key: &[String],
    indexes: &BTreeMap<String, RecordedIndex>,
) -> String {
    let mut cols_obj = Map::new();
    for (name, col) in columns {
        cols_obj.insert(name.clone(), col.to_canonical_json());
    }
    let mut idx_obj = Map::new();
    for (name, idx) in indexes {
        idx_obj.insert(name.clone(), idx.to_canonical_json());
    }
    let mut value = Map::new();
    value.insert("columns".to_owned(), Value::Object(cols_obj));
    value.insert(
        "key".to_owned(),
        Value::Array(key.iter().cloned().map(Value::String).collect()),
    );
    value.insert("indexes".to_owned(), Value::Object(idx_obj));

    let mut root = Map::new();
    root.insert("tableFormVersion".to_owned(), Value::from(TABLE_FORM_VERSION));
    root.insert("value".to_owned(), Value::Object(value));

    hash64(&Value::Object(root).to_string())
}

/// Deterministic fingerprint of a document schema normal form.
pub fn schema_fingerprint(normal: &Value) -> String {
    let canonical = canonicalize_json(normal);
    let mut root = Map::new();
    root.insert("normalFormVersion".to_owned(), Value::from(NORMAL_FORM_VERSION));
    root.insert("value".to_owned(), canonical);
    hash64(&Value::Object(root).to_string())
}

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: BTreeMap<&str, &Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.as_str(), v);
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k.to_owned(), canonicalize_json(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

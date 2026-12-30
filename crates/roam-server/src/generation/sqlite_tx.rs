use roam_core::plugin::FacetError;
use roam_core::ports::plugins::ChordTxHandle;
use roam_core::wire::codec_error::{ChordError, ChordErrorCode, ChordErrorReason};
use roam_data::migration::{NoopMigrationHook, prepare_tables};
use roam_data::rows::{RowRecord, RowValue, delete_row, get_row_by_key, scan_rows_key_ordered, upsert_row};
use roam_data::schema::{ColumnSpec, StoreTableSchema, apply_chord_store_schema};
use roam_data::sqlite::pragma::ImmediateTx;
use roam_data::sqlite::{SqliteOpenOptions, open_connection, open_memory_connection};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

const KV_OWNER: &str = "roam_registry";
const KV_TABLE: &str = "facet_kv";

fn facet_kv_schema() -> Result<StoreTableSchema, FacetError> {
    StoreTableSchema::define(
        KV_OWNER,
        KV_TABLE,
        1,
        vec![
            ColumnSpec::str("table_name"),
            ColumnSpec::str("row_key"),
            ColumnSpec::str("row_value"),
        ],
        vec!["table_name".to_owned(), "row_key".to_owned()],
        Vec::new(),
    )
    .map_err(|err| FacetError::TxError {
        message: format!("failed to define facet kv table schema: {err}"),
    })
}

fn encode_json_str(value: &Value) -> Result<String, ChordError> {
    serde_json::to_string(value).map_err(|err| ChordError {
        code: ChordErrorCode::Invalid,
        reason: Some(ChordErrorReason::Args),
        message: format!("failed to serialize json value: {err}"),
        details: None,
    })
}

fn decode_json_str(raw: &str) -> Result<Value, ChordError> {
    serde_json::from_str(raw).map_err(|err| ChordError {
        code: ChordErrorCode::Unavailable,
        reason: None,
        message: format!("stored json value corrupted: {err}"),
        details: None,
    })
}

fn kv_key(table: &str, key_json: &str) -> Vec<RowValue> {
    vec![RowValue::Str(table.to_owned()), RowValue::Str(key_json.to_owned())]
}

fn kv_record(table: &str, key_json: &str, row: &Value) -> Result<RowRecord, ChordError> {
    let mut map = BTreeMap::new();
    map.insert("table_name".to_owned(), RowValue::Str(table.to_owned()));
    map.insert("row_key".to_owned(), RowValue::Str(key_json.to_owned()));
    map.insert("row_value".to_owned(), RowValue::Str(encode_json_str(row)?));
    Ok(map)
}

fn extract_row_parts(record: RowRecord) -> Result<((String, String), Value), ChordError> {
    let table = match record.get("table_name") {
        Some(RowValue::Str(s)) => s.clone(),
        _ => {
            return Err(ChordError {
                code: ChordErrorCode::Unavailable,
                reason: None,
                message: "missing table_name column".to_owned(),
                details: None,
            });
        }
    };
    let key = match record.get("row_key") {
        Some(RowValue::Str(s)) => s.clone(),
        _ => {
            return Err(ChordError {
                code: ChordErrorCode::Unavailable,
                reason: None,
                message: "missing row_key column".to_owned(),
                details: None,
            });
        }
    };
    let val = match record.get("row_value") {
        Some(RowValue::Str(raw)) => decode_json_str(raw)?,
        _ => {
            return Err(ChordError {
                code: ChordErrorCode::Unavailable,
                reason: None,
                message: "missing row_value column".to_owned(),
                details: None,
            });
        }
    };
    Ok(((table, key), val))
}

#[derive(Clone, Debug)]
enum PendingKvOp {
    Put {
        table: String,
        key_json: String,
        row: Value,
    },
    Delete {
        table: String,
        key_json: String,
    },
}

/// Synchronous `ChordTxHandle` executing inside a `SqliteFacetStore` `BEGIN IMMEDIATE` transaction.
///
/// Reads see committed SQLite state plus uncommitted writes from the same transaction;
/// writes are flushed atomically to SQLite on commit and rolled back completely on error.
pub struct SqliteChordTxHandle {
    committed_view: BTreeMap<(String, String), Value>,
    pending_overlay: BTreeMap<(String, String), Option<Value>>,
    pending_ops: Vec<PendingKvOp>,
}

impl SqliteChordTxHandle {
    fn new(committed_view: BTreeMap<(String, String), Value>) -> Self {
        Self {
            committed_view,
            pending_overlay: BTreeMap::new(),
            pending_ops: Vec::new(),
        }
    }

    fn into_pending_ops(self) -> Vec<PendingKvOp> {
        self.pending_ops
    }
}

impl ChordTxHandle for SqliteChordTxHandle {
    fn get_row(&self, table: &str, key: &Value) -> Result<Option<Value>, ChordError> {
        let key_json = encode_json_str(key)?;
        let lookup = (table.to_owned(), key_json);
        if let Some(overlaid) = self.pending_overlay.get(&lookup) {
            return Ok(overlaid.clone());
        }
        Ok(self.committed_view.get(&lookup).cloned())
    }

    fn put_row(&mut self, table: &str, key: &Value, row: &Value) -> Result<(), ChordError> {
        let key_json = encode_json_str(key)?;
        self.pending_overlay
            .insert((table.to_owned(), key_json.clone()), Some(row.clone()));
        self.pending_ops.push(PendingKvOp::Put {
            table: table.to_owned(),
            key_json,
            row: row.clone(),
        });
        Ok(())
    }

    fn delete_row(&mut self, table: &str, key: &Value) -> Result<(), ChordError> {
        let key_json = encode_json_str(key)?;
        self.pending_overlay.insert((table.to_owned(), key_json.clone()), None);
        self.pending_ops.push(PendingKvOp::Delete {
            table: table.to_owned(),
            key_json,
        });
        Ok(())
    }
}

type TxCallback<'a> = &'a mut dyn FnMut(&mut SqliteChordTxHandle) -> Result<(), FacetError>;

enum BackendCommand<'a> {
    RunImmediateTx(TxCallback<'a>),
    ReadCommitted {
        table: &'a str,
        key: &'a Value,
        out: &'a mut Option<Value>,
    },
}

type BackendFn = Box<dyn FnMut(BackendCommand<'_>) -> Result<(), FacetError> + Send>;

/// Synchronous SQLite transaction store for in-process built-in server facets.
///
/// Acquires SQLite `BEGIN IMMEDIATE` before committing writes and rolls back via
/// `ImmediateTx::drop` on any callback or SQL error, leaving zero partial rows.
pub struct SqliteFacetStore {
    backend: Mutex<BackendFn>,
}

impl SqliteFacetStore {
    pub fn open(path: &Path, options: SqliteOpenOptions) -> Result<Self, FacetError> {
        Self::open_inner(Some((path, options)))
    }

    pub fn open_in_memory() -> Result<Self, FacetError> {
        Self::open_inner(None)
    }

    fn open_inner(file_target: Option<(&Path, SqliteOpenOptions)>) -> Result<Self, FacetError> {
        let conn = match file_target {
            Some((path, options)) => open_connection(path, &options).map_err(|err| FacetError::TxError {
                message: format!("failed to open sqlite facet store {}: {err}", path.display()),
            })?,
            None => open_memory_connection(&SqliteOpenOptions::normal()).map_err(|err| FacetError::TxError {
                message: format!("failed to open in-memory sqlite facet store: {err}"),
            })?,
        };
        let schema = facet_kv_schema()?;
        apply_chord_store_schema(&conn).map_err(|err| FacetError::TxError {
            message: format!("failed to apply chord store schema: {err}"),
        })?;
        prepare_tables(&conn, std::slice::from_ref(&schema), 256, &NoopMigrationHook).map_err(|err| {
            FacetError::TxError {
                message: format!("failed to prepare facet_kv table: {err}"),
            }
        })?;

        let existing = scan_rows_key_ordered(&conn, &schema, None, None).map_err(|err| FacetError::TxError {
            message: format!("failed to load initial facet_kv rows: {err}"),
        })?;
        let mut cache = BTreeMap::new();
        for rec in existing {
            let (k, v) = extract_row_parts(rec).map_err(FacetError::from)?;
            cache.insert(k, v);
        }

        let backend: BackendFn = Box::new(move |cmd| match cmd {
            BackendCommand::RunImmediateTx(callback) => {
                let tx = ImmediateTx::begin(&conn).map_err(|err| FacetError::TxError {
                    message: format!("BEGIN IMMEDIATE failed: {err}"),
                })?;
                let mut handle = SqliteChordTxHandle::new(cache.clone());
                let result = callback(&mut handle);
                match result {
                    Ok(()) => {
                        let ops = handle.into_pending_ops();
                        for op in &ops {
                            match op {
                                PendingKvOp::Put { table, key_json, row } => {
                                    let rec = kv_record(table, key_json, row).map_err(FacetError::from)?;
                                    upsert_row(tx.conn(), &schema, &rec).map_err(|err| FacetError::TxError {
                                        message: format!("sqlite upsert failed: {err}"),
                                    })?;
                                }
                                PendingKvOp::Delete { table, key_json } => {
                                    let k = kv_key(table, key_json);
                                    let _ = delete_row(tx.conn(), &schema, &k).map_err(|err| FacetError::TxError {
                                        message: format!("sqlite delete failed: {err}"),
                                    })?;
                                }
                            }
                        }
                        tx.commit().map_err(|err| FacetError::TxError {
                            message: format!("COMMIT failed: {err}"),
                        })?;
                        for op in ops {
                            match op {
                                PendingKvOp::Put { table, key_json, row } => {
                                    cache.insert((table, key_json), row);
                                }
                                PendingKvOp::Delete { table, key_json } => {
                                    cache.remove(&(table, key_json));
                                }
                            }
                        }
                        Ok(())
                    }
                    Err(err) => {
                        // Dropping `tx` without commit rolls back the SQLite transaction.
                        drop(tx);
                        Err(err)
                    }
                }
            }
            BackendCommand::ReadCommitted { table, key, out } => {
                let key_json = encode_json_str(key).map_err(FacetError::from)?;
                let encoded_key = kv_key(table, &key_json);
                let found = get_row_by_key(&conn, &schema, &encoded_key).map_err(|err| FacetError::TxError {
                    message: format!("sqlite read failed: {err}"),
                })?;
                *out = match found {
                    Some(record) => Some(extract_row_parts(record).map_err(FacetError::from)?.1),
                    None => None,
                };
                Ok(())
            }
        });

        Ok(Self {
            backend: Mutex::new(backend),
        })
    }

    pub fn with_immediate_tx<T>(
        &self,
        f: impl FnOnce(&mut dyn ChordTxHandle) -> Result<T, FacetError>,
    ) -> Result<T, FacetError> {
        let mut guard = self.backend.lock().unwrap_or_else(PoisonError::into_inner);
        let mut f_opt = Some(f);
        let mut output: Option<T> = None;
        let mut runner = |tx: &mut SqliteChordTxHandle| {
            let Some(func) = f_opt.take() else {
                return Err(FacetError::TxError {
                    message: "transaction callback invoked more than once".to_owned(),
                });
            };
            let val = func(tx)?;
            output = Some(val);
            Ok(())
        };
        (guard)(BackendCommand::RunImmediateTx(&mut runner))?;
        output.ok_or_else(|| FacetError::TxError {
            message: "transaction completed without result".to_owned(),
        })
    }

    pub fn read_committed(&self, table: &str, key: &Value) -> Result<Option<Value>, FacetError> {
        let mut guard = self.backend.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out = None;
        (guard)(BackendCommand::ReadCommitted {
            table,
            key,
            out: &mut out,
        })?;
        Ok(out)
    }
}

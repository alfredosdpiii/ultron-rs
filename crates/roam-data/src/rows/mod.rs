//! Typed Chord table row values, validation/encoding codec, and index-backed CRUD operations.

pub mod codec;
pub mod ops;

pub use codec::{
    RowRecord, RowValue, decode_row, encode_column_value, encode_key, encode_row_for_put, physical_columns,
};
pub use ops::{
    delete_row, get_row_by_key, insert_row, insert_rows_batch, query_by_index, scan_rows_key_ordered, update_row,
    upsert_row,
};

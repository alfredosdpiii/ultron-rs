//! One JSON-schema validator for every schema the host checks: tool parameters, typed agent
//! definitions, spawn contracts, and `rlm.infer` contracts.
//!
//! - [`validate_json_schema`]: the definition-registry meta-check, and [`unchecked_keyword`].
//! - [`check`] / [`errors`]: TypeBox `Value.Check` / `Value.Errors` with the 8-error cap.
//! - [`formats`]: registered TypeBox string formats and ECMAScript regular expressions.
//! - [`validate_tool_arguments`] / [`prepare_tool_arguments`]: normalization, conversion, and
//!   coercion of tool call arguments.

#![forbid(unsafe_code)]

mod check;
mod convert;
pub mod formats;
mod meta;
mod tool;
mod unicode_tables;

pub use check::{SchemaError, check, errors, grapheme_count, json_equal};
pub use meta::{unchecked_keyword, validate_json_schema};
pub use tool::{prepare_tool_arguments, validate_tool_arguments};

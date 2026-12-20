//! Agent telemetry: format-4 session journals projected into SQLite ([`sync`]) and queried for
//! repeated manual work, tool friction, timelines, cost and frozen scopes ([`query`]).

#![forbid(unsafe_code)]

pub mod export;
pub mod extract;
pub mod query;
pub mod schema;
pub mod sync;

pub use export::{ExportReport, export_atel};
pub use extract::{ExtractedSession, extract, normalize_command};
pub use query::{
    ActionRow, CostGroupBy, CostReport, CostRow, PatternRow, QueryFilter, ScopeRow, SessionRow,
    SummaryReport, ToolCount,
};
pub use schema::{open, open_in_memory};
pub use sync::{SyncReport, sync};

pub mod ledger;
pub mod npm_lock;
pub mod policy;
pub mod selection;
pub mod spec;

pub use ledger::{PluginDiscoveryEntry, SOURCE_LEDGER_SCHEMA_VERSION, SourceLedgerSnapshot, SourceRecord, SourceState};
pub use npm_lock::{NpmLockCheckReport, check_npm_lock_mismatch};
pub use policy::{DevicePluginPolicy, SwitchRefusal, matches_source_pattern, wildcard_match};
pub use selection::{CandidatePlugin, SelectedPluginReport, SelectionReport, SelectionVerdict, evaluate_selection};
pub use spec::{
    SourceKey, SourceKind, SourceSpecError, is_full_git_sha, normalize_lexical_path, parse_source_spec,
    redact_auth_in_url, redact_source_kind,
};

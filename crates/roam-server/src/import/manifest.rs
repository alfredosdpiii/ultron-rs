//! Explicit schema allowlist, reset rules, and redaction helpers for PR-56 migration.

use roam_data::import_fixtures::{PRE_RESET_BUILD_PIN, PRE_RESET_STORE_SCHEMA, RESET_STORE_SCHEMA};
use serde_json::Value;

pub const SUPPORTED_PRE_RESET_COMMIT: &str = PRE_RESET_BUILD_PIN;
pub const PRERESET_SCHEMA_VERSION: u32 = PRE_RESET_STORE_SCHEMA;
pub const RESET_SCHEMA_VERSION: u32 = RESET_STORE_SCHEMA;

/// Built-in tables explicitly allowlisted in the pre-reset (`4b44326bab`) build.
pub const ALLOWLISTED_PRE_RESET_TABLES: &[&str] = &[
    "pi.things.store:pi.things.things",
    "pi.things.store:pi.things.secrets",
    "pi.things.store:pi.things.pending-secrets",
    "pi.things.store:pi.things.records",
    "pi.things.store:pi.things.roles",
    "pi.markdown-documents.store:pi.markdown-documents.versions",
    "pi.notes.store:pi.notes.items",
    "pi.html-pages.store:pi.html-pages.pages",
    "pi.sessions.store:pi.sessions.graph",
    "pi.sessions.store:pi.sessions.branch_history",
    "pi.providers.model-providers:pi.providers.model-providers",
    "pi.providers.model-providers:pi.providers.configs",
    "pi.plugin-state.store:pi.plugin-state.source-records",
    "pi.plugin-state.store:pi.plugin-state.source-revisions",
];

/// Fingerprints known to belong to builds older than `4b44326bab`.
pub const BEHIND_PRE_RESET_FINGERPRINTS: &[(&str, &str)] = &[
    ("pi.things.store:pi.things.things", "fp_things_older_v2"),
    ("pi.sessions.store:pi.sessions.graph", "fp_sessions_graph_older_v1"),
];

/// Obsolete built-in tables dropped during reset migration.
pub const OBSOLETE_DROPPED_TABLES: &[&str] = &[
    "pi.markdown-documents.store:pi.markdown-documents.versions",
    "pi.notes.store:pi.notes.items",
    "pi.html-pages.store:pi.html-pages.pages",
];

/// Reshaped JSON column fingerprints (old -> new) for `Source` and `ManagedBy`.
pub const RESHAPED_JSON_FINGERPRINTS: &[(&str, &str)] = &[
    ("2f5bb77499b59555", "a5f5ba76dc5708f9"),
    ("0c9479eabb60661f", "62b0a44088acd60f"),
];

/// Returns true if `table_name` belongs to Ultron Roam's built-in `pi.` namespace.
pub fn is_builtin_table(table_name: &str) -> bool {
    table_name.starts_with("pi.")
}

/// Returns true if `table_name` is an internal Chord or Durable table.
pub fn is_core_system_table(table_name: &str) -> bool {
    table_name.starts_with("chord_") || table_name.starts_with("durable_")
}

/// Returns true if `table_name` is owned by a third-party/user plugin and must be preserved untouched.
pub fn is_user_plugin_table(table_name: &str, definition: Option<&Value>) -> bool {
    if is_core_system_table(table_name) {
        return false;
    }
    if let Some(origin) = definition.and_then(|v| v.get("origin")).and_then(Value::as_str)
        && origin == "user"
    {
        return true;
    }
    !is_builtin_table(table_name)
}

/// Returns true if `table_name` is explicitly allowlisted for pre-reset conversion.
pub fn is_allowlisted_pre_reset_table(table_name: &str) -> bool {
    ALLOWLISTED_PRE_RESET_TABLES.contains(&table_name)
}

/// Returns true if `table_name` is an obsolete built-in table dropped during reset.
pub fn is_obsolete_dropped_table(table_name: &str) -> bool {
    OBSOLETE_DROPPED_TABLES.contains(&table_name)
        || table_name.starts_with("pi.notes.")
        || table_name.starts_with("pi.html-pages.")
}

/// Returns true if `(table_name, fingerprint)` matches a known behind-pre-reset version.
pub fn is_behind_pre_reset_fingerprint(table_name: &str, fingerprint: &str) -> bool {
    BEHIND_PRE_RESET_FINGERPRINTS
        .iter()
        .any(|(t, fp)| *t == table_name && *fp == fingerprint)
}

/// Extracts the plugin/owner prefix from a Chord table name (`pi.notes.store:...` -> `pi.notes`).
pub fn owner_from_table(table_name: &str) -> String {
    let prefix = table_name.split(':').next().unwrap_or(table_name);
    let mut parts = prefix.split('.');
    match (parts.next(), parts.next()) {
        (Some(a), Some(b)) => format!("{a}.{b}"),
        _ => prefix.to_owned(),
    }
}

/// Redacts any secret/token-shaped substrings so migration reports never leak raw secret material.
pub fn redact_gap_reason(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for (idx, token) in raw.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        if looks_like_secret_token(token) {
            out.push_str("[REDACTED]");
        } else {
            out.push_str(token);
        }
    }
    out
}

fn looks_like_secret_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.starts_with("sk-")
        || lower.starts_with("roam_tok_")
        || lower.starts_with("ghp_")
        || lower.starts_with("xoxb-")
        || lower.contains("token=")
        || lower.contains("secret=")
        || lower.contains("password=")
        || lower.contains("bearer")
}

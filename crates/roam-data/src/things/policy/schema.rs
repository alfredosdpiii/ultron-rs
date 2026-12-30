//! SQLite schema and error types for the Things policy store and workspace lock hierarchy.

use crate::things::schema::map_sql_err;
use roam_core::id::WorkspaceId;
use roam_core::policy_engine::PolicyLayer;
use roam_core::world::WorldError;
use rusqlite::Connection;
use std::fmt;

pub(crate) const POLICY_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS things_policy_layers (
    layer TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    read_state TEXT NOT NULL,
    kinds_json TEXT NOT NULL,
    unreadable TEXT,
    generation INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS things_policy_records (
    kind TEXT NOT NULL,
    field TEXT NOT NULL,
    value_json TEXT NOT NULL,
    stamped_gen INTEGER NOT NULL,
    PRIMARY KEY (kind, field)
);

CREATE TABLE IF NOT EXISTS things_policy_declarations (
    thing TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    decl_key TEXT NOT NULL,
    layer TEXT NOT NULL,
    keeper TEXT NOT NULL,
    file TEXT NOT NULL,
    runs_json TEXT
);

CREATE TABLE IF NOT EXISTS things_policy_keeps (
    thing TEXT PRIMARY KEY,
    lock_kind TEXT NOT NULL,
    lock_field TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS things_workspace_policy_locks (
    workspace TEXT NOT NULL,
    policy_key TEXT NOT NULL,
    layer TEXT NOT NULL,
    value_json TEXT NOT NULL,
    locked INTEGER NOT NULL DEFAULT 1,
    pushed_at_ms INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    PRIMARY KEY (workspace, policy_key)
);

CREATE INDEX IF NOT EXISTS idx_things_ws_policy_locks_key
    ON things_workspace_policy_locks (policy_key, workspace);
";

pub fn init_policy_schema(conn: &Connection) -> Result<(), WorldError> {
    conn.execute_batch(POLICY_SCHEMA_SQL).map_err(map_sql_err)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyError {
    World(WorldError),
    NotInstalled,
    ParentLockDominates {
        workspace: WorkspaceId,
        ancestor: WorkspaceId,
        key: String,
        by: PolicyLayer,
    },
    WeakerLayer {
        workspace: WorkspaceId,
        key: String,
        existing: PolicyLayer,
        attempted: PolicyLayer,
    },
    WorkspaceNotFound(WorkspaceId),
    Serialization(String),
    PushFailed(String),
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::World(err) => err.fmt(f),
            Self::NotInstalled => f.write_str("things: the policy isn't installed yet"),
            Self::ParentLockDominates {
                workspace,
                ancestor,
                key,
                by,
            } => write!(
                f,
                "things: policy key {key} on {workspace} is dominated by parent lock at {ancestor} ({})",
                by.as_str()
            ),
            Self::WeakerLayer {
                workspace,
                key,
                existing,
                attempted,
            } => write!(
                f,
                "things: layer {} cannot override {} lock on {workspace}/{key}",
                attempted.as_str(),
                existing.as_str()
            ),
            Self::WorkspaceNotFound(ws) => write!(f, "things: workspace {ws} not found"),
            Self::Serialization(msg) => write!(f, "things: policy serialization error: {msg}"),
            Self::PushFailed(msg) => write!(f, "things: policy push failed: {msg}"),
        }
    }
}

impl std::error::Error for PolicyError {}

pub(crate) fn policy_sql_err(err: rusqlite::Error) -> PolicyError {
    PolicyError::World(map_sql_err(err))
}

pub(crate) fn with_policy_tx<T, F>(conn: &mut Connection, f: F) -> Result<T, PolicyError>
where
    F: FnOnce(&rusqlite::Transaction<'_>) -> Result<T, PolicyError>,
{
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(policy_sql_err)?;
    let out = f(&tx)?;
    tx.commit().map_err(policy_sql_err)?;
    Ok(out)
}

pub(crate) fn parse_policy_layer(raw: &str) -> Result<PolicyLayer, PolicyError> {
    match raw {
        "admin" => Ok(PolicyLayer::Admin),
        "organization" => Ok(PolicyLayer::Organization),
        "pi" => Ok(PolicyLayer::Pi),
        other => Err(PolicyError::Serialization(format!("unknown policy layer: {other}"))),
    }
}

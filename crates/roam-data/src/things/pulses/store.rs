//! SQLite-backed pulse recording, monotonic per-person read watermarks, and exact unread counts.

use crate::things::ThingsWorld;
use crate::things::schema::map_sql_err;
use roam_core::id::{PrincipalId, WorkspaceId};
use roam_core::world::WorldError;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

pub(crate) const PULSES_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS things_pulses (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace TEXT NOT NULL,
    kind TEXT NOT NULL,
    actor TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_things_pulses_workspace_seq
    ON things_pulses (workspace, seq);

CREATE TABLE IF NOT EXISTS things_pulse_reads (
    person TEXT NOT NULL,
    workspace TEXT NOT NULL,
    last_read_seq INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (person, workspace)
);

CREATE INDEX IF NOT EXISTS idx_things_pulse_reads_person
    ON things_pulse_reads (person, workspace);
";

pub fn init_pulses_schema(conn: &Connection) -> Result<(), WorldError> {
    conn.execute_batch(PULSES_SCHEMA_SQL).map_err(map_sql_err)
}

fn pulse_sql_err(err: rusqlite::Error) -> PulseError {
    PulseError::World(map_sql_err(err))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PulseError {
    World(WorldError),
    InvalidPayload(String),
}

impl fmt::Display for PulseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::World(err) => err.fmt(f),
            Self::InvalidPayload(msg) => write!(f, "invalid pulse payload: {msg}"),
        }
    }
}

impl std::error::Error for PulseError {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseRecord {
    pub seq: u64,
    pub workspace: WorkspaceId,
    pub kind: String,
    pub actor: String,
    pub payload: Value,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulseWatermark {
    pub person: PrincipalId,
    pub workspace: WorkspaceId,
    pub last_read_seq: u64,
    pub updated_at_ms: i64,
}

/// Persistent pulse log and monotonic per-person read watermark store backed by `ThingsWorld`'s SQLite DB.
pub struct PulseStore<'a> {
    world: &'a ThingsWorld,
}

impl<'a> PulseStore<'a> {
    pub fn new(world: &'a ThingsWorld) -> Self {
        Self { world }
    }

    /// Appends a pulse event for `workspace` and returns its strictly monotonic sequence number.
    pub fn record_pulse(
        &self,
        workspace: &WorkspaceId,
        kind: &str,
        actor: &str,
        payload: &Value,
        now_ms: i64,
    ) -> Result<PulseRecord, PulseError> {
        let payload_json = serde_json::to_string(payload).map_err(|e| PulseError::InvalidPayload(e.to_string()))?;
        let seq = self.insert_pulse_row(workspace, kind, actor, &payload_json, now_ms)?;
        Ok(PulseRecord {
            seq,
            workspace: workspace.clone(),
            kind: kind.to_owned(),
            actor: actor.to_owned(),
            payload: payload.clone(),
            created_at_ms: now_ms,
        })
    }

    fn insert_pulse_row(
        &self,
        workspace: &WorkspaceId,
        kind: &str,
        actor: &str,
        payload_json: &str,
        now_ms: i64,
    ) -> Result<u64, PulseError> {
        let mut guard = self.world.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(pulse_sql_err)?;
        tx.execute(
            "INSERT INTO things_pulses (workspace, kind, actor, payload_json, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![workspace.as_str(), kind, actor, payload_json, now_ms],
        )
        .map_err(pulse_sql_err)?;
        let seq = u64::try_from(tx.last_insert_rowid()).unwrap_or(0);
        tx.commit().map_err(pulse_sql_err)?;
        Ok(seq)
    }

    /// Advances `(person, workspace)`'s read watermark monotonically to `max(current, seq)`.
    pub fn mark_read(
        &self,
        person: &PrincipalId,
        workspace: &WorkspaceId,
        seq: u64,
        now_ms: i64,
    ) -> Result<PulseWatermark, PulseError> {
        let (last_read_seq, updated_at_ms) = self.upsert_watermark(person, workspace, seq, now_ms)?;
        Ok(PulseWatermark {
            person: person.clone(),
            workspace: workspace.clone(),
            last_read_seq,
            updated_at_ms,
        })
    }

    fn upsert_watermark(
        &self,
        person: &PrincipalId,
        workspace: &WorkspaceId,
        seq: u64,
        now_ms: i64,
    ) -> Result<(u64, i64), PulseError> {
        let seq_i64 = i64::try_from(seq).unwrap_or(i64::MAX);
        let mut guard = self.world.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(pulse_sql_err)?;
        tx.execute(
            "INSERT INTO things_pulse_reads (person, workspace, last_read_seq, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(person, workspace) DO UPDATE SET
                last_read_seq = MAX(things_pulse_reads.last_read_seq, excluded.last_read_seq),
                updated_at_ms = CASE
                    WHEN excluded.last_read_seq > things_pulse_reads.last_read_seq THEN excluded.updated_at_ms
                    ELSE things_pulse_reads.updated_at_ms
                END",
            params![person.as_str(), workspace.as_str(), seq_i64, now_ms],
        )
        .map_err(pulse_sql_err)?;
        let (eff_seq, eff_ts): (i64, i64) = tx
            .query_row(
                "SELECT last_read_seq, updated_at_ms FROM things_pulse_reads WHERE person = ?1 AND workspace = ?2",
                params![person.as_str(), workspace.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(pulse_sql_err)?;
        tx.commit().map_err(pulse_sql_err)?;
        Ok((u64::try_from(eff_seq).unwrap_or(0), eff_ts))
    }

    /// Reads `(person, workspace)`'s current monotonic watermark (0 if never marked read).
    pub fn watermark(&self, person: &PrincipalId, workspace: &WorkspaceId) -> Result<u64, PulseError> {
        let guard = self.world.lock();
        let raw: Option<i64> = guard
            .conn
            .query_row(
                "SELECT last_read_seq FROM things_pulse_reads WHERE person = ?1 AND workspace = ?2",
                params![person.as_str(), workspace.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(pulse_sql_err)?;
        Ok(raw.and_then(|v| u64::try_from(v).ok()).unwrap_or(0))
    }

    /// Returns the exact count of unread pulses in `workspace` with `seq > watermark(person, workspace)`.
    pub fn unread_count(&self, person: &PrincipalId, workspace: &WorkspaceId) -> Result<u64, PulseError> {
        let guard = self.world.lock();
        let count: i64 = guard
            .conn
            .query_row(
                "SELECT COUNT(*) FROM things_pulses p
                 WHERE p.workspace = ?1
                   AND p.seq > COALESCE(
                       (SELECT r.last_read_seq FROM things_pulse_reads r WHERE r.person = ?2 AND r.workspace = ?1),
                       0
                   )",
                params![workspace.as_str(), person.as_str()],
                |r| r.get(0),
            )
            .map_err(pulse_sql_err)?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Returns unread counts per workspace for `person` across all workspaces that have pulses.
    pub fn unread_counts_for_person(&self, person: &PrincipalId) -> Result<BTreeMap<WorkspaceId, u64>, PulseError> {
        let guard = self.world.lock();
        let mut stmt = guard
            .conn
            .prepare(
                "SELECT p.workspace, COUNT(*)
                 FROM things_pulses p
                 LEFT JOIN things_pulse_reads r
                   ON r.person = ?1 AND r.workspace = p.workspace
                 WHERE p.seq > COALESCE(r.last_read_seq, 0)
                 GROUP BY p.workspace",
            )
            .map_err(pulse_sql_err)?;
        let mut rows = stmt.query([person.as_str()]).map_err(pulse_sql_err)?;
        let mut out = BTreeMap::new();
        while let Some(row) = rows.next().map_err(pulse_sql_err)? {
            let ws_raw: String = row.get(0).map_err(pulse_sql_err)?;
            let count: i64 = row.get(1).map_err(pulse_sql_err)?;
            let ws =
                WorkspaceId::try_from(ws_raw).map_err(|e| PulseError::World(WorldError::Storage(e.to_string())))?;
            out.insert(ws, u64::try_from(count).unwrap_or(0));
        }
        Ok(out)
    }

    /// Lists pulses for `workspace` strictly after `after_seq`, ordered ascending by `seq`.
    pub fn list_pulses(
        &self,
        workspace: &WorkspaceId,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<PulseRecord>, PulseError> {
        let guard = self.world.lock();
        let after_i64 = i64::try_from(after_seq).unwrap_or(i64::MAX);
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = guard
            .conn
            .prepare(
                "SELECT seq, workspace, kind, actor, payload_json, created_at_ms
                 FROM things_pulses
                 WHERE workspace = ?1 AND seq > ?2
                 ORDER BY seq ASC
                 LIMIT ?3",
            )
            .map_err(pulse_sql_err)?;
        let mut rows = stmt
            .query(params![workspace.as_str(), after_i64, limit_i64])
            .map_err(pulse_sql_err)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(pulse_sql_err)? {
            out.push(decode_pulse_row(row)?);
        }
        Ok(out)
    }
}

fn decode_pulse_row(row: &rusqlite::Row<'_>) -> Result<PulseRecord, PulseError> {
    let seq: i64 = row.get(0).map_err(pulse_sql_err)?;
    let ws_raw: String = row.get(1).map_err(pulse_sql_err)?;
    let kind: String = row.get(2).map_err(pulse_sql_err)?;
    let actor: String = row.get(3).map_err(pulse_sql_err)?;
    let payload_raw: String = row.get(4).map_err(pulse_sql_err)?;
    let created_at_ms: i64 = row.get(5).map_err(pulse_sql_err)?;
    let workspace = WorkspaceId::try_from(ws_raw).map_err(|e| PulseError::World(WorldError::Storage(e.to_string())))?;
    let payload = serde_json::from_str(&payload_raw).map_err(|e| PulseError::InvalidPayload(e.to_string()))?;
    Ok(PulseRecord {
        seq: u64::try_from(seq).unwrap_or(0),
        workspace,
        kind,
        actor,
        payload,
        created_at_ms,
    })
}

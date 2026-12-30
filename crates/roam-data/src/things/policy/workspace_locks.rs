//! Hierarchical workspace policy locks: parent lock dominance and downward push propagation.

use crate::things::ThingsWorld;
use crate::things::cache::WorldCache;
use crate::things::policy::schema::{PolicyError, parse_policy_layer, policy_sql_err, with_policy_tx};
use roam_core::id::WorkspaceId;
use roam_core::policy_engine::{PolicyLayer, at_least};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspacePolicyLock {
    pub workspace: WorkspaceId,
    pub key: String,
    pub layer: PolicyLayer,
    pub value: Value,
    pub locked: bool,
    pub pushed_at_ms: i64,
    pub generation: u64,
}

#[derive(Clone, Debug)]
pub struct PushWorkspaceLockArgs {
    pub workspace: WorkspaceId,
    pub key: String,
    pub layer: PolicyLayer,
    pub value: Value,
    pub locked: bool,
    pub now_ms: i64,
    pub generation: u64,
}

/// Effective resolved policy entry for a workspace, attributing the winning ancestor/layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveWorkspacePolicy {
    pub key: String,
    pub value: Value,
    pub locked: bool,
    pub decided_at: WorkspaceId,
    pub layer: PolicyLayer,
}

/// Manages parent-dominant workspace policy locks and downward propagation in SQLite.
pub struct WorkspacePolicyLocks<'a> {
    world: &'a ThingsWorld,
}

impl<'a> WorkspacePolicyLocks<'a> {
    pub fn new(world: &'a ThingsWorld) -> Self {
        Self { world }
    }

    /// Pushes a policy lock/value at `args.workspace`.
    /// Refuses if any strict ancestor holds a locked policy for `args.key` (parent lock dominance)
    /// or if a stronger layer already locks `(workspace, key)`.
    /// When `args.locked` is true, propagates dominance downward by clearing weaker descendant overrides.
    pub fn push_lock(&self, args: &PushWorkspaceLockArgs) -> Result<usize, PolicyError> {
        let val_json = serde_json::to_string(&args.value).map_err(|e| PolicyError::Serialization(e.to_string()))?;
        let mut guard = self.world.lock();
        if !guard.cache.workspaces.contains_key(args.workspace.as_str()) {
            return Err(PolicyError::WorkspaceNotFound(args.workspace.clone()));
        }
        let ancestors = strict_ancestors(&guard.cache, &args.workspace);
        let descendants = if args.locked {
            strict_descendants(&guard.cache, &args.workspace)
        } else {
            Vec::new()
        };
        with_policy_tx(&mut guard.conn, |tx| {
            self.check_write_allowed(tx, &ancestors, args)?;
            let gen_i64 = i64::try_from(args.generation).unwrap_or(i64::MAX);
            tx.execute(
                "INSERT INTO things_workspace_policy_locks
                    (workspace, policy_key, layer, value_json, locked, pushed_at_ms, generation)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(workspace, policy_key) DO UPDATE SET
                    layer = excluded.layer,
                    value_json = excluded.value_json,
                    locked = excluded.locked,
                    pushed_at_ms = excluded.pushed_at_ms,
                    generation = excluded.generation",
                params![
                    args.workspace.as_str(),
                    &args.key,
                    args.layer.as_str(),
                    &val_json,
                    i64::from(args.locked),
                    args.now_ms,
                    gen_i64,
                ],
            )
            .map_err(policy_sql_err)?;
            self.clear_dominated_descendants(tx, &descendants, &args.key, args.layer)
        })
    }

    fn check_write_allowed(
        &self,
        conn: &Connection,
        ancestors: &[WorkspaceId],
        args: &PushWorkspaceLockArgs,
    ) -> Result<(), PolicyError> {
        for anc in ancestors {
            if let Some(lock) = read_lock_row(conn, anc, &args.key)?
                && lock.locked
            {
                return Err(PolicyError::ParentLockDominates {
                    workspace: args.workspace.clone(),
                    ancestor: anc.clone(),
                    key: args.key.clone(),
                    by: lock.layer,
                });
            }
        }
        if let Some(existing) = read_lock_row(conn, &args.workspace, &args.key)?
            && existing.locked
            && !at_least(args.layer, existing.layer)
        {
            return Err(PolicyError::WeakerLayer {
                workspace: args.workspace.clone(),
                key: args.key.clone(),
                existing: existing.layer,
                attempted: args.layer,
            });
        }
        Ok(())
    }

    fn clear_dominated_descendants(
        &self,
        conn: &Connection,
        descendants: &[WorkspaceId],
        key: &str,
        parent_layer: PolicyLayer,
    ) -> Result<usize, PolicyError> {
        let mut cleared = 0usize;
        for desc in descendants {
            let dominated = read_lock_row(conn, desc, key)?
                .is_some_and(|child| !child.locked || at_least(parent_layer, child.layer));
            if dominated {
                conn.execute(
                    "DELETE FROM things_workspace_policy_locks WHERE workspace = ?1 AND policy_key = ?2",
                    params![desc.as_str(), key],
                )
                .map_err(policy_sql_err)?;
                cleared += 1;
            }
        }
        Ok(cleared)
    }

    /// Releases a lock at `(workspace, key)` if `caller_layer` is at least as strong as the lock's layer.
    pub fn release_lock(
        &self,
        workspace: &WorkspaceId,
        key: &str,
        caller_layer: PolicyLayer,
    ) -> Result<bool, PolicyError> {
        let mut guard = self.world.lock();
        with_policy_tx(&mut guard.conn, |tx| {
            if let Some(existing) = read_lock_row(tx, workspace, key)?
                && !at_least(caller_layer, existing.layer)
            {
                return Err(PolicyError::WeakerLayer {
                    workspace: workspace.clone(),
                    key: key.to_owned(),
                    existing: existing.layer,
                    attempted: caller_layer,
                });
            }
            let deleted = tx
                .execute(
                    "DELETE FROM things_workspace_policy_locks WHERE workspace = ?1 AND policy_key = ?2",
                    params![workspace.as_str(), key],
                )
                .map_err(policy_sql_err)?;
            Ok(deleted > 0)
        })
    }

    /// Resolves effective policy map for `workspace` by walking root -> workspace.
    /// Any locked ancestor strictly dominates all descendants (top-down lock dominance).
    pub fn effective_policy(
        &self,
        workspace: &WorkspaceId,
    ) -> Result<BTreeMap<String, EffectiveWorkspacePolicy>, PolicyError> {
        let guard = self.world.lock();
        if !guard.cache.workspaces.contains_key(workspace.as_str()) {
            return Err(PolicyError::WorkspaceNotFound(workspace.clone()));
        }
        let mut chain = strict_ancestors(&guard.cache, workspace);
        chain.reverse();
        chain.push(workspace.clone());

        let mut resolved: BTreeMap<String, EffectiveWorkspacePolicy> = BTreeMap::new();
        for ws in &chain {
            for lock in read_workspace_locks(&guard.conn, ws)? {
                if resolved.get(&lock.key).is_some_and(|prev| prev.locked) {
                    continue;
                }
                resolved.insert(
                    lock.key.clone(),
                    EffectiveWorkspacePolicy {
                        key: lock.key,
                        value: lock.value,
                        locked: lock.locked,
                        decided_at: lock.workspace,
                        layer: lock.layer,
                    },
                );
            }
        }
        Ok(resolved)
    }
}

type RawLockRow = (String, String, String, String, i64, i64, i64);

fn extract_raw_lock(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawLockRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn parse_raw_lock(raw: RawLockRow) -> Result<WorkspacePolicyLock, PolicyError> {
    let workspace = WorkspaceId::try_from(raw.0)
        .map_err(|e| PolicyError::World(roam_core::world::WorldError::Storage(e.to_string())))?;
    let layer = parse_policy_layer(&raw.2)?;
    let value = serde_json::from_str(&raw.3).map_err(|e| PolicyError::Serialization(e.to_string()))?;
    Ok(WorkspacePolicyLock {
        workspace,
        key: raw.1,
        layer,
        value,
        locked: raw.4 != 0,
        pushed_at_ms: raw.5,
        generation: u64::try_from(raw.6).unwrap_or(0),
    })
}

fn read_lock_row(
    conn: &Connection,
    workspace: &WorkspaceId,
    key: &str,
) -> Result<Option<WorkspacePolicyLock>, PolicyError> {
    let raw = conn
        .query_row(
            "SELECT workspace, policy_key, layer, value_json, locked, pushed_at_ms, generation
             FROM things_workspace_policy_locks WHERE workspace = ?1 AND policy_key = ?2",
            params![workspace.as_str(), key],
            extract_raw_lock,
        )
        .optional()
        .map_err(policy_sql_err)?;
    raw.map(parse_raw_lock).transpose()
}

fn read_workspace_locks(conn: &Connection, workspace: &WorkspaceId) -> Result<Vec<WorkspacePolicyLock>, PolicyError> {
    let mut stmt = conn
        .prepare(
            "SELECT workspace, policy_key, layer, value_json, locked, pushed_at_ms, generation
             FROM things_workspace_policy_locks WHERE workspace = ?1",
        )
        .map_err(policy_sql_err)?;
    let rows = stmt
        .query_map([workspace.as_str()], extract_raw_lock)
        .map_err(policy_sql_err)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(parse_raw_lock(item.map_err(policy_sql_err)?)?);
    }
    Ok(out)
}

fn strict_ancestors(cache: &WorldCache, start: &WorkspaceId) -> Vec<WorkspaceId> {
    let mut out = Vec::new();
    let mut cursor = cache.workspaces.get(start.as_str()).and_then(|w| w.parent.clone());
    let limit = cache.workspaces.len().saturating_add(1);
    while let Some(ws) = cursor {
        if out.len() >= limit {
            break;
        }
        let next = cache.workspaces.get(ws.as_str()).and_then(|w| w.parent.clone());
        out.push(ws);
        cursor = next;
    }
    out
}

fn strict_descendants(cache: &WorldCache, root: &WorkspaceId) -> Vec<WorkspaceId> {
    let mut children: BTreeMap<&str, Vec<WorkspaceId>> = BTreeMap::new();
    for rec in cache.workspaces.values() {
        if let Some(ref parent) = rec.parent {
            children.entry(parent.as_str()).or_default().push(rec.workspace.clone());
        }
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut stack = children.remove(root.as_str()).unwrap_or_default();
    while let Some(ws) = stack.pop() {
        if !seen.insert(ws.as_str().to_owned()) {
            continue;
        }
        if let Some(kids) = children.get(ws.as_str()) {
            stack.extend(kids.iter().cloned());
        }
        out.push(ws);
    }
    out
}

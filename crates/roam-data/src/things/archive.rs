use super::elevations::close_outside;
use super::schema::{map_sql_err, parse_role};
use roam_core::id::{ThingId, WorkspaceId};
use roam_core::ports::access::Role;
use roam_core::world::{NOT_ARCHIVED, Party, WorldError};
use rusqlite::{OptionalExtension, Transaction, params};
use std::collections::BTreeSet;

fn next_archive_stamp(tx: &Transaction<'_>) -> Result<i64, WorldError> {
    let last: Option<i64> = tx
        .query_row(
            "SELECT archived_at FROM things_archive_clock WHERE clock = 'main'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    let next = last.unwrap_or(0) + 1;
    tx.execute(
        "INSERT INTO things_archive_clock (clock, archived_at) VALUES ('main', ?1)
         ON CONFLICT(clock) DO UPDATE SET archived_at = excluded.archived_at",
        [next],
    )
    .map_err(map_sql_err)?;
    Ok(next)
}

fn collect_live_subtree(tx: &Transaction<'_>, root: &WorkspaceId) -> Result<Vec<WorkspaceId>, WorldError> {
    let mut visited = BTreeSet::new();
    let mut stack = vec![root.clone()];
    let mut out = Vec::new();
    while let Some(ws) = stack.pop() {
        if !visited.insert(ws.as_str().to_owned()) {
            continue;
        }
        out.push(ws.clone());
        let mut stmt = tx
            .prepare("SELECT workspace FROM things_workspaces WHERE parent = ?1 AND archived_at = ?2")
            .map_err(map_sql_err)?;
        let mut rows = stmt.query(params![ws.as_str(), NOT_ARCHIVED]).map_err(map_sql_err)?;
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let child_raw: String = row.get(0).map_err(map_sql_err)?;
            let child = WorkspaceId::try_from(child_raw).map_err(|err| WorldError::Storage(err.to_string()))?;
            stack.push(child);
        }
    }
    Ok(out)
}

/// Archives `workspace` and its entire live subtree (things, switches, roles, elevations) with one monotonic stamp.
pub(crate) fn archive_workspace_tx(tx: &Transaction<'_>, workspace: &WorkspaceId) -> Result<i64, WorldError> {
    let current: Option<i64> = tx
        .query_row(
            "SELECT archived_at FROM things_workspaces WHERE workspace = ?1",
            [workspace.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    match current {
        None => {
            return Err(WorldError::NotFound {
                entity: "workspace",
                id: workspace.as_str().to_owned(),
            });
        }
        Some(stamp) if stamp != NOT_ARCHIVED => return Ok(stamp),
        Some(_) => {}
    }

    let stamp = next_archive_stamp(tx)?;
    let subtree = collect_live_subtree(tx, workspace)?;
    let mut things = Vec::new();

    for ws in &subtree {
        tx.execute(
            "UPDATE things_workspaces SET archived_at = ?1 WHERE workspace = ?2 AND archived_at = ?3",
            params![stamp, ws.as_str(), NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "UPDATE things_switches SET archived_at = ?1 WHERE workspace = ?2 AND archived_at = ?3",
            params![stamp, ws.as_str(), NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "UPDATE things_roles SET archived_at = ?1 WHERE at = ?2 AND archived_at = ?3",
            params![stamp, ws.as_str(), NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "UPDATE things_elevations SET archived_at = ?1 WHERE at = ?2 AND archived_at = ?3",
            params![stamp, ws.as_str(), NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;

        let mut stmt = tx
            .prepare("SELECT thing FROM things_things WHERE workspace = ?1 AND archived_at = ?2")
            .map_err(map_sql_err)?;
        let mut rows = stmt.query(params![ws.as_str(), NOT_ARCHIVED]).map_err(map_sql_err)?;
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let tid: String = row.get(0).map_err(map_sql_err)?;
            things.push(tid);
        }
    }

    for tid in &things {
        tx.execute(
            "UPDATE things_things SET archived_at = ?1 WHERE thing = ?2 AND archived_at = ?3",
            params![stamp, tid, NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "UPDATE things_roles SET archived_at = ?1 WHERE at = ?2 AND archived_at = ?3",
            params![stamp, tid, NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;
    }

    // Also archive any rows/elevations naming an archived session's agents (parity with `archive.ts`).
    for ws in &subtree {
        let agent_key = format!("agent:{ws}");
        tx.execute(
            "UPDATE things_roles SET archived_at = ?1 WHERE party_key = ?2 AND archived_at = ?3",
            params![stamp, &agent_key, NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "UPDATE things_elevations SET archived_at = ?1 WHERE party_key = ?2 AND archived_at = ?3",
            params![stamp, &agent_key, NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;
    }
    Ok(stamp)
}

/// Restores all rows stamped by `workspace`'s archive stamp, re-enforcing `closeOutside` for any live outside agent rows/elevations.
pub(crate) fn restore_workspace_tx(tx: &Transaction<'_>, workspace: &WorkspaceId) -> Result<bool, WorldError> {
    let stamp: Option<i64> = tx
        .query_row(
            "SELECT archived_at FROM things_workspaces WHERE workspace = ?1",
            [workspace.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some(stamp) = stamp else {
        return Err(WorldError::NotFound {
            entity: "workspace",
            id: workspace.as_str().to_owned(),
        });
    };
    if stamp == NOT_ARCHIVED {
        return Ok(false);
    }

    for sql in [
        "UPDATE things_workspaces SET archived_at = ?1 WHERE archived_at = ?2",
        "UPDATE things_things SET archived_at = ?1 WHERE archived_at = ?2",
        "UPDATE things_switches SET archived_at = ?1 WHERE archived_at = ?2",
        "UPDATE things_roles SET archived_at = ?1 WHERE archived_at = ?2",
        "UPDATE things_elevations SET archived_at = ?1 WHERE archived_at = ?2",
    ] {
        tx.execute(sql, params![NOT_ARCHIVED, stamp]).map_err(map_sql_err)?;
    }

    // Re-enforce `closeOutside` for every live outside agent elevation or non-None role row.
    enforce_all_agent_outside_private(tx)?;
    Ok(true)
}

pub(crate) fn archive_thing_tx(tx: &Transaction<'_>, thing: &ThingId) -> Result<i64, WorldError> {
    let current: Option<i64> = tx
        .query_row(
            "SELECT archived_at FROM things_things WHERE thing = ?1",
            [thing.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    match current {
        None => {
            return Err(WorldError::NotFound {
                entity: "thing",
                id: thing.as_str().to_owned(),
            });
        }
        Some(stamp) if stamp != NOT_ARCHIVED => return Ok(stamp),
        Some(_) => {}
    }
    let stamp = next_archive_stamp(tx)?;
    tx.execute(
        "UPDATE things_things SET archived_at = ?1 WHERE thing = ?2 AND archived_at = ?3",
        params![stamp, thing.as_str(), NOT_ARCHIVED],
    )
    .map_err(map_sql_err)?;
    tx.execute(
        "UPDATE things_roles SET archived_at = ?1 WHERE at = ?2 AND archived_at = ?3",
        params![stamp, thing.as_str(), NOT_ARCHIVED],
    )
    .map_err(map_sql_err)?;
    Ok(stamp)
}

pub(crate) fn restore_thing_tx(tx: &Transaction<'_>, thing: &ThingId) -> Result<bool, WorldError> {
    let stamp: Option<i64> = tx
        .query_row(
            "SELECT archived_at FROM things_things WHERE thing = ?1",
            [thing.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some(stamp) = stamp else {
        return Err(WorldError::NotFound {
            entity: "thing",
            id: thing.as_str().to_owned(),
        });
    };
    if stamp == NOT_ARCHIVED {
        return Ok(false);
    }
    tx.execute(
        "UPDATE things_things SET archived_at = ?1 WHERE thing = ?2 AND archived_at = ?3",
        params![NOT_ARCHIVED, thing.as_str(), stamp],
    )
    .map_err(map_sql_err)?;
    tx.execute(
        "UPDATE things_roles SET archived_at = ?1 WHERE at = ?2 AND archived_at = ?3",
        params![NOT_ARCHIVED, thing.as_str(), stamp],
    )
    .map_err(map_sql_err)?;
    enforce_all_agent_outside_private(tx)?;
    Ok(true)
}

fn enforce_all_agent_outside_private(tx: &Transaction<'_>) -> Result<(), WorldError> {
    let mut elev_pairs: Vec<(WorkspaceId, WorkspaceId)> = Vec::new();
    {
        let mut stmt = tx
            .prepare("SELECT at, party_json FROM things_elevations WHERE archived_at = ?1 AND party_key LIKE 'agent:%'")
            .map_err(map_sql_err)?;
        let mut rows = stmt.query([NOT_ARCHIVED]).map_err(map_sql_err)?;
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let at_raw: String = row.get(0).map_err(map_sql_err)?;
            let party_json: String = row.get(1).map_err(map_sql_err)?;
            let at = WorkspaceId::try_from(at_raw).map_err(|err| WorldError::Storage(err.to_string()))?;
            let party: Party = serde_json::from_str(&party_json).map_err(|err| WorldError::Storage(err.to_string()))?;
            if let Party::Agent { session } = party {
                elev_pairs.push((session, at));
            }
        }
    }
    for (session, at) in elev_pairs {
        close_outside(tx, &session, &at)?;
    }

    let mut role_pairs: Vec<(WorkspaceId, String)> = Vec::new();
    {
        let mut stmt = tx
            .prepare(
                "SELECT at, party_json, role FROM things_roles WHERE archived_at = ?1 AND party_key LIKE 'agent:%'",
            )
            .map_err(map_sql_err)?;
        let mut rows = stmt.query([NOT_ARCHIVED]).map_err(map_sql_err)?;
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let at: String = row.get(0).map_err(map_sql_err)?;
            let party_json: String = row.get(1).map_err(map_sql_err)?;
            let role_raw: String = row.get(2).map_err(map_sql_err)?;
            if parse_role(&role_raw)? == Role::None {
                continue;
            }
            let party: Party = serde_json::from_str(&party_json).map_err(|err| WorldError::Storage(err.to_string()))?;
            if let Party::Agent { session } = party {
                role_pairs.push((session, at));
            }
        }
    }
    for (session, at) in role_pairs {
        let place_raw: String = tx
            .query_row(
                "SELECT workspace FROM things_things WHERE thing = ?1 AND archived_at = ?2",
                params![&at, NOT_ARCHIVED],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)?
            .unwrap_or(at);
        if let Ok(place) = WorkspaceId::try_from(place_raw) {
            close_outside(tx, &session, &place)?;
        }
    }
    Ok(())
}

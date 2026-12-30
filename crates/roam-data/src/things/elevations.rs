use super::cache::WorldCache;
use super::kinds::offered_roles_at;
use super::schema::{map_json_err, map_sql_err, parse_role, row_to_elevation};
use roam_core::access::Audience;
use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::Role;
use roam_core::world::{
    ElevationEndKind, ElevationRecord, KindRegistry, ManagedBy, NO_TIME, NOT_ARCHIVED, Party, RoleSource, WorldError,
    party_key,
};
use rusqlite::{OptionalExtension, Transaction, params};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub struct GrantElevationArgs {
    pub at: WorkspaceId,
    pub party: Party,
    pub reason: String,
    pub granted_at_ms: i64,
    pub until_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElevationCommit {
    pub elevation: ElevationRecord,
    pub closed_session_private: bool,
}

#[derive(Clone, Debug)]
pub struct SetRoleArgs {
    pub at: String,
    pub party: Party,
    pub role: Role,
    pub extras: Vec<String>,
    pub source: RoleSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleCommit {
    pub closed_session_private: bool,
}

/// Checks if a workspace-managed group may be used at `workspace`.
pub(crate) fn usable_at_tx(
    tx: &Transaction<'_>,
    workspace: &WorkspaceId,
    managed_by: &ManagedBy,
) -> Result<bool, WorldError> {
    let ManagedBy::Workspace { workspace: manager } = managed_by else {
        return Ok(true);
    };
    let mut cursor = Some(workspace.as_str().to_owned());
    let mut hops = 0usize;
    while let Some(at) = cursor {
        if hops > 1024 {
            return Ok(false);
        }
        hops += 1;
        let row: Option<(Option<String>, i64)> = tx
            .query_row(
                "SELECT parent, archived_at FROM things_workspaces WHERE workspace = ?1",
                [&at],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(map_sql_err)?;
        let Some((parent, archived_at)) = row else {
            return Ok(false);
        };
        if archived_at != NOT_ARCHIVED {
            return Ok(false);
        }
        if at == manager.as_str() {
            return Ok(true);
        }
        cursor = parent;
    }
    Ok(false)
}

/// Atomically marks `session` as `Private` in `tx` when `place != session` (`closeOutside`).
pub(crate) fn close_outside(
    tx: &Transaction<'_>,
    session: &WorkspaceId,
    place: &WorkspaceId,
) -> Result<bool, WorldError> {
    if place == session {
        return Ok(false);
    }
    let current_private: Option<i64> = tx
        .query_row(
            "SELECT private FROM things_workspaces WHERE workspace = ?1",
            [session.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    if current_private == Some(0) {
        tx.execute(
            "UPDATE things_workspaces SET private = 1 WHERE workspace = ?1",
            [session.as_str()],
        )
        .map_err(map_sql_err)?;
        return Ok(true);
    }
    Ok(false)
}

/// Refuses un-privatizing `workspace` while its agents hold any live outside role row or elevation (`openRefusal`).
pub(crate) fn open_refusal(tx: &Transaction<'_>, workspace: &WorkspaceId) -> Result<(), WorldError> {
    let agents_key = party_key(&Party::Agent {
        session: workspace.clone(),
    });
    let mut role_stmt = tx
        .prepare("SELECT at, role FROM things_roles WHERE party_key = ?1 AND archived_at = ?2")
        .map_err(map_sql_err)?;
    let mut role_rows = role_stmt
        .query(params![&agents_key, NOT_ARCHIVED])
        .map_err(map_sql_err)?;
    while let Some(row) = role_rows.next().map_err(map_sql_err)? {
        let at: String = row.get(0).map_err(map_sql_err)?;
        let role_str: String = row.get(1).map_err(map_sql_err)?;
        if parse_role(&role_str)? == Role::None || at == workspace.as_str() {
            continue;
        }
        let thing_ws: Option<String> = tx
            .query_row(
                "SELECT workspace FROM things_things WHERE thing = ?1 AND archived_at = ?2",
                params![&at, NOT_ARCHIVED],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)?;
        if thing_ws.as_deref() == Some(workspace.as_str()) {
            continue;
        }
        return Err(WorldError::OpenRefusal {
            workspace: workspace.clone(),
        });
    }

    let mut elev_stmt = tx
        .prepare("SELECT at FROM things_elevations WHERE party_key = ?1 AND archived_at = ?2")
        .map_err(map_sql_err)?;
    let mut elev_rows = elev_stmt
        .query(params![&agents_key, NOT_ARCHIVED])
        .map_err(map_sql_err)?;
    while let Some(row) = elev_rows.next().map_err(map_sql_err)? {
        let at: String = row.get(0).map_err(map_sql_err)?;
        if at != workspace.as_str() {
            return Err(WorldError::OpenRefusal {
                workspace: workspace.clone(),
            });
        }
    }
    Ok(())
}

fn ensure_workspace_live(tx: &Transaction<'_>, workspace: &WorkspaceId) -> Result<(), WorldError> {
    let archived: Option<i64> = tx
        .query_row(
            "SELECT archived_at FROM things_workspaces WHERE workspace = ?1",
            [workspace.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    match archived {
        None => Err(WorldError::NotFound {
            entity: "workspace",
            id: workspace.as_str().to_owned(),
        }),
        Some(a) if a != NOT_ARCHIVED => Err(WorldError::SessionNotLive {
            session: workspace.clone(),
        }),
        Some(_) => Ok(()),
    }
}

fn elevation_refusal(
    tx: &Transaction<'_>,
    cache: &WorldCache,
    at: &WorkspaceId,
    party: &Party,
    until_ms: i64,
    now_ms: i64,
) -> Result<(), WorldError> {
    if until_ms != NO_TIME && until_ms <= now_ms {
        return Err(WorldError::ElevationEnded);
    }
    ensure_workspace_live(tx, at)?;
    match party {
        Party::Agent { session } => ensure_workspace_live(tx, session),
        Party::Person { person } => {
            if !cache.persons.contains_key(person.as_str()) {
                return Err(WorldError::NotFound {
                    entity: "person",
                    id: person.as_str().to_owned(),
                });
            }
            Ok(())
        }
        Party::Group { group } => {
            let Some(rec) = cache.groups.get(group.as_str()) else {
                return Err(WorldError::NotFound {
                    entity: "group",
                    id: group.as_str().to_owned(),
                });
            };
            if !usable_at_tx(tx, at, &rec.managed_by)? {
                return Err(WorldError::GroupOutsideSubtree {
                    party_key: party_key(party),
                });
            }
            Ok(())
        }
    }
}

pub(crate) fn grant_elevation_tx(
    tx: &Transaction<'_>,
    cache: &WorldCache,
    args: GrantElevationArgs,
    now_ms: i64,
) -> Result<ElevationCommit, WorldError> {
    elevation_refusal(tx, cache, &args.at, &args.party, args.until_ms, now_ms)?;
    let key = party_key(&args.party);
    let party_json = serde_json::to_string(&args.party).map_err(map_json_err)?;
    tx.execute(
        "INSERT INTO things_elevations (at, party_key, party_json, reason, granted_at_ms, until_ms, archived_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(at, party_key) DO UPDATE SET
            party_json = excluded.party_json,
            reason = excluded.reason,
            granted_at_ms = excluded.granted_at_ms,
            until_ms = excluded.until_ms,
            archived_at = excluded.archived_at",
        params![
            args.at.as_str(),
            &key,
            &party_json,
            &args.reason,
            args.granted_at_ms,
            args.until_ms,
            NOT_ARCHIVED
        ],
    )
    .map_err(map_sql_err)?;

    let closed_session_private = match &args.party {
        Party::Agent { session } => close_outside(tx, session, &args.at)?,
        Party::Person { .. } | Party::Group { .. } => false,
    };

    Ok(ElevationCommit {
        elevation: ElevationRecord {
            at: args.at,
            party: args.party,
            party_key: key,
            reason: args.reason,
            granted_at_ms: args.granted_at_ms,
            until_ms: args.until_ms,
            archived_at: NOT_ARCHIVED,
        },
        closed_session_private,
    })
}

fn record_elevation_end(
    tx: &Transaction<'_>,
    ended: &ElevationRecord,
    end: &ElevationEndKind,
    seq: u64,
) -> Result<(), WorldError> {
    let Party::Agent { session } = &ended.party else {
        return Ok(());
    };
    let session_archived: Option<i64> = tx
        .query_row(
            "SELECT archived_at FROM things_workspaces WHERE workspace = ?1",
            [session.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    if session_archived != Some(NOT_ARCHIVED) {
        return Ok(());
    }
    let place_name: String = tx
        .query_row(
            "SELECT name FROM things_workspaces WHERE workspace = ?1",
            [ended.at.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?
        .unwrap_or_default();
    let end_json = serde_json::to_string(end).map_err(map_json_err)?;
    let id = format!("end-{}-{}-{}", ended.at, session, seq);
    tx.execute(
        "INSERT OR REPLACE INTO things_elevation_ends (id, session, at, place_name, end_json)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, session.as_str(), ended.at.as_str(), place_name, end_json],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

pub(crate) fn revoke_elevation_tx(
    tx: &Transaction<'_>,
    at: &WorkspaceId,
    party: &Party,
    by: Option<PrincipalId>,
    seq: u64,
) -> Result<Option<ElevationRecord>, WorldError> {
    let key = party_key(party);
    let existing = tx
        .query_row(
            "SELECT at, party_key, party_json, reason, granted_at_ms, until_ms, archived_at
             FROM things_elevations WHERE at = ?1 AND party_key = ?2",
            params![at.as_str(), &key],
            |r| Ok(row_to_elevation(r)),
        )
        .optional()
        .map_err(map_sql_err)?;
    let Some(existing) = existing.transpose()? else {
        return Ok(None);
    };
    if existing.archived_at != NOT_ARCHIVED {
        return Ok(None);
    }
    tx.execute(
        "DELETE FROM things_elevations WHERE at = ?1 AND party_key = ?2",
        params![at.as_str(), &key],
    )
    .map_err(map_sql_err)?;
    record_elevation_end(tx, &existing, &ElevationEndKind::TakenBack { by }, seq)?;
    Ok(Some(existing))
}

pub(crate) fn expire_elevations_tx(
    tx: &Transaction<'_>,
    now_ms: i64,
    seq_base: u64,
) -> Result<Vec<ElevationRecord>, WorldError> {
    let mut stmt = tx
        .prepare(
            "SELECT at, party_key, party_json, reason, granted_at_ms, until_ms, archived_at
             FROM things_elevations
             WHERE until_ms > ?1 AND until_ms <= ?2
             ORDER BY until_ms ASC",
        )
        .map_err(map_sql_err)?;
    let mut rows = stmt.query(params![NO_TIME, now_ms]).map_err(map_sql_err)?;
    let mut ended = Vec::new();
    while let Some(row) = rows.next().map_err(map_sql_err)? {
        ended.push(row_to_elevation(row)?);
    }
    drop(rows);
    drop(stmt);

    for (idx, rec) in ended.iter().enumerate() {
        tx.execute(
            "DELETE FROM things_elevations WHERE at = ?1 AND party_key = ?2",
            params![rec.at.as_str(), &rec.party_key],
        )
        .map_err(map_sql_err)?;
        record_elevation_end(tx, rec, &ElevationEndKind::Expired, seq_base + idx as u64)?;
    }
    Ok(ended)
}

pub(crate) fn place_of_at_tx(tx: &Transaction<'_>, at: &str) -> Result<Option<WorkspaceId>, WorldError> {
    let thing_ws: Option<String> = tx
        .query_row(
            "SELECT workspace FROM things_things WHERE thing = ?1 AND archived_at = ?2",
            params![at, NOT_ARCHIVED],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    if let Some(ws) = thing_ws {
        return WorkspaceId::try_from(ws)
            .map(Some)
            .map_err(|err| WorldError::Storage(err.to_string()));
    }
    let ws_exists: Option<String> = tx
        .query_row(
            "SELECT workspace FROM things_workspaces WHERE workspace = ?1 AND archived_at = ?2",
            params![at, NOT_ARCHIVED],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_sql_err)?;
    match ws_exists {
        Some(ws) => WorkspaceId::try_from(ws)
            .map(Some)
            .map_err(|err| WorldError::Storage(err.to_string())),
        None => Ok(None),
    }
}

fn role_row_refusal(
    tx: &Transaction<'_>,
    cache: &WorldCache,
    at: &str,
    place: &WorkspaceId,
    party: &Party,
) -> Result<(), WorldError> {
    if let Party::Group { group } = party
        && let Some(rec) = cache.groups.get(group.as_str())
        && !usable_at_tx(tx, place, &rec.managed_by)?
    {
        return Err(WorldError::GroupOutsideSubtree {
            party_key: party_key(party),
        });
    }
    if let Party::Person { person } = party
        && cache.persons.get(person.as_str()).is_some_and(|p| p.owner)
        && cache.workspaces.get(at).is_some_and(|ws| ws.parent.is_none())
    {
        return Err(WorldError::OwnerRowRefusal {
            party_key: party_key(party),
        });
    }
    Ok(())
}

fn extras_refusal(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    at: &str,
    place: &WorkspaceId,
    party: &Party,
    extras: &[String],
) -> Result<(), WorldError> {
    if extras.is_empty() {
        return Ok(());
    }
    let key = party_key(party);
    let mut allowed: BTreeSet<String> = cache
        .roles_by_at
        .get(at)
        .and_then(|m| m.get(&key))
        .map_or_default(|row| row.extras.iter().cloned().collect());
    let thing_opt = if at == place.as_str() {
        None
    } else {
        ThingId::try_from(at).ok()
    };
    let audience = match party {
        Party::Agent { .. } => Audience::Agents,
        Party::Person { .. } | Party::Group { .. } => Audience::People,
    };
    for role in offered_roles_at(cache, kinds, place, thing_opt.as_ref(), audience) {
        allowed.insert(role.name);
    }
    let mut seen = BTreeSet::new();
    for extra in extras {
        if !allowed.contains(extra) || !seen.insert(extra.clone()) {
            return Err(WorldError::RoleUnknown { extra: extra.clone() });
        }
    }
    Ok(())
}

pub(crate) fn set_role_tx(
    tx: &Transaction<'_>,
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    args: SetRoleArgs,
    skip_owner_check: bool,
) -> Result<RoleCommit, WorldError> {
    let Some(place) = place_of_at_tx(tx, &args.at)? else {
        return Err(WorldError::NotFound {
            entity: "place_or_thing",
            id: args.at,
        });
    };
    if !skip_owner_check {
        role_row_refusal(tx, cache, &args.at, &place, &args.party)?;
    }
    extras_refusal(cache, kinds, &args.at, &place, &args.party, &args.extras)?;

    let key = party_key(&args.party);
    let party_json = serde_json::to_string(&args.party).map_err(map_json_err)?;
    let extras_json = serde_json::to_string(&args.extras).map_err(map_json_err)?;
    let source_json = serde_json::to_string(&args.source).map_err(map_json_err)?;

    tx.execute(
        "INSERT INTO things_roles (at, party_key, party_json, role, extras_json, source_json, archived_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(at, party_key) DO UPDATE SET
            party_json = excluded.party_json,
            role = excluded.role,
            extras_json = excluded.extras_json,
            source_json = excluded.source_json,
            archived_at = excluded.archived_at",
        params![
            &args.at,
            &key,
            &party_json,
            args.role.as_str(),
            &extras_json,
            &source_json,
            NOT_ARCHIVED
        ],
    )
    .map_err(map_sql_err)?;

    let closed_session_private = match &args.party {
        Party::Agent { session } if args.role != Role::None => close_outside(tx, session, &place)?,
        _ => false,
    };
    Ok(RoleCommit { closed_session_private })
}

pub(crate) fn remove_role_tx(tx: &Transaction<'_>, at: &str, party: &Party) -> Result<bool, WorldError> {
    let key = party_key(party);
    let rows = tx
        .execute(
            "DELETE FROM things_roles WHERE at = ?1 AND party_key = ?2 AND archived_at = ?3",
            params![at, &key, NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;
    Ok(rows > 0)
}

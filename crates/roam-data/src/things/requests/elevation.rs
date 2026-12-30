//! Elevation ask/grant path validation (`request-elevation.ts`) and session elevations dock (`session-elevations.ts`).

use crate::things::cache::WorldCache;
use crate::things::elevations::{GrantElevationArgs, grant_elevation_tx};
use crate::things::requests::contract::{AddresseeReply, RequestError};
use crate::things::requests::forms::ASK_ELEVATION_TYPE;
use crate::things::requests::schema::{StoredRequestRow, req_sql_err};
use crate::things::role_at::role_at;
use roam_core::id::{PrincipalId, WorkspaceId};
use roam_core::ports::access::Role;
use roam_core::world::{Caller, KindRegistry, NO_TIME, Party, party_key};
use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};

/// Renewal hint written by the store onto a new elevation ask (`ElevationInput`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElevationRenewal {
    pub lasted_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElevationInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewal: Option<ElevationRenewal>,
}

/// Approved elevation answer: target workspace on the session's path and expiry timestamp (`NO_TIME` = until revoked).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElevationAnswer {
    pub workspace: WorkspaceId,
    pub until: i64,
}

/// Row returned by `session_elevations` for a session's dock (`AgentElevation`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentElevationRow {
    pub at: WorkspaceId,
    pub place: String,
    pub until_ms: i64,
    pub reason: String,
    pub take_back: bool,
}

/// Refuses an elevation ask at a place that is not the live asking session or a live workspace above it (`elevationAskPath`).
pub(crate) fn elevation_ask_path(
    cache: &WorldCache,
    session: &WorkspaceId,
    workspace: &WorkspaceId,
) -> Result<(), RequestError> {
    if !on_session_path(cache, session, workspace) {
        return Err(RequestError::InvalidArgs(
            "an elevation is asked at the asking session or a workspace above it".to_owned(),
        ));
    }
    Ok(())
}

/// Refuses an elevation grant at `chosen` unless it is `asked` or a live workspace strictly between
/// `asked` and `session` (`elevationGrantPath`).
pub(crate) fn elevation_grant_path(
    cache: &WorldCache,
    session: &WorkspaceId,
    asked: &WorkspaceId,
    chosen: &WorkspaceId,
) -> Result<(), RequestError> {
    if !on_session_path(cache, session, asked) || !on_session_path(cache, session, chosen) {
        return Err(RequestError::InvalidArgs(
            "an elevation is granted at the asked place or one between it and the session".to_owned(),
        ));
    }
    if !is_at_or_below(cache, chosen, asked) {
        return Err(RequestError::InvalidArgs(
            "an elevation is granted at the asked place or one between it and the session".to_owned(),
        ));
    }
    Ok(())
}

fn on_session_path(cache: &WorldCache, session: &WorkspaceId, target: &WorkspaceId) -> bool {
    let Some(sess_rec) = cache.workspaces.get(session.as_str()) else {
        return false;
    };
    if !sess_rec.is_session || !is_live_chain(cache, session) {
        return false;
    }
    is_at_or_below(cache, session, target)
}

fn is_live_chain(cache: &WorldCache, start: &WorkspaceId) -> bool {
    let mut cursor = Some(start.as_str());
    let limit = cache.workspaces.len().saturating_add(1);
    let mut hops = 0usize;
    while let Some(at) = cursor {
        if hops >= limit {
            return false;
        }
        let Some(rec) = cache.workspaces.get(at) else {
            return false;
        };
        hops += 1;
        cursor = rec.parent.as_ref().map(WorkspaceId::as_str);
    }
    true
}

fn is_at_or_below(cache: &WorldCache, lower: &WorkspaceId, upper: &WorkspaceId) -> bool {
    let mut cursor = Some(lower.as_str());
    let limit = cache.workspaces.len().saturating_add(1);
    let mut hops = 0usize;
    while let Some(at) = cursor {
        if at == upper.as_str() {
            return true;
        }
        if hops >= limit {
            return false;
        }
        hops += 1;
        cursor = cache
            .workspaces
            .get(at)
            .and_then(|rec| rec.parent.as_ref().map(WorkspaceId::as_str));
    }
    false
}

/// Lists the live elevations of `session`'s agents for a reader present in `session` (`sessionElevations`).
/// Place names are masked to `""` when `asker` is not present at `at`; `take_back` requires `Admin` (Share) at `at`.
pub(crate) fn session_elevations(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    session: &WorkspaceId,
    asker: &Caller,
) -> Vec<AgentElevationRow> {
    if role_at(cache, kinds, asker, session).role == Role::None {
        return Vec::new();
    }
    let records: Vec<_> = {
        let key = party_key(&Party::Agent {
            session: session.clone(),
        });
        cache
            .elevations_by_party
            .get(&key)
            .map_or_else(Vec::new, |m| m.values().cloned().collect())
    };
    let mut rows = Vec::with_capacity(records.len());
    for rec in records {
        let Some(ws_name) = cache.workspaces.get(rec.at.as_str()).map(|w| w.name.clone()) else {
            continue;
        };
        let asker_role = role_at(cache, kinds, asker, &rec.at).role;
        rows.push(AgentElevationRow {
            at: rec.at,
            place: if asker_role != Role::None {
                ws_name
            } else {
                String::new()
            },
            until_ms: rec.until_ms,
            reason: rec.reason,
            take_back: asker_role == Role::Admin,
        });
    }
    rows.sort_by(|a, b| a.at.cmp(&b.at));
    rows
}

pub(crate) struct ElevationApprovalCtx<'a> {
    pub row: &'a StoredRequestRow,
    pub person: &'a PrincipalId,
    pub reply: &'a AddresseeReply,
    pub now_ms: i64,
}

/// Atomically grants an approved session elevation and triggers PR-11's `close_outside` (`Private`) inside `tx`.
pub(crate) fn maybe_grant_elevation_tx(
    tx: &Transaction<'_>,
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    ctx: &ElevationApprovalCtx<'_>,
) -> Result<bool, RequestError> {
    if ctx.row.request_type != ASK_ELEVATION_TYPE {
        return Ok(false);
    }
    let Party::Agent { ref session } = ctx.row.by else {
        return Ok(false);
    };
    let AddresseeReply::Answer { value, .. } = ctx.reply else {
        return Ok(false);
    };
    let grant: ElevationAnswer = serde_json::from_value(value.clone())
        .map_err(|e| RequestError::InvalidArgs(format!("invalid elevation answer: {e}")))?;
    let caller = Caller::Person {
        person: ctx.person.clone(),
    };
    if role_at(cache, kinds, &caller, &grant.workspace).role != Role::Admin {
        return Err(RequestError::Forbidden(format!(
            "approver lacks Share at {}",
            grant.workspace
        )));
    }
    elevation_grant_path(cache, session, &ctx.row.workspace, &grant.workspace)?;
    let _ = grant_elevation_tx(
        tx,
        cache,
        GrantElevationArgs {
            at: grant.workspace.clone(),
            party: Party::Agent {
                session: session.clone(),
            },
            reason: ctx.row.why.clone(),
            granted_at_ms: ctx.now_ms,
            until_ms: grant.until,
        },
        ctx.now_ms,
    )
    .map_err(RequestError::World)?;
    let lasted_ms = if grant.until == NO_TIME {
        0
    } else {
        grant.until.saturating_sub(ctx.now_ms).max(0)
    };
    tx.execute(
        "INSERT INTO things_elevation_approvals (session, request, workspace, lasted_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(session) DO UPDATE SET
            request = excluded.request,
            workspace = excluded.workspace,
            lasted_ms = excluded.lasted_ms",
        params![
            session.as_str(),
            ctx.row.request.as_str(),
            grant.workspace.as_str(),
            lasted_ms
        ],
    )
    .map_err(req_sql_err)?;
    Ok(true)
}

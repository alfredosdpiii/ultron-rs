//! Request creation, electorate freezing, open-key deduplication, and elevation invocation receipts.

use crate::things::cache::WorldCache;
use crate::things::requests::contract::{RequestError, RequestId, RequestStatus, SessionRequestReceipt};
use crate::things::requests::elevation::{ElevationInput, ElevationRenewal};
use crate::things::requests::forms::RequestTypeDef;
use crate::things::requests::lifecycle::{LifecycleCtx, expire_one_tx};
use crate::things::requests::rules::RequestRule;
use crate::things::requests::schema::{
    encode_rung, encode_tally, load_open_by_key, load_request, req_json_err, req_sql_err,
};
use crate::things::requests::store::RaiseRequestArgs;
use crate::things::role_at::{ordinary_person_role_at, role_at, walk_of};
use roam_core::access::{Rung, WalkStep, reaches};
use roam_core::id::{PrincipalId, WorkspaceId};
use roam_core::world::{Caller, KindRegistry, Party, party_key};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;
use std::collections::BTreeMap;

const REFUSED_RECIPIENTS: &str = "One or more recipients may not answer this request.";

/// Validates live workspace/asker preconditions and lifetime bounds before electorate freezing.
pub(crate) fn validate_raise_preconditions(
    cache: &WorldCache,
    kinds: &KindRegistry,
    type_def: &RequestTypeDef,
    args: &RaiseRequestArgs,
) -> Result<Vec<WalkStep>, RequestError> {
    let path = walk_of(cache, kinds, &args.workspace)
        .ok_or_else(|| RequestError::InvalidArgs(format!("workspace {} is not live", args.workspace)))?;
    if args.lifetime_ms.is_some_and(|ms| ms <= 0 || ms > type_def.lifetime_ms) {
        return Err(RequestError::InvalidArgs(
            "request lifetime exceeds the type's limit".to_owned(),
        ));
    }
    match &args.by {
        Party::Person { person } if !cache.persons.contains_key(person.as_str()) => Err(RequestError::InvalidArgs(
            format!("asker {person} is no longer a person here"),
        )),
        Party::Agent { session } if walk_of(cache, kinds, session).is_none() => Err(RequestError::InvalidArgs(
            format!("asking session {session} is unavailable"),
        )),
        _ => Ok(path),
    }
}

/// Validates rule constraints against the resolved recipient count.
pub(crate) fn validate_rule_for_electorate(
    type_def: &RequestTypeDef,
    args: &RaiseRequestArgs,
    electorate_len: usize,
) -> Result<(), RequestError> {
    let rule = args.rule.as_ref().unwrap_or(&type_def.default_rule);
    if matches!(rule, RequestRule::Quorum { needs } if *needs == 0 || *needs > electorate_len) {
        return Err(RequestError::InvalidArgs(
            "quorum exceeds the number of addressees".to_owned(),
        ));
    }
    Ok(())
}

/// Validates preconditions, freezes eligible addressees, and checks quorum bounds.
pub(crate) fn resolve_recipients(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    type_def: &RequestTypeDef,
    args: &RaiseRequestArgs,
) -> Result<Vec<PrincipalId>, RequestError> {
    let path = validate_raise_preconditions(cache, kinds, type_def, args)?;
    let chosen = freeze_recipients(cache, kinds, type_def, args, &path)?;
    validate_rule_for_electorate(type_def, args, chosen.len())?;
    Ok(chosen)
}

fn freeze_recipients(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    type_def: &RequestTypeDef,
    args: &RaiseRequestArgs,
    path: &[WalkStep],
) -> Result<Vec<PrincipalId>, RequestError> {
    let explicit = args.to.is_some();
    let mut ordinary = Vec::new();
    let mut fallback = Vec::new();
    for person in recipient_candidates(cache, &args.to) {
        if !is_candidate_eligible(cache, kinds, type_def, args, &person) {
            if explicit {
                return Err(RequestError::InvalidArgs(REFUSED_RECIPIENTS.to_owned()));
            }
            continue;
        }
        if is_fallback_owner(cache, path, type_def.at_least, explicit, &person) {
            fallback.push(person);
        } else {
            ordinary.push(person);
        }
    }
    if explicit && !ordinary.is_empty() && !fallback.is_empty() {
        return Err(RequestError::InvalidArgs(REFUSED_RECIPIENTS.to_owned()));
    }
    let mut chosen = if ordinary.is_empty() { fallback } else { ordinary };
    chosen.sort();
    chosen.dedup();
    if chosen.is_empty() {
        return Err(RequestError::InvalidArgs(
            "no eligible addressees for request".to_owned(),
        ));
    }
    Ok(chosen)
}

fn recipient_candidates(cache: &WorldCache, explicit: &Option<Vec<PrincipalId>>) -> Vec<PrincipalId> {
    match explicit {
        Some(list) => list.clone(),
        None => cache
            .persons
            .keys()
            .filter_map(|p| PrincipalId::try_from(p.as_str()).ok())
            .collect(),
    }
}

fn is_candidate_eligible(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    type_def: &RequestTypeDef,
    args: &RaiseRequestArgs,
    person: &PrincipalId,
) -> bool {
    if !cache.persons.contains_key(person.as_str()) || args.by == (Party::Person { person: person.clone() }) {
        return false;
    }
    let caller = Caller::Person { person: person.clone() };
    Rung::from_role(role_at(cache, kinds, &caller, &args.workspace).role).is_some_and(|r| reaches(r, type_def.at_least))
}

fn is_fallback_owner(
    cache: &WorldCache,
    path: &[WalkStep],
    at_least: Rung,
    explicit: bool,
    person: &PrincipalId,
) -> bool {
    if !cache.persons.get(person.as_str()).is_some_and(|p| p.owner) {
        return false;
    }
    let role = ordinary_person_role_at(cache, path, person);
    !Rung::from_role(role).is_some_and(|rung| explicit || reaches(rung, at_least))
}

/// Bundled context for inserting or joining an open request inside a SQLite transaction.
pub(crate) struct InsertRequestCtx<'a> {
    pub cache: &'a WorldCache,
    pub types: &'a BTreeMap<String, RequestTypeDef>,
    pub type_def: &'a RequestTypeDef,
    pub args: &'a RaiseRequestArgs,
    pub recipients: &'a [PrincipalId],
    pub req_id: &'a RequestId,
}

/// Inserts a new request or joins an unexpired matching open request on `(by_key, workspace, type, dedup_key)`.
pub(crate) fn insert_or_join_tx(
    tx: &Transaction<'_>,
    ctx: &InsertRequestCtx<'_>,
) -> Result<(RequestId, RequestStatus), RequestError> {
    let bkey = party_key(&ctx.args.by);
    let dkey = ctx.args.dedup_key.as_deref().unwrap_or("");
    if !dkey.is_empty()
        && let Some(open) = load_open_by_key(tx, &bkey, &ctx.args.workspace, &ctx.type_def.name, dkey)?
    {
        if open.expires_at_ms > ctx.args.now_ms {
            return Ok((open.request, RequestStatus::Open));
        }
        let lc = LifecycleCtx {
            cache: ctx.cache,
            types: ctx.types,
            now_ms: ctx.args.now_ms,
        };
        let _ = expire_one_tx(tx, &lc, &open.request)?;
    }
    write_request_row_tx(tx, ctx.type_def, ctx.args, ctx.req_id)?;
    write_addressees_tx(tx, ctx.req_id, &ctx.args.by, ctx.recipients)?;
    Ok((ctx.req_id.clone(), RequestStatus::Open))
}

fn write_request_row_tx(
    tx: &Transaction<'_>,
    type_def: &RequestTypeDef,
    args: &RaiseRequestArgs,
    req_id: &RequestId,
) -> Result<(), RequestError> {
    let rule = args.rule.clone().unwrap_or_else(|| type_def.default_rule.clone());
    let expires_at = args
        .now_ms
        .saturating_add(args.lifetime_ms.unwrap_or(type_def.lifetime_ms).max(1));
    let session = match &args.by {
        Party::Agent { session } => Some(session.as_str()),
        _ => None,
    };
    let origin_json = args
        .origin
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(req_json_err)?;
    tx.execute(
        "INSERT INTO things_requests (
            request, workspace, session, attention_at, request_type, version,
            input_json, why, by_json, by_key, dedup_key, origin_json, rule_json,
            at_least, tally, raised_at_ms, expires_at_ms, closed_at_ms, outcome_json,
            removed_count, notice
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, 0, NULL, 0, ?18)",
        params![
            req_id.as_str(),
            args.workspace.as_str(),
            session,
            session.unwrap_or(args.workspace.as_str()),
            &type_def.name,
            i64::try_from(type_def.version).unwrap_or(1),
            serde_json::to_string(&args.input).map_err(req_json_err)?,
            &args.why,
            serde_json::to_string(&args.by).map_err(req_json_err)?,
            party_key(&args.by),
            args.dedup_key.as_deref().unwrap_or(""),
            origin_json.as_deref(),
            serde_json::to_string(&rule).map_err(req_json_err)?,
            encode_rung(type_def.at_least),
            encode_tally(type_def.tally),
            args.now_ms,
            expires_at,
            i64::from(type_def.notice),
        ],
    )
    .map_err(req_sql_err)?;
    Ok(())
}

fn write_addressees_tx(
    tx: &Transaction<'_>,
    req_id: &RequestId,
    by: &Party,
    recipients: &[PrincipalId],
) -> Result<(), RequestError> {
    for person in recipients {
        tx.execute(
            "INSERT INTO things_request_addressees (request, person, eligible, closed, reply_json, responded_at_ms)
             VALUES (?1, ?2, 1, 0, NULL, NULL)",
            params![req_id.as_str(), person.as_str()],
        )
        .map_err(req_sql_err)?;
    }
    if let Party::Person { person } = by
        && !recipients.contains(person)
    {
        tx.execute(
            "INSERT INTO things_request_addressees (request, person, eligible, closed, reply_json, responded_at_ms)
             VALUES (?1, ?2, 0, 0, NULL, NULL)",
            params![req_id.as_str(), person.as_str()],
        )
        .map_err(req_sql_err)?;
    }
    Ok(())
}

pub(crate) fn lookup_invocation_receipt(
    conn: &Connection,
    session: &WorkspaceId,
    workspace: &WorkspaceId,
    invocation: &str,
) -> Result<Option<SessionRequestReceipt>, RequestError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT request FROM things_role_request_invocations
             WHERE session = ?1 AND workspace = ?2 AND role = 'admin' AND invocation = ?3",
            params![session.as_str(), workspace.as_str(), invocation],
            |r| r.get(0),
        )
        .optional()
        .map_err(req_sql_err)?;
    let Some(req_str) = found else {
        return Ok(None);
    };
    let req_id = RequestId::parse(req_str)?;
    let status = load_request(conn, &req_id)?
        .and_then(|r| r.outcome.map(|o| o.status()))
        .unwrap_or(RequestStatus::Open);
    Ok(Some(SessionRequestReceipt {
        request: req_id,
        status,
    }))
}

pub(crate) fn build_elevation_input_tx(tx: &Transaction<'_>, session: &WorkspaceId) -> Result<Value, RequestError> {
    let last: Option<(String, i64)> = tx
        .query_row(
            "SELECT workspace, lasted_ms FROM things_elevation_approvals WHERE session = ?1",
            [session.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(req_sql_err)?;
    let input = match last {
        Some((ws_raw, lasted_ms)) => ElevationInput {
            renewal: Some(ElevationRenewal {
                lasted_ms,
                workspace: WorkspaceId::try_from(ws_raw).ok(),
            }),
        },
        None => ElevationInput::default(),
    };
    serde_json::to_value(input).map_err(req_json_err)
}

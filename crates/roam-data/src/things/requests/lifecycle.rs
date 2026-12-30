//! Request deadlines, departing workspace/person cleanup, inbox queries, and outcome assembly.

use crate::things::cache::WorldCache;
use crate::things::requests::contract::{
    AddresseeReply, CloseWhy, RequestAnswerRecord, RequestDeadline, RequestError, RequestId, RequestOutcome,
    RequestView,
};

use crate::things::requests::forms::RequestTypeDef;
use crate::things::requests::rules::{RequestResponse, RequestRule, RequestTally, RuleDecision, resolve_request};
use crate::things::requests::schema::{
    StoredAddresseeRow, StoredRequestRow, load_addressees, load_request, req_sql_err, settle_request_tx,
};
use crate::things::role_at::role_at;
use roam_core::access::reaches;
use roam_core::id::{PrincipalId, WorkspaceId};
use roam_core::world::{Caller, KindRegistry, NO_TIME, Party, party_key};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::{BTreeMap, BTreeSet};

/// Context shared across request lifecycle transitions (`expire`, `departing`).
pub(crate) struct LifecycleCtx<'a> {
    pub cache: &'a WorldCache,
    pub types: &'a BTreeMap<String, RequestTypeDef>,
    pub now_ms: i64,
}

/// Evaluates whether `person` currently holds live authority to answer `row` (`mayAnswer`).
pub(crate) fn may_answer(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    row: &StoredRequestRow,
    person: &PrincipalId,
) -> bool {
    let caller = Caller::Person { person: person.clone() };
    let role = role_at(cache, kinds, &caller, &row.workspace).role;
    roam_core::access::Rung::from_role(role).is_some_and(|r| reaches(r, row.at_least))
}

/// Builds a `RequestTally` from stored addressees.
pub(crate) fn tally_of(row: &StoredRequestRow, members: &[StoredAddresseeRow], expired: bool) -> RequestTally {
    let mut addressees = Vec::new();
    let mut responses = Vec::new();
    for m in members {
        if !m.eligible {
            continue;
        }
        addressees.push(m.person.clone());
        match &m.reply {
            Some(AddresseeReply::Answer { value, .. }) => responses.push(RequestResponse::Answer {
                person: m.person.clone(),
                answer: value.clone(),
            }),
            Some(AddresseeReply::Decline { why }) => responses.push(RequestResponse::Decline {
                person: m.person.clone(),
                why: why.clone(),
            }),
            None => {}
        }
    }
    RequestTally {
        addressees,
        removed: row.removed_count,
        responses,
        expired,
    }
}

/// Applies built-in or custom rule to `tally`.
pub(crate) fn decide_request(
    type_def: Option<&RequestTypeDef>,
    row: &StoredRequestRow,
    tally: &RequestTally,
) -> Option<RuleDecision> {
    if row.rule == RequestRule::Custom {
        let custom = type_def?.custom_rule.as_ref()?;
        return custom(&row.input, tally).map(|result| RuleDecision::Resolved { result });
    }
    resolve_request(&row.rule, tally)
}

/// Collects settled answer records with display names from `cache`.
pub(crate) fn settled_answers(cache: &WorldCache, members: &[StoredAddresseeRow]) -> Vec<RequestAnswerRecord> {
    let mut out = Vec::new();
    for m in members {
        if !m.eligible {
            continue;
        }
        if let Some(AddresseeReply::Answer { value, .. }) = &m.reply {
            let name = cache
                .persons
                .get(m.person.as_str())
                .map_or_else(|| "Person".to_owned(), |p| p.name.clone());
            out.push(RequestAnswerRecord {
                person: m.person.clone(),
                name,
                at_ms: m.responded_at_ms.unwrap_or(0),
                answer: value.clone(),
            });
        }
    }
    out
}

/// Converts a `RuleDecision` into a stamped `RequestOutcome`.
pub(crate) fn outcome_from_decision(
    cache: &WorldCache,
    request: &RequestId,
    at_ms: i64,
    decision: RuleDecision,
    members: &[StoredAddresseeRow],
) -> RequestOutcome {
    match decision {
        RuleDecision::Resolved { result } => RequestOutcome::Resolved {
            request: request.clone(),
            at_ms,
            result,
            answers: settled_answers(cache, members),
        },
        RuleDecision::Declined { by, why } => RequestOutcome::Declined {
            request: request.clone(),
            at_ms,
            by,
            why,
        },
    }
}

/// Builds a `RequestView` from a stored row and its addressee list.
pub(crate) fn view_of(row: StoredRequestRow, members: &[StoredAddresseeRow]) -> RequestView {
    let addressees: Vec<PrincipalId> = members
        .iter()
        .filter(|m| m.eligible)
        .map(|m| m.person.clone())
        .collect();
    let answered_count = members
        .iter()
        .filter(|m| m.eligible && matches!(m.reply, Some(AddresseeReply::Answer { .. })))
        .count();
    let declined_count = members
        .iter()
        .filter(|m| m.eligible && matches!(m.reply, Some(AddresseeReply::Decline { .. })))
        .count();
    RequestView {
        request: row.request,
        workspace: row.workspace,
        session: row.session,
        request_type: row.request_type,
        version: row.version,
        input: row.input,
        why: row.why,
        by: row.by,
        rule: row.rule,
        raised_at_ms: row.raised_at_ms,
        expires_at_ms: row.expires_at_ms,
        closed_at_ms: row.closed_at_ms,
        outcome: row.outcome,
        addressees,
        answered_count,
        declined_count,
    }
}

/// Reads the earliest open request deadline (`deadline`).
pub(crate) fn next_deadline_query(conn: &Connection) -> Result<Option<RequestDeadline>, RequestError> {
    let raw: Option<(String, i64)> = conn
        .query_row(
            "SELECT request, expires_at_ms FROM things_requests
             WHERE closed_at_ms = ?1
             ORDER BY expires_at_ms ASC, request ASC LIMIT 1",
            [NO_TIME],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(req_sql_err)?;
    match raw {
        Some((req, at_ms)) => Ok(Some(RequestDeadline {
            request: RequestId::parse(req)?,
            at_ms,
        })),
        None => Ok(None),
    }
}

/// Expires a single open request inside `tx` if `expires_at_ms <= ctx.now_ms`.
pub(crate) fn expire_one_tx(
    tx: &Transaction<'_>,
    ctx: &LifecycleCtx<'_>,
    request: &RequestId,
) -> Result<Option<RequestOutcome>, RequestError> {
    let Some(row) = load_request(tx, request)? else {
        return Ok(None);
    };
    if row.outcome.is_some() || row.expires_at_ms > ctx.now_ms {
        return Ok(None);
    }
    let members = load_addressees(tx, request)?;
    let tally = tally_of(&row, &members, true);
    let decision = (row.rule == RequestRule::Custom)
        .then(|| decide_request(ctx.types.get(&row.request_type), &row, &tally))
        .flatten();
    let outcome = match decision {
        Some(dec) => outcome_from_decision(ctx.cache, request, ctx.now_ms, dec, &members),
        None => RequestOutcome::Expired {
            request: request.clone(),
            at_ms: ctx.now_ms,
            answers: settled_answers(ctx.cache, &members),
        },
    };
    settle_request_tx(tx, request, &outcome)?;
    Ok(Some(outcome))
}

/// Handles departing workspaces and persons atomically (`departing` in `request-store.ts`).
pub(crate) fn apply_departing_tx(
    tx: &Transaction<'_>,
    ctx: &LifecycleCtx<'_>,
    workspaces: &BTreeSet<WorkspaceId>,
    people: &[PrincipalId],
) -> Result<usize, RequestError> {
    let mut closings: BTreeMap<RequestId, CloseWhy> = BTreeMap::new();
    let mut removals: BTreeMap<RequestId, BTreeSet<PrincipalId>> = BTreeMap::new();
    collect_departing_workspaces(tx, workspaces, &mut closings)?;
    collect_departing_people(tx, people, &mut closings, &mut removals)?;

    let affected: BTreeSet<RequestId> = closings.keys().chain(removals.keys()).cloned().collect();
    let mut settled = 0usize;
    for req_id in affected {
        if settle_departing_one(tx, ctx, &req_id, closings.get(&req_id).copied(), removals.get(&req_id))? {
            settled += 1;
        }
    }
    Ok(settled)
}

fn collect_departing_workspaces(
    tx: &Transaction<'_>,
    workspaces: &BTreeSet<WorkspaceId>,
    closings: &mut BTreeMap<RequestId, CloseWhy>,
) -> Result<(), RequestError> {
    for ws in workspaces {
        for req_id in query_ids_by(
            tx,
            "SELECT request FROM things_requests WHERE workspace = ?1 AND closed_at_ms = 0",
            ws.as_str(),
        )? {
            closings.insert(req_id, CloseWhy::PlaceGone);
        }
        // Asker leaving wins even when the request's workspace is in the same departing subtree.
        for req_id in query_ids_by(
            tx,
            "SELECT request FROM things_requests WHERE session = ?1 AND closed_at_ms = 0",
            ws.as_str(),
        )? {
            closings.insert(req_id, CloseWhy::AskerGone);
        }
    }
    Ok(())
}

fn collect_departing_people(
    tx: &Transaction<'_>,
    people: &[PrincipalId],
    closings: &mut BTreeMap<RequestId, CloseWhy>,
    removals: &mut BTreeMap<RequestId, BTreeSet<PrincipalId>>,
) -> Result<(), RequestError> {
    for person in people {
        let bkey = party_key(&Party::Person { person: person.clone() });
        for req_id in query_ids_by(
            tx,
            "SELECT request FROM things_requests WHERE by_key = ?1 AND closed_at_ms = 0",
            &bkey,
        )? {
            closings.insert(req_id, CloseWhy::AskerGone);
        }
        for req_id in query_ids_by(
            tx,
            "SELECT request FROM things_request_addressees WHERE person = ?1",
            person.as_str(),
        )? {
            removals.entry(req_id).or_default().insert(person.clone());
        }
    }
    Ok(())
}

fn query_ids_by(conn: &Connection, sql: &str, key: &str) -> Result<Vec<RequestId>, RequestError> {
    let mut stmt = conn.prepare(sql).map_err(req_sql_err)?;
    let rows = stmt.query_map([key], |r| r.get::<_, String>(0)).map_err(req_sql_err)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(RequestId::parse(item.map_err(req_sql_err)?)?);
    }
    Ok(out)
}

fn settle_departing_one(
    tx: &Transaction<'_>,
    ctx: &LifecycleCtx<'_>,
    req_id: &RequestId,
    close_why: Option<CloseWhy>,
    removed_people: Option<&BTreeSet<PrincipalId>>,
) -> Result<bool, RequestError> {
    let Some(mut row) = load_request(tx, req_id)? else {
        return Ok(false);
    };
    let removed_eligible = match removed_people {
        Some(gone) => delete_removed_addressees(tx, req_id, gone)?,
        None => 0,
    };
    if row.outcome.is_some() {
        return Ok(false);
    }
    if removed_eligible > 0 {
        row.removed_count = row.removed_count.saturating_add(removed_eligible);
        let count_i64 = i64::try_from(row.removed_count).unwrap_or(i64::MAX);
        tx.execute(
            "UPDATE things_requests SET removed_count = ?1 WHERE request = ?2",
            params![count_i64, req_id.as_str()],
        )
        .map_err(req_sql_err)?;
    }

    let survivors = load_addressees(tx, req_id)?;
    let Some(outcome) = departing_outcome(ctx, &row, &survivors, close_why, removed_eligible) else {
        return Ok(false);
    };
    settle_request_tx(tx, req_id, &outcome)?;
    Ok(true)
}

fn departing_outcome(
    ctx: &LifecycleCtx<'_>,
    row: &StoredRequestRow,
    survivors: &[StoredAddresseeRow],
    close_why: Option<CloseWhy>,
    removed_eligible: usize,
) -> Option<RequestOutcome> {
    if let Some(why) = close_why {
        return Some(RequestOutcome::Closed {
            request: row.request.clone(),
            at_ms: ctx.now_ms,
            why,
        });
    }
    if !survivors.iter().any(|m| m.eligible) {
        return Some(RequestOutcome::Closed {
            request: row.request.clone(),
            at_ms: ctx.now_ms,
            why: CloseWhy::NoAddressees,
        });
    }
    if removed_eligible > 0 && row.rule != RequestRule::First && row.expires_at_ms > ctx.now_ms {
        let tally = tally_of(row, survivors, false);
        return decide_request(ctx.types.get(&row.request_type), row, &tally)
            .map(|dec| outcome_from_decision(ctx.cache, &row.request, ctx.now_ms, dec, survivors));
    }
    None
}

fn delete_removed_addressees(
    tx: &Transaction<'_>,
    req_id: &RequestId,
    gone: &BTreeSet<PrincipalId>,
) -> Result<usize, RequestError> {
    let mut removed_eligible = 0usize;
    for m in load_addressees(tx, req_id)? {
        if gone.contains(&m.person) {
            if m.eligible {
                removed_eligible += 1;
            }
            tx.execute(
                "DELETE FROM things_request_addressees WHERE request = ?1 AND person = ?2",
                params![req_id.as_str(), m.person.as_str()],
            )
            .map_err(req_sql_err)?;
        }
    }
    Ok(removed_eligible)
}

/// Clears all requests belonging to `workspace` or asked by session `workspace` (`clearWorkspace`).
pub(crate) fn clear_workspace_tx(tx: &Transaction<'_>, workspace: &WorkspaceId) -> Result<usize, RequestError> {
    tx.execute(
        "DELETE FROM things_elevation_approvals WHERE session = ?1",
        [workspace.as_str()],
    )
    .map_err(req_sql_err)?;
    let mut gone: BTreeSet<String> = BTreeSet::new();
    for sql in [
        "SELECT request FROM things_requests WHERE workspace = ?1",
        "SELECT request FROM things_requests WHERE session = ?1",
    ] {
        for id in query_ids_by(tx, sql, workspace.as_str())? {
            gone.insert(id.as_str().to_owned());
        }
    }
    for req in &gone {
        for tbl in [
            "things_request_addressees",
            "things_role_request_invocations",
            "things_request_conversations",
            "things_request_waiters",
            "things_requests",
        ] {
            let sql = format!("DELETE FROM {tbl} WHERE request = ?1");
            tx.execute(&sql, [req]).map_err(req_sql_err)?;
        }
    }
    Ok(gone.len())
}

/// Lists one page of open or closed requests for `person`, newest first.
pub(crate) fn inbox_page_query(
    conn: &Connection,
    person: &PrincipalId,
    closed: bool,
    after: Option<&RequestId>,
    limit: usize,
) -> Result<Vec<RequestView>, RequestError> {
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn
        .prepare(
            "SELECT request FROM things_request_addressees
             WHERE person = ?1 AND closed = ?2 AND (?3 IS NULL OR request < ?3)
             ORDER BY request DESC LIMIT ?4",
        )
        .map_err(req_sql_err)?;
    let rows = stmt
        .query_map(
            params![
                person.as_str(),
                i64::from(closed),
                after.map(RequestId::as_str),
                limit_i64
            ],
            |r| r.get::<_, String>(0),
        )
        .map_err(req_sql_err)?;
    let mut views = Vec::new();
    for item in rows {
        let req_id = RequestId::parse(item.map_err(req_sql_err)?)?;
        if let Some(row) = load_request(conn, &req_id)? {
            let members = load_addressees(conn, &req_id)?;
            views.push(view_of(row, &members));
        }
    }
    Ok(views)
}

/// Counts unanswered open requests `person` can still answer right now.
pub(crate) fn actionable_count_query(
    conn: &Connection,
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    person: &PrincipalId,
    now_ms: i64,
) -> Result<usize, RequestError> {
    let ids = query_ids_by(
        conn,
        "SELECT request FROM things_request_addressees
         WHERE person = ?1 AND eligible = 1 AND closed = 0 AND reply_json IS NULL",
        person.as_str(),
    )?;
    let mut count = 0usize;
    for req_id in ids {
        if let Some(row) = load_request(conn, &req_id)?
            && row.outcome.is_none()
            && row.expires_at_ms > now_ms
            && may_answer(cache, kinds, &row, person)
        {
            count += 1;
        }
    }
    Ok(count)
}

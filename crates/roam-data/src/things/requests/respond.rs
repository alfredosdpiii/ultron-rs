//! Transactional request answer, decline, elevation approval handoff, and atomic thing completion.

use crate::things::cache::WorldCache;
use crate::things::requests::contract::{
    AddresseeReply, CloseWhy, RequestAnswerRecord, RequestError, RequestId, RequestOutcome,
};
use crate::things::requests::elevation::{ElevationApprovalCtx, maybe_grant_elevation_tx};
use crate::things::requests::forms::{RequestTypeDef, THING_REQUEST_TYPE, validate_form_object};
use crate::things::requests::lifecycle::{decide_request, may_answer, outcome_from_decision, tally_of};
use crate::things::requests::schema::{
    StoredAddresseeRow, StoredRequestRow, load_addressees, load_request, req_json_err, req_sql_err, settle_request_tx,
};
use crate::things::world::PutThingArgs;
use roam_core::id::PrincipalId;
use roam_core::world::{KindRegistry, NOT_ARCHIVED};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Input bundle for a single response turn inside a SQLite transaction.
pub(crate) struct RespondTurn<'a> {
    pub request: &'a RequestId,
    pub person: &'a PrincipalId,
    pub answer: Option<Value>,
    pub decline_why: Option<String>,
    pub now_ms: i64,
}

/// Validates and records a response, atomically settling and applying elevation `close_outside` if triggered.
pub(crate) fn apply_respond_tx(
    tx: &Transaction<'_>,
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    types: &BTreeMap<String, RequestTypeDef>,
    turn: RespondTurn<'_>,
) -> Result<(Option<RequestOutcome>, bool), RequestError> {
    let (row, members) = load_open_for_response(tx, cache, kinds, turn.request, turn.person, turn.now_ms)?;
    let type_def = types
        .get(&row.request_type)
        .ok_or_else(|| RequestError::UnavailableType(row.request_type.clone()))?;
    let reply = build_validated_reply(type_def, &row.input, turn.answer, turn.decline_why)?;
    let updated = replace_member_reply(&members, turn.person, &reply, turn.now_ms);
    let outcome = decide_request(Some(type_def), &row, &tally_of(&row, &updated, false))
        .map(|dec| outcome_from_decision(cache, turn.request, turn.now_ms, dec, &updated));
    let granted = if matches!(outcome, Some(RequestOutcome::Resolved { .. })) {
        maybe_grant_elevation_tx(
            tx,
            cache,
            kinds,
            &ElevationApprovalCtx {
                row: &row,
                person: turn.person,
                reply: &reply,
                now_ms: turn.now_ms,
            },
        )?
    } else {
        false
    };
    persist_reply_tx(tx, turn.request, turn.person, &reply, turn.now_ms)?;
    if let Some(ref settled) = outcome {
        settle_request_tx(tx, turn.request, settled)?;
    }
    Ok((outcome, granted))
}

fn load_open_for_response(
    tx: &Transaction<'_>,
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    request: &RequestId,
    person: &PrincipalId,
    now_ms: i64,
) -> Result<(StoredRequestRow, Vec<StoredAddresseeRow>), RequestError> {
    let row = load_request(tx, request)?.ok_or(RequestError::NotGiven)?;
    let members = load_addressees(tx, request)?;
    let eligible = members.iter().any(|m| &m.person == person && m.eligible);
    if !eligible || !may_answer(cache, kinds, &row, person) {
        return Err(RequestError::NotGiven);
    }
    if row.outcome.is_some() {
        return Err(RequestError::AlreadySettled);
    }
    if row.expires_at_ms <= now_ms {
        return Err(RequestError::Expired);
    }
    Ok((row, members))
}

fn persist_reply_tx(
    tx: &Transaction<'_>,
    request: &RequestId,
    person: &PrincipalId,
    reply: &AddresseeReply,
    now_ms: i64,
) -> Result<(), RequestError> {
    let reply_json = serde_json::to_string(reply).map_err(req_json_err)?;
    tx.execute(
        "UPDATE things_request_addressees SET reply_json = ?1, responded_at_ms = ?2
         WHERE request = ?3 AND person = ?4",
        params![&reply_json, now_ms, request.as_str(), person.as_str()],
    )
    .map_err(req_sql_err)?;
    Ok(())
}

fn build_validated_reply(
    type_def: &RequestTypeDef,
    input: &Value,
    answer: Option<Value>,
    decline_why: Option<String>,
) -> Result<AddresseeReply, RequestError> {
    let Some(val) = answer else {
        return Ok(AddresseeReply::Decline { why: decline_why });
    };
    validate_form_object(&type_def.answer_schema, &val)?;
    if let Some(ref validator) = type_def.validate_answer {
        validator(input, &val)?;
    }
    Ok(AddresseeReply::Answer {
        version: type_def.version,
        value: val,
    })
}

fn replace_member_reply(
    members: &[StoredAddresseeRow],
    person: &PrincipalId,
    reply: &AddresseeReply,
    now_ms: i64,
) -> Vec<StoredAddresseeRow> {
    members
        .iter()
        .map(|m| {
            if &m.person == person {
                StoredAddresseeRow {
                    reply: Some(reply.clone()),
                    responded_at_ms: Some(now_ms),
                    ..m.clone()
                }
            } else {
                m.clone()
            }
        })
        .collect()
}

/// Atomically creates a thing and settles a `ThingRequestForm` inside `tx`.
pub(crate) fn complete_thing_tx(
    tx: &Transaction<'_>,
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    request: &RequestId,
    person: &PrincipalId,
    thing: &PutThingArgs,
    now_ms: i64,
) -> Result<RequestOutcome, RequestError> {
    let (row, _) = load_open_for_response(tx, cache, kinds, request, person, now_ms)?;
    if row.request_type != THING_REQUEST_TYPE {
        return Err(RequestError::InvalidArgs("not a thing request".to_owned()));
    }
    tx.execute(
        "INSERT INTO things_things
            (thing, workspace, kind, name, fixed, archived_at, origin, disabled, seeded)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8)",
        params![
            thing.thing.as_str(),
            thing.workspace.as_str(),
            &thing.kind,
            &thing.name,
            i64::from(thing.fixed),
            NOT_ARCHIVED,
            thing.origin.as_deref(),
            i64::from(thing.seeded),
        ],
    )
    .map_err(req_sql_err)?;
    let choice = json!({ "kind": thing.kind, "name": thing.name });
    let reply = AddresseeReply::Answer {
        version: 1,
        value: choice.clone(),
    };
    persist_reply_tx(tx, request, person, &reply, now_ms)?;
    let name = cache
        .persons
        .get(person.as_str())
        .map_or_else(|| "Person".to_owned(), |p| p.name.clone());
    let outcome = RequestOutcome::Resolved {
        request: request.clone(),
        at_ms: now_ms,
        result: json!({ "thing": thing.thing.as_str() }),
        answers: vec![RequestAnswerRecord {
            person: person.clone(),
            name,
            at_ms: now_ms,
            answer: choice,
        }],
    };
    settle_request_tx(tx, request, &outcome)?;
    Ok(outcome)
}

/// Withdraws `row` if still open; returns existing outcome if already settled.
pub(crate) fn withdraw_row_tx(
    tx: &Transaction<'_>,
    row: &StoredRequestRow,
    now_ms: i64,
) -> Result<RequestOutcome, RequestError> {
    if let Some(ref existing) = row.outcome {
        return Ok(existing.clone());
    }
    if row.expires_at_ms <= now_ms {
        return Err(RequestError::Expired);
    }
    let outcome = RequestOutcome::Closed {
        request: row.request.clone(),
        at_ms: now_ms,
        why: CloseWhy::Withdrawn,
    };
    settle_request_tx(tx, &row.request, &outcome)?;
    Ok(outcome)
}

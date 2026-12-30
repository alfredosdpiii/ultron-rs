//! SQLite-backed transactional request store facade (`request-store.ts`, `request-server.ts`, `request-thing.ts`).

use crate::things::ThingsWorld;
use crate::things::requests::contract::{
    RequestDeadline, RequestError, RequestId, RequestOrigin, RequestOutcome, RequestStatus, RequestView,
    SessionRequestReceipt,
};
use crate::things::requests::elevation::{AgentElevationRow, elevation_ask_path, session_elevations};
use crate::things::requests::forms::{
    ASK_ELEVATION_TYPE, ASK_ROLE_TYPE, RequestTypeDef, builtin_request_types, validate_form_object,
};
use crate::things::requests::lifecycle::{
    LifecycleCtx, actionable_count_query, apply_departing_tx, clear_workspace_tx, expire_one_tx, inbox_page_query,
    next_deadline_query, view_of,
};
use crate::things::requests::raise::{
    InsertRequestCtx, build_elevation_input_tx, insert_or_join_tx, lookup_invocation_receipt, resolve_recipients,
};
use crate::things::requests::respond::{RespondTurn, apply_respond_tx, complete_thing_tx, withdraw_row_tx};
use crate::things::requests::rules::RequestRule;
use crate::things::requests::schema::{load_addressees, load_request, req_sql_err, with_req_tx};
use crate::things::world::{PutThingArgs, WorldInner};
use roam_core::id::{PrincipalId, WorkspaceId};
use roam_core::world::{Caller, Party};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

const ELEVATION_KEY: &str = "admin";
const MAX_ELEVATION_WHY: usize = 500;

/// Arguments to raise a request via `RequestStore::raise`.
#[derive(Clone, Debug)]
pub struct RaiseRequestArgs {
    pub workspace: WorkspaceId,
    pub request_type: String,
    pub input: Value,
    pub why: String,
    pub by: Party,
    pub dedup_key: Option<String>,
    pub to: Option<Vec<PrincipalId>>,
    pub rule: Option<RequestRule>,
    pub lifetime_ms: Option<i64>,
    pub origin: Option<RequestOrigin>,
    pub now_ms: i64,
}

/// Arguments for a worker/session agent raising a request via `RequestStore::raise_session`.
#[derive(Clone, Debug)]
pub struct RaiseSessionArgs {
    pub session: WorkspaceId,
    pub workspace: Option<WorkspaceId>,
    pub request_type: String,
    pub input: Value,
    pub why: String,
    pub to: Option<Vec<PrincipalId>>,
    pub origin: RequestOrigin,
    pub invocation: String,
    pub lifetime_ms: Option<i64>,
    pub now_ms: i64,
}

/// Transactional request lifecycle store operating atomically on `ThingsWorld`'s SQLite database.
pub struct RequestStore<'a> {
    world: &'a ThingsWorld,
    types: BTreeMap<String, RequestTypeDef>,
    next_id: AtomicU64,
}

impl<'a> RequestStore<'a> {
    /// Creates a `RequestStore` pre-populated with built-in request types (`elevation`, `question`, `thing`).
    pub fn new(world: &'a ThingsWorld) -> Self {
        let mut types = BTreeMap::new();
        for def in builtin_request_types() {
            types.insert(def.name.clone(), def);
        }
        Self {
            world,
            types,
            next_id: AtomicU64::new(1),
        }
    }

    /// Registers a request type and validates its form fingerprint against `things_request_forms`.
    pub fn register_type(&mut self, def: RequestTypeDef) -> Result<(), RequestError> {
        let fp = def.fingerprint();
        let ver_i64 = i64::try_from(def.version).unwrap_or(i64::MAX);
        {
            let mut guard = self.world.lock();
            with_req_tx(&mut guard.conn, |tx| {
                let existing: Option<(i64, String)> = tx
                    .query_row(
                        "SELECT version, fingerprint FROM things_request_forms WHERE request_type = ?1",
                        [&def.name],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(req_sql_err)?;
                if let Some((prev_ver, prev_fp)) = existing
                    && prev_ver == ver_i64
                    && prev_fp != fp
                {
                    return Err(RequestError::FormSchemaMismatch {
                        request_type: def.name.clone(),
                        version: def.version,
                    });
                }
                tx.execute(
                    "INSERT INTO things_request_forms (request_type, version, fingerprint)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(request_type) DO UPDATE SET
                        version = excluded.version,
                        fingerprint = excluded.fingerprint",
                    params![&def.name, ver_i64, &fp],
                )
                .map_err(req_sql_err)?;
                Ok(())
            })?;
        }
        self.types.insert(def.name.clone(), def);
        Ok(())
    }

    /// Raises a request, validating its form schema, freezing eligible addressees, and deduplicating open keys.
    pub fn raise(&self, args: RaiseRequestArgs) -> Result<(RequestId, RequestStatus), RequestError> {
        if args.request_type == ASK_ROLE_TYPE {
            return Err(RequestError::InvalidArgs(
                "a role is no longer asked for: ask for an elevation (Admin) instead".to_owned(),
            ));
        }
        let type_def = self
            .types
            .get(&args.request_type)
            .ok_or_else(|| RequestError::UnavailableType(args.request_type.clone()))?;
        if type_def.agents_only && !matches!(args.by, Party::Agent { .. }) {
            return Err(RequestError::Forbidden("only agents may raise this request".to_owned()));
        }
        validate_form_object(&type_def.input_schema, &args.input)?;

        let mut guard = self.world.lock();
        let WorldInner { conn, cache, kinds, .. } = &mut *guard;
        let recipients = resolve_recipients(cache, kinds, type_def, &args)?;
        let req_id = self.alloc_id(args.now_ms)?;
        with_req_tx(conn, |tx| {
            insert_or_join_tx(
                tx,
                &InsertRequestCtx {
                    cache,
                    types: &self.types,
                    type_def,
                    args: &args,
                    recipients: &recipients,
                    req_id: &req_id,
                },
            )
        })
    }

    /// Worker/session agent raise with idempotent invocation receipt and elevation path/renewal handling.
    pub fn raise_session(&self, args: RaiseSessionArgs) -> Result<SessionRequestReceipt, RequestError> {
        if args.request_type == ASK_ROLE_TYPE {
            return Err(RequestError::InvalidArgs(
                "a role is no longer asked for: ask for an elevation (Admin) instead".to_owned(),
            ));
        }
        let type_def = self
            .types
            .get(&args.request_type)
            .ok_or_else(|| RequestError::UnavailableType(args.request_type.clone()))?;
        if !type_def.worker_raise {
            return Err(RequestError::UnavailableType(args.request_type.clone()));
        }
        let workspace = args.workspace.clone().unwrap_or_else(|| args.session.clone());
        let retry_key = format!(
            "worker-ask:{}:{}:{}",
            args.origin.conversation,
            args.invocation,
            args.origin.tool_call.as_deref().unwrap_or("")
        );
        if args.request_type == ASK_ELEVATION_TYPE {
            return self.raise_session_elevation(type_def, &args, &workspace, &retry_key);
        }
        let (request, status) = self.raise(RaiseRequestArgs {
            workspace,
            request_type: args.request_type,
            input: args.input,
            why: args.why,
            by: Party::Agent { session: args.session },
            dedup_key: Some(retry_key),
            to: args.to,
            rule: None,
            lifetime_ms: args.lifetime_ms,
            origin: Some(args.origin),
            now_ms: args.now_ms,
        })?;
        Ok(SessionRequestReceipt { request, status })
    }

    fn raise_session_elevation(
        &self,
        type_def: &RequestTypeDef,
        args: &RaiseSessionArgs,
        workspace: &WorkspaceId,
        retry_key: &str,
    ) -> Result<SessionRequestReceipt, RequestError> {
        validate_elevation_ask_args(args)?;
        let mut guard = self.world.lock();
        let WorldInner { conn, cache, kinds, .. } = &mut *guard;
        if let Some(existing) = lookup_invocation_receipt(conn, &args.session, workspace, retry_key)? {
            return Ok(existing);
        }
        elevation_ask_path(cache, &args.session, workspace)?;
        let mut raise_args = elevation_raise_args(args, workspace);
        let recipients = resolve_recipients(cache, kinds, type_def, &raise_args)?;
        let req_id = self.alloc_id(args.now_ms)?;

        let (request, status) = with_req_tx(conn, |tx| {
            raise_args.input = build_elevation_input_tx(tx, &args.session)?;
            let res = insert_or_join_tx(
                tx,
                &InsertRequestCtx {
                    cache,
                    types: &self.types,
                    type_def,
                    args: &raise_args,
                    recipients: &recipients,
                    req_id: &req_id,
                },
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO things_role_request_invocations
                    (session, workspace, role, invocation, request)
                 VALUES (?1, ?2, 'admin', ?3, ?4)",
                params![args.session.as_str(), workspace.as_str(), retry_key, res.0.as_str()],
            )
            .map_err(req_sql_err)?;
            Ok(res)
        })?;
        Ok(SessionRequestReceipt { request, status })
    }

    /// Records or replaces `person`'s answer while open, evaluating settlement atomically.
    /// For `AskElevation`, approval atomically grants the elevation AND sets `Private` via PR-11's `close_outside`.
    pub fn answer(
        &self,
        request: &RequestId,
        person: &PrincipalId,
        answer: Value,
        now_ms: i64,
    ) -> Result<Option<RequestOutcome>, RequestError> {
        self.run_respond(RespondTurn {
            request,
            person,
            answer: Some(answer),
            decline_why: None,
            now_ms,
        })
    }

    /// Records or replaces `person`'s decline while open, evaluating settlement atomically.
    pub fn decline(
        &self,
        request: &RequestId,
        person: &PrincipalId,
        why: Option<String>,
        now_ms: i64,
    ) -> Result<Option<RequestOutcome>, RequestError> {
        self.run_respond(RespondTurn {
            request,
            person,
            answer: None,
            decline_why: why,
            now_ms,
        })
    }

    fn run_respond(&self, turn: RespondTurn<'_>) -> Result<Option<RequestOutcome>, RequestError> {
        let mut guard = self.world.lock();
        let (outcome, granted) = {
            let WorldInner { conn, cache, kinds, .. } = &mut *guard;
            with_req_tx(conn, |tx| apply_respond_tx(tx, cache, kinds, &self.types, turn))?
        };
        if granted {
            guard.reload_cache().map_err(RequestError::World)?;
        }
        Ok(outcome)
    }

    /// Atomically creates a thing in `things_things` AND settles a `ThingRequestForm` in one SQLite commit.
    pub fn complete_thing(
        &self,
        request: &RequestId,
        person: &PrincipalId,
        thing: PutThingArgs,
        now_ms: i64,
    ) -> Result<RequestOutcome, RequestError> {
        let mut guard = self.world.lock();
        let outcome = {
            let WorldInner { conn, cache, kinds, .. } = &mut *guard;
            with_req_tx(conn, |tx| {
                complete_thing_tx(tx, cache, kinds, request, person, &thing, now_ms)
            })?
        };
        guard.reload_cache().map_err(RequestError::World)?;
        Ok(outcome)
    }

    /// Withdraws an open request asked by `person`; returns existing outcome if already settled.
    pub fn withdraw(
        &self,
        request: &RequestId,
        person: &PrincipalId,
        now_ms: i64,
    ) -> Result<RequestOutcome, RequestError> {
        let mut guard = self.world.lock();
        with_req_tx(&mut guard.conn, |tx| {
            let row = load_request(tx, request)?.ok_or(RequestError::NotGiven)?;
            if row.by != (Party::Person { person: person.clone() }) {
                return Err(RequestError::NotGiven);
            }
            withdraw_row_tx(tx, &row, now_ms)
        })
    }

    /// Withdraws an open worker request asked by `session`; returns existing status if already settled.
    pub fn withdraw_session(
        &self,
        request: &RequestId,
        session: &WorkspaceId,
        now_ms: i64,
    ) -> Result<SessionRequestReceipt, RequestError> {
        let mut guard = self.world.lock();
        let outcome = with_req_tx(&mut guard.conn, |tx| {
            let row = load_request(tx, request)?.ok_or(RequestError::NotGiven)?;
            if row.by
                != (Party::Agent {
                    session: session.clone(),
                })
            {
                return Err(RequestError::NotGiven);
            }
            withdraw_row_tx(tx, &row, now_ms)
        })?;
        Ok(SessionRequestReceipt {
            request: request.clone(),
            status: outcome.status(),
        })
    }

    /// Returns the earliest open request deadline (`deadline`).
    pub fn next_deadline(&self) -> Result<Option<RequestDeadline>, RequestError> {
        let guard = self.world.lock();
        next_deadline_query(&guard.conn)
    }

    /// Expires a single open request at its deadline (`applyDeadline`).
    pub fn apply_deadline(
        &self,
        deadline: &RequestDeadline,
        now_ms: i64,
    ) -> Result<Option<RequestOutcome>, RequestError> {
        let mut guard = self.world.lock();
        let WorldInner { conn, cache, .. } = &mut *guard;
        let ctx = LifecycleCtx {
            cache,
            types: &self.types,
            now_ms,
        };
        with_req_tx(conn, |tx| expire_one_tx(tx, &ctx, &deadline.request))
    }

    /// Expires all open requests with `expires_at_ms <= now_ms` in deadline order.
    pub fn expire_due(&self, now_ms: i64) -> Result<Vec<RequestOutcome>, RequestError> {
        let mut expired = Vec::new();
        while let Some(next) = self.next_deadline()? {
            if next.at_ms > now_ms {
                break;
            }
            match self.apply_deadline(&next, now_ms)? {
                Some(outcome) => expired.push(outcome),
                None => break,
            }
        }
        Ok(expired)
    }

    /// Handles departing workspaces and persons atomically (`departing`).
    pub fn departing(
        &self,
        workspaces: &BTreeSet<WorkspaceId>,
        people: &[PrincipalId],
        now_ms: i64,
    ) -> Result<usize, RequestError> {
        let mut guard = self.world.lock();
        let WorldInner { conn, cache, .. } = &mut *guard;
        let ctx = LifecycleCtx {
            cache,
            types: &self.types,
            now_ms,
        };
        with_req_tx(conn, |tx| apply_departing_tx(tx, &ctx, workspaces, people))
    }

    /// Removes all requests belonging to or asked by `workspace` (`clearWorkspace`).
    pub fn clear_workspace(&self, workspace: &WorkspaceId) -> Result<usize, RequestError> {
        let mut guard = self.world.lock();
        with_req_tx(&mut guard.conn, |tx| clear_workspace_tx(tx, workspace))
    }

    /// Reads one stored request view by ID.
    pub fn read_request(&self, request: &RequestId) -> Result<Option<RequestView>, RequestError> {
        let guard = self.world.lock();
        let Some(row) = load_request(&guard.conn, request)? else {
            return Ok(None);
        };
        let members = load_addressees(&guard.conn, request)?;
        Ok(Some(view_of(row, &members)))
    }

    /// Reads one page of `person`'s open or closed Inbox requests, newest first.
    pub fn inbox_page(
        &self,
        person: &PrincipalId,
        closed: bool,
        after: Option<&RequestId>,
        limit: usize,
    ) -> Result<Vec<RequestView>, RequestError> {
        let guard = self.world.lock();
        inbox_page_query(&guard.conn, person, closed, after, limit)
    }

    /// Counts unanswered open requests `person` can still answer right now.
    pub fn actionable_count(&self, person: &PrincipalId, now_ms: i64) -> Result<usize, RequestError> {
        let mut guard = self.world.lock();
        let WorldInner { conn, cache, kinds, .. } = &mut *guard;
        actionable_count_query(conn, cache, kinds, person, now_ms)
    }

    /// Lists live elevations of `session`'s agents visible to `asker` (`sessionElevations`).
    pub fn session_elevations(&self, session: &WorkspaceId, asker: &Caller) -> Vec<AgentElevationRow> {
        let mut guard = self.world.lock();
        let WorldInner { cache, kinds, .. } = &mut *guard;
        session_elevations(cache, kinds, session, asker)
    }

    fn alloc_id(&self, now_ms: i64) -> Result<RequestId, RequestError> {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let ts = u64::try_from(now_ms.max(0)).unwrap_or(0);
        RequestId::parse(format!("req_{ts:013x}_{seq:08x}"))
    }
}

fn validate_elevation_ask_args(args: &RaiseSessionArgs) -> Result<(), RequestError> {
    if args.to.is_some() {
        return Err(RequestError::InvalidArgs(
            "an elevation is answered by the workspace's Admins".to_owned(),
        ));
    }
    let why_len = args.why.chars().count();
    if why_len == 0 || why_len > MAX_ELEVATION_WHY {
        return Err(RequestError::InvalidArgs(
            "an elevation ask needs a reason of 1 to 500 characters".to_owned(),
        ));
    }
    Ok(())
}

fn elevation_raise_args(args: &RaiseSessionArgs, workspace: &WorkspaceId) -> RaiseRequestArgs {
    RaiseRequestArgs {
        workspace: workspace.clone(),
        request_type: ASK_ELEVATION_TYPE.to_owned(),
        input: json!({}),
        why: args.why.clone(),
        by: Party::Agent {
            session: args.session.clone(),
        },
        dedup_key: Some(ELEVATION_KEY.to_owned()),
        to: None,
        rule: Some(RequestRule::First),
        lifetime_ms: args.lifetime_ms,
        origin: Some(args.origin.clone()),
        now_ms: args.now_ms,
    }
}

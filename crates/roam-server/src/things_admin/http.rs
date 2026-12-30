//! Authenticated HTTP routes under `/_pi-roam/things-admin/*` and `/_pi-roam/share/*`
//! (automatically mirrored under `/_p4/*` via `HttpRouter::register_base_routes`).

use crate::http::router::{AdmittedHttpRequest, HttpRouter, RoamHttpResponse, RouteConflictError, RouteHandler};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, InviteScope, REDEEM_PATH, wall_now_ms};
use crate::things_admin::model::{
    AddObjectInput, GrantTarget, SettingOverrideInput, ShareRole, ThingsAdminError, UpdateObjectInput,
};
use crate::things_admin::store::ThingsAdminStore;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const SNAPSHOT_PATH: &str = "/_pi-roam/things-admin/snapshot";
pub const OBJECTS_PATH: &str = "/_pi-roam/things-admin/objects";
pub const OBJECTS_DETAIL_PATH: &str = "/_pi-roam/things-admin/objects/detail";
pub const OBJECTS_UPDATE_PATH: &str = "/_pi-roam/things-admin/objects/update";
pub const OBJECTS_MOVE_PATH: &str = "/_pi-roam/things-admin/objects/move";
pub const OBJECTS_REORDER_PATH: &str = "/_pi-roam/things-admin/objects/reorder";
pub const OBJECTS_ARCHIVE_PATH: &str = "/_pi-roam/things-admin/objects/archive";
pub const OFFERS_TOGGLE_PATH: &str = "/_pi-roam/things-admin/offers/toggle";
pub const ELEVATION_GRANT_PATH: &str = "/_pi-roam/things-admin/elevation/grant";
pub const ELEVATION_REVOKE_PATH: &str = "/_pi-roam/things-admin/elevation/revoke";
pub const SEED_BENCH_PATH: &str = "/_pi-roam/things-admin/seed-bench";

pub const SHARE_STATE_PATH: &str = "/_pi-roam/share/state";
pub const SHARE_GROUPS_PATH: &str = "/_pi-roam/share/groups";
pub const SHARE_GROUPS_MEMBERS_PATH: &str = "/_pi-roam/share/groups/members";
pub const SHARE_GRANTS_PATH: &str = "/_pi-roam/share/grants";
pub const SHARE_REVOKE_PATH: &str = "/_pi-roam/share/grants/revoke";
pub const SHARE_OVERRIDE_PATH: &str = "/_pi-roam/share/override";
pub const SHARE_PRIVATE_PATH: &str = "/_pi-roam/share/private";
pub const SHARE_INVITES_PATH: &str = "/_pi-roam/share/invites";
pub const SHARE_REQUESTS_PATH: &str = "/_pi-roam/share/requests";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddObjectBody {
    name: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    is_private: bool,
    #[serde(default)]
    private_note: Option<String>,
    #[serde(default)]
    expected_access_version: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateObjectBody {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    private_note: Option<String>,
    #[serde(default)]
    expected_access_version: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MoveObjectBody {
    id: String,
    #[serde(default)]
    new_parent_id: Option<String>,
    #[serde(default)]
    expected_access_version: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReorderBody {
    #[serde(default)]
    parent_id: Option<String>,
    ordered_ids: Vec<String>,
    #[serde(default)]
    expected_access_version: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArchiveBody {
    id: String,
    #[serde(default)]
    confirmed: bool,
    #[serde(default)]
    expected_access_version: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToggleOfferBody {
    id: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ElevationBody {
    #[serde(default)]
    ttl_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeedBenchBody {
    objects: usize,
    members: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateGroupBody {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupMemberBody {
    group_id: String,
    person_id: String,
    #[serde(default = "default_true")]
    add: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrantBody {
    object_id: String,
    target_kind: String,
    target_id: String,
    role: String,
    #[serde(default)]
    expected_access_version: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokeBody {
    object_id: String,
    target_kind: String,
    target_id: String,
    #[serde(default)]
    expected_access_version: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OverrideBody {
    object_id: String,
    key: String,
    value: String,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    locked: bool,
    #[serde(default)]
    expected_access_version: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrivateBody {
    object_id: String,
    is_private: bool,
    #[serde(default)]
    expected_access_version: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MintShareInviteBody {
    object_id: String,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    max_uses: Option<u32>,
    #[serde(default)]
    ttl_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessRequestBody {
    action: String,
    #[serde(default)]
    object_id: Option<String>,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

fn json_error(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let body = serde_json::to_vec(&json!({ "error": code, "message": message })).unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn map_error(err: ThingsAdminError) -> RoamHttpResponse {
    match &err {
        ThingsAdminError::StaleDialogCommit { expected, current } => {
            let body = serde_json::to_vec(&json!({
                "error": err.code_str(),
                "message": err.to_string(),
                "expected": expected,
                "current": current,
            }))
            .unwrap_or_else(|_| b"{}".to_vec());
            RoamHttpResponse::new(409, body)
                .with_header("Content-Type", "application/json; charset=utf-8")
                .with_header("Cache-Control", "no-store")
                .with_header("X-Content-Type-Options", "nosniff")
        }
        _ => json_error(err.status_code(), err.code_str(), &err.to_string()),
    }
}

fn parse_json_body<T: for<'de> Deserialize<'de>>(req: &AdmittedHttpRequest) -> Result<T, RoamHttpResponse> {
    serde_json::from_slice(&req.body)
        .map_err(|err| json_error(400, "invalid_json", &format!("invalid request body: {err}")))
}

fn query_param<'a>(query: Option<&'a str>, name: &str) -> Option<&'a str> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == name
            && !v.is_empty()
        {
            return Some(v);
        }
    }
    None
}

fn parse_target(kind: &str, id: &str) -> Result<GrantTarget, RoamHttpResponse> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err(json_error(400, "invalid_input", "targetId cannot be empty"));
    }
    match kind.trim().to_ascii_lowercase().as_str() {
        "person" => Ok(GrantTarget::Person { id: trimmed.to_owned() }),
        "group" => Ok(GrantTarget::Group { id: trimmed.to_owned() }),
        _ => Err(json_error(400, "invalid_input", "targetKind must be person or group")),
    }
}

fn json_ok<T: serde::Serialize>(val: &T) -> RoamHttpResponse {
    match serde_json::to_value(val) {
        Ok(v) => RoamHttpResponse::ok_json(&v),
        Err(err) => json_error(500, "serialize_error", &err.to_string()),
    }
}

fn with_auth<F>(identity: Arc<IdentityStore>, store: Arc<ThingsAdminStore>, f: F) -> RouteHandler
where
    F: Fn(
            &IdentityStore,
            &ThingsAdminStore,
            &AdmittedHttpRequest,
            &crate::identity::AuthSession,
            u64,
        ) -> RoamHttpResponse
        + Send
        + Sync
        + 'static,
{
    Arc::new(move |req| {
        let now_ms = wall_now_ms();
        let session = match authenticate_http_request(&identity, req, now_ms) {
            Ok(s) => s,
            Err(_) => return json_error(401, "unauthorized", "authentication required"),
        };
        f(&identity, &store, req, &session, now_ms)
    })
}

/// Registers `/_pi-roam/things-admin/*` and `/_pi-roam/share/*` (mirrored under `/_p4/*`).
pub fn register_things_admin_routes(
    router: &HttpRouter,
    identity: Arc<IdentityStore>,
    store: Arc<ThingsAdminStore>,
) -> Result<(), RouteConflictError> {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();
    let add = |routes: &mut BTreeMap<String, RouteHandler>, key: String, handler: RouteHandler| {
        routes.insert(key, handler);
    };

    add(
        &mut routes,
        format!("GET {SNAPSHOT_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let include_archived = query_param(req.query.as_deref(), "includeArchived") == Some("true");
            match st.snapshot(sess, include_archived, now) {
                Ok(snap) => json_ok(&snap),
                Err(err) => map_error(err),
            }
        }),
    );

    add(
        &mut routes,
        format!("GET {OBJECTS_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let include_archived = query_param(req.query.as_deref(), "includeArchived") == Some("true");
            let parent_filter = query_param(req.query.as_deref(), "parentId");
            match st.snapshot(sess, include_archived, now) {
                Ok(snap) => {
                    let filtered: Vec<_> = snap
                        .objects
                        .into_iter()
                        .filter(|o| parent_filter.is_none_or(|pid| o.parent_id.as_deref() == Some(pid)))
                        .collect();
                    RoamHttpResponse::ok_json(&json!({
                        "objects": filtered,
                        "accessVersion": snap.access_version,
                        "revision": snap.revision,
                    }))
                }
                Err(err) => map_error(err),
            }
        }),
    );

    add(
        &mut routes,
        format!("GET {OBJECTS_DETAIL_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, _now| {
            let Some(id) = query_param(req.query.as_deref(), "id") else {
                return json_error(400, "invalid_input", "missing id query parameter");
            };
            match st.object_detail(sess, id) {
                Ok(detail) => json_ok(&detail),
                Err(err) => map_error(err),
            }
        }),
    );

    add(
        &mut routes,
        format!("POST {OBJECTS_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let body: AddObjectBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            let input = AddObjectInput {
                name: &body.name,
                kind: body.kind.as_deref().unwrap_or("workspace"),
                parent_id: body.parent_id.as_deref(),
                is_private: body.is_private,
                private_note: body.private_note.as_deref(),
                expected_access_version: body.expected_access_version,
                now_ms: now,
            };
            match st.add_object(sess, input) {
                Ok(detail) => json_ok(&detail),
                Err(err) => map_error(err),
            }
        }),
    );

    add(
        &mut routes,
        format!("POST {OBJECTS_UPDATE_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let body: UpdateObjectBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            let input = UpdateObjectInput {
                object_id: &body.id,
                name: body.name.as_deref(),
                kind: body.kind.as_deref(),
                private_note: body.private_note.as_deref(),
                expected_access_version: body.expected_access_version,
                now_ms: now,
            };
            match st.update_object(sess, input) {
                Ok(detail) => json_ok(&detail),
                Err(err) => map_error(err),
            }
        }),
    );

    add(
        &mut routes,
        format!("POST {OBJECTS_MOVE_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let body: MoveObjectBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match st.move_object(
                sess,
                &body.id,
                body.new_parent_id.as_deref(),
                body.expected_access_version,
                now,
            ) {
                Ok(detail) => json_ok(&detail),
                Err(err) => map_error(err),
            }
        }),
    );

    add(
        &mut routes,
        format!("POST {OBJECTS_REORDER_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let body: ReorderBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match st.reorder_siblings(
                sess,
                body.parent_id.as_deref(),
                &body.ordered_ids,
                body.expected_access_version,
                now,
            ) {
                Ok(rev) => RoamHttpResponse::ok_json(&json!({ "ok": true, "revision": rev })),
                Err(err) => map_error(err),
            }
        }),
    );

    add(
        &mut routes,
        format!("POST {OBJECTS_ARCHIVE_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let body: ArchiveBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match st.archive_object(sess, &body.id, body.confirmed, body.expected_access_version, now) {
                Ok(rev) => RoamHttpResponse::ok_json(&json!({ "ok": true, "revision": rev })),
                Err(err) => map_error(err),
            }
        }),
    );

    add(
        &mut routes,
        format!("POST {OFFERS_TOGGLE_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, _now| {
            let body: ToggleOfferBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match st.toggle_offer(sess, &body.id, body.enabled) {
                Ok(offer) => json_ok(&offer),
                Err(err) => map_error(err),
            }
        }),
    );

    add(
        &mut routes,
        format!("POST {ELEVATION_GRANT_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let body: ElevationBody = if req.body.is_empty() {
                ElevationBody { ttl_ms: None }
            } else {
                match parse_json_body(req) {
                    Ok(b) => b,
                    Err(resp) => return resp,
                }
            };
            match st.grant_elevation(sess, body.ttl_ms, now) {
                Ok(status) => json_ok(&status),
                Err(err) => map_error(err),
            }
        }),
    );

    add(
        &mut routes,
        format!("POST {ELEVATION_REVOKE_PATH}"),
        with_auth(
            Arc::clone(&identity),
            Arc::clone(&store),
            |_id, st, _req, sess, now| match st.revoke_elevation(sess, now) {
                Ok(status) => json_ok(&status),
                Err(err) => map_error(err),
            },
        ),
    );

    add(
        &mut routes,
        format!("POST {SEED_BENCH_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let body: SeedBenchBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match st.seed_benchmark(sess, body.objects, body.members, now) {
                Ok((objects, members)) => RoamHttpResponse::ok_json(&json!({ "objects": objects, "members": members })),
                Err(err) => map_error(err),
            }
        }),
    );

    register_share_subroutes(&mut routes, identity, store);
    router.register_base_routes("pi.things", routes)
}

fn register_share_subroutes(
    routes: &mut BTreeMap<String, RouteHandler>,
    identity: Arc<IdentityStore>,
    store: Arc<ThingsAdminStore>,
) {
    routes.insert(
        format!("GET {SHARE_STATE_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let Some(object_id) = query_param(req.query.as_deref(), "objectId") else {
                return json_error(400, "invalid_input", "missing objectId query parameter");
            };
            match st.share_state(sess, object_id, now) {
                Ok(view) => json_ok(&view),
                Err(err) => map_error(err),
            }
        }),
    );

    routes.insert(
        format!("POST {SHARE_GROUPS_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let body: CreateGroupBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match st.create_group(sess, &body.name, now) {
                Ok(group) => json_ok(&group),
                Err(err) => map_error(err),
            }
        }),
    );

    routes.insert(
        format!("POST {SHARE_GROUPS_MEMBERS_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, _now| {
            let body: GroupMemberBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match st.update_group_member(sess, &body.group_id, &body.person_id, body.add) {
                Ok(group) => json_ok(&group),
                Err(err) => map_error(err),
            }
        }),
    );

    routes.insert(
        format!("POST {SHARE_GRANTS_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let body: GrantBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            let target = match parse_target(&body.target_kind, &body.target_id) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            let Some(role) = ShareRole::parse(&body.role) else {
                return json_error(400, "invalid_input", "invalid role");
            };
            match st.grant_role(sess, &body.object_id, target, role, body.expected_access_version, now) {
                Ok(rec) => json_ok(&rec),
                Err(err) => map_error(err),
            }
        }),
    );

    routes.insert(
        format!("POST {SHARE_REVOKE_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, _now| {
            let body: RevokeBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            let target = match parse_target(&body.target_kind, &body.target_id) {
                Ok(t) => t,
                Err(resp) => return resp,
            };
            match st.revoke_role(sess, &body.object_id, target, body.expected_access_version) {
                Ok(ver) => RoamHttpResponse::ok_json(&json!({ "ok": true, "accessVersion": ver })),
                Err(err) => map_error(err),
            }
        }),
    );

    routes.insert(
        format!("POST {SHARE_OVERRIDE_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let body: OverrideBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            let input = SettingOverrideInput {
                object_id: &body.object_id,
                key: &body.key,
                value: &body.value,
                disabled: body.disabled,
                locked: body.locked,
                expected_access_version: body.expected_access_version,
                now_ms: now,
            };
            match st.set_setting_override(sess, input) {
                Ok(settings) => RoamHttpResponse::ok_json(&json!({ "effectiveSettings": settings })),
                Err(err) => map_error(err),
            }
        }),
    );

    routes.insert(
        format!("POST {SHARE_PRIVATE_PATH}"),
        with_auth(Arc::clone(&identity), Arc::clone(&store), |_id, st, req, sess, now| {
            let body: PrivateBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match st.set_private(
                sess,
                &body.object_id,
                body.is_private,
                body.expected_access_version,
                now,
            ) {
                Ok(detail) => json_ok(&detail),
                Err(err) => map_error(err),
            }
        }),
    );

    routes.insert(
        format!("POST {SHARE_INVITES_PATH}"),
        with_auth(
            Arc::clone(&identity),
            Arc::clone(&store),
            |id_store, st, req, sess, now| {
                let body: MintShareInviteBody = match parse_json_body(req) {
                    Ok(b) => b,
                    Err(resp) => return resp,
                };
                let role = body
                    .role
                    .as_deref()
                    .and_then(ShareRole::parse)
                    .unwrap_or(ShareRole::Viewer);
                let minted =
                    match id_store.mint_invite(sess, InviteScope::Member, body.max_uses.unwrap_or(5), body.ttl_ms, now)
                    {
                        Ok(m) => m,
                        Err(err) => return json_error(403, "invite_failed", &err.to_string()),
                    };
                let url = format!("{}{REDEEM_PATH}#token={}", req.admitted.origin, minted.token);
                match st.record_invite(
                    sess,
                    &body.object_id,
                    role,
                    minted.invite_id,
                    url.clone(),
                    minted.expires_at_ms,
                ) {
                    Ok(rec) => RoamHttpResponse::ok_json(&json!({
                        "invite": rec,
                        "token": minted.token,
                        "url": url,
                    })),
                    Err(err) => map_error(err),
                }
            },
        ),
    );

    routes.insert(
        format!("POST {SHARE_REQUESTS_PATH}"),
        with_auth(identity, store, |_id, st, req, sess, now| {
            let body: AccessRequestBody = match parse_json_body(req) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match body.action.as_str() {
                "request" => {
                    let Some(object_id) = body.object_id.as_deref() else {
                        return json_error(400, "invalid_input", "missing objectId");
                    };
                    let role = body
                        .role
                        .as_deref()
                        .and_then(ShareRole::parse)
                        .unwrap_or(ShareRole::Viewer);
                    match st.create_access_request(sess, object_id, role, body.note.as_deref().unwrap_or(""), now) {
                        Ok(rec) => json_ok(&rec),
                        Err(err) => map_error(err),
                    }
                }
                "approve" | "deny" => {
                    let Some(request_id) = body.request_id.as_deref() else {
                        return json_error(400, "invalid_input", "missing requestId");
                    };
                    let approve = body.action == "approve";
                    match st.resolve_access_request(sess, request_id, approve, now) {
                        Ok(rec) => json_ok(&rec),
                        Err(err) => map_error(err),
                    }
                }
                _ => json_error(400, "invalid_input", "action must be request, approve, or deny"),
            }
        }),
    );
}

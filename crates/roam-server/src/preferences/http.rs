//! Authenticated HTTP routes for per-principal preferences and command keybindings.
//! Every route resolves the caller via PR-20 sign-in tokens and rejects unauthenticated/revoked tokens with 401.

use crate::http::router::{AdmittedHttpRequest, HttpRouter, RoamHttpResponse, RouteConflictError, RouteHandler};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use crate::preferences::keybindings::{KeybindingsLayerMap, default_command_catalog};
use crate::preferences::store::{CURRENT_SCHEMA_VERSION, PreferenceError, PreferenceWrite, PreferencesStore};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const PREFERENCES_PATH: &str = "/_pi-roam/preferences";
pub const PREFERENCES_MIGRATE_PATH: &str = "/_pi-roam/preferences/migrate";
pub const COMMANDS_BINDINGS_PATH: &str = "/_pi-roam/commands/bindings";
pub const COMMANDS_KEYBINDINGS_JSON_PATH: &str = "/_pi-roam/commands/keybindings-json";
pub const COMMANDS_RESET_PATH: &str = "/_pi-roam/commands/reset";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetPreferenceBody {
    namespace: String,
    key: String,
    #[serde(default)]
    schema_version: Option<u32>,
    value: Value,
    #[serde(default)]
    expected_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeletePreferenceBody {
    namespace: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PutPersonalBindingsBody {
    changes: KeybindingsLayerMap,
    #[serde(default)]
    expected_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PutKeybindingsJsonBody {
    raw: String,
    #[serde(default)]
    expected_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetBindingsBody {
    #[serde(default)]
    command_id: Option<String>,
}

fn json_error(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let body = serde_json::to_vec(&json!({ "error": code, "message": message })).unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn map_pref_error(err: PreferenceError) -> RoamHttpResponse {
    match err {
        PreferenceError::InvalidInput(msg) => json_error(400, "invalid_input", &msg),
        PreferenceError::Forbidden(msg) => json_error(403, "forbidden", &msg),
        PreferenceError::Database(msg) => json_error(500, "database_error", &msg),
        PreferenceError::RevisionConflict {
            expected,
            current,
            record,
        } => {
            let body = serde_json::to_vec(&json!({
                "error": "revision_conflict",
                "expected": expected,
                "current": current,
                "record": record,
            }))
            .unwrap_or_else(|_| b"{}".to_vec());
            RoamHttpResponse::new(409, body)
                .with_header("Content-Type", "application/json; charset=utf-8")
                .with_header("Cache-Control", "no-store")
                .with_header("X-Content-Type-Options", "nosniff")
        }
    }
}

fn extract_query_param<'a>(query: Option<&'a str>, name: &str) -> Option<&'a str> {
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

/// Registers `/_pi-roam/preferences*` and `/_pi-roam/commands/*` (and their `/_p4/` mirrors).
pub fn register_preferences_routes(
    router: &HttpRouter,
    identity: Arc<IdentityStore>,
    store: Arc<PreferencesStore>,
) -> Result<(), RouteConflictError> {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();

    {
        let id = Arc::clone(&identity);
        let st = Arc::clone(&store);
        routes.insert(
            format!("GET {PREFERENCES_PATH}"),
            Arc::new(move |req| handle_get_preferences(&id, &st, req)),
        );
    }
    {
        let id = Arc::clone(&identity);
        let st = Arc::clone(&store);
        routes.insert(
            format!("PUT {PREFERENCES_PATH}"),
            Arc::new(move |req| handle_put_preference(&id, &st, req)),
        );
    }
    {
        let id = Arc::clone(&identity);
        let st = Arc::clone(&store);
        routes.insert(
            format!("DELETE {PREFERENCES_PATH}"),
            Arc::new(move |req| handle_delete_preference(&id, &st, req)),
        );
    }
    {
        let id = Arc::clone(&identity);
        let st = Arc::clone(&store);
        routes.insert(
            format!("POST {PREFERENCES_MIGRATE_PATH}"),
            Arc::new(move |req| handle_migrate_preferences(&id, &st, req)),
        );
    }
    {
        let id = Arc::clone(&identity);
        let st = Arc::clone(&store);
        routes.insert(
            format!("GET {COMMANDS_BINDINGS_PATH}"),
            Arc::new(move |req| handle_get_bindings(&id, &st, req)),
        );
    }
    {
        let id = Arc::clone(&identity);
        let st = Arc::clone(&store);
        routes.insert(
            format!("PUT {COMMANDS_BINDINGS_PATH}"),
            Arc::new(move |req| handle_put_bindings(&id, &st, req)),
        );
    }
    {
        let id = Arc::clone(&identity);
        let st = Arc::clone(&store);
        routes.insert(
            format!("PUT {COMMANDS_KEYBINDINGS_JSON_PATH}"),
            Arc::new(move |req| handle_put_keybindings_json(&id, &st, req)),
        );
    }
    {
        let id = Arc::clone(&identity);
        let st = Arc::clone(&store);
        routes.insert(
            format!("POST {COMMANDS_RESET_PATH}"),
            Arc::new(move |req| handle_reset_bindings(&id, &st, req)),
        );
    }

    router.register_base_routes("pi.preferences", routes)
}

fn handle_get_preferences(
    identity: &IdentityStore,
    store: &PreferencesStore,
    req: &AdmittedHttpRequest,
) -> RoamHttpResponse {
    let Ok(session) = authenticate_http_request(identity, req, wall_now_ms()) else {
        return json_error(401, "unauthorized", "valid sign-in token required");
    };
    let ns = extract_query_param(req.query.as_deref(), "namespace");
    match store.list(&session.person_id, ns) {
        Ok(records) => RoamHttpResponse::ok_json(&json!({
            "personId": session.person_id,
            "schemaVersion": CURRENT_SCHEMA_VERSION,
            "preferences": records,
        })),
        Err(err) => map_pref_error(err),
    }
}

fn handle_put_preference(
    identity: &IdentityStore,
    store: &PreferencesStore,
    req: &AdmittedHttpRequest,
) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    let Ok(session) = authenticate_http_request(identity, req, now_ms) else {
        return json_error(401, "unauthorized", "valid sign-in token required");
    };
    let Ok(body) = serde_json::from_slice::<SetPreferenceBody>(&req.body) else {
        return json_error(400, "invalid_json", "request body must be valid JSON");
    };
    let sv = body.schema_version.unwrap_or(CURRENT_SCHEMA_VERSION);
    match store.set(PreferenceWrite {
        person_id: &session.person_id,
        namespace: &body.namespace,
        key: &body.key,
        schema_version: sv,
        value: body.value,
        expected_revision: body.expected_revision,
        now_ms,
    }) {
        Ok(record) => RoamHttpResponse::ok_json(&json!({ "record": record })),
        Err(err) => map_pref_error(err),
    }
}

fn handle_delete_preference(
    identity: &IdentityStore,
    store: &PreferencesStore,
    req: &AdmittedHttpRequest,
) -> RoamHttpResponse {
    let Ok(session) = authenticate_http_request(identity, req, wall_now_ms()) else {
        return json_error(401, "unauthorized", "valid sign-in token required");
    };
    let Ok(body) = serde_json::from_slice::<DeletePreferenceBody>(&req.body) else {
        return json_error(400, "invalid_json", "request body must be valid JSON");
    };
    match store.delete(&session.person_id, &body.namespace, &body.key) {
        Ok(deleted) => RoamHttpResponse::ok_json(&json!({ "deleted": deleted })),
        Err(err) => map_pref_error(err),
    }
}

fn handle_migrate_preferences(
    identity: &IdentityStore,
    store: &PreferencesStore,
    req: &AdmittedHttpRequest,
) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    let Ok(session) = authenticate_http_request(identity, req, now_ms) else {
        return json_error(401, "unauthorized", "valid sign-in token required");
    };
    match store.migrate_v1_to_v2(&session.person_id, now_ms) {
        Ok(report) => RoamHttpResponse::ok_json(&json!({ "report": report })),
        Err(err) => map_pref_error(err),
    }
}

fn handle_get_bindings(
    identity: &IdentityStore,
    store: &PreferencesStore,
    req: &AdmittedHttpRequest,
) -> RoamHttpResponse {
    let Ok(session) = authenticate_http_request(identity, req, wall_now_ms()) else {
        return json_error(401, "unauthorized", "valid sign-in token required");
    };
    let catalog = default_command_catalog();
    match store.resolve_for_person(&session.person_id, &catalog) {
        Ok((resolved, personal_rev, json_rev, raw_json, personal, json_layer)) => RoamHttpResponse::ok_json(&json!({
            "personId": session.person_id,
            "role": session.role,
            "personalRevision": personal_rev,
            "keybindingsJsonRevision": json_rev,
            "keybindingsJsonRaw": raw_json,
            "personal": personal,
            "keybindingsJson": json_layer,
            "resolved": resolved,
        })),
        Err(err) => map_pref_error(err),
    }
}

fn handle_put_bindings(
    identity: &IdentityStore,
    store: &PreferencesStore,
    req: &AdmittedHttpRequest,
) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    let Ok(session) = authenticate_http_request(identity, req, now_ms) else {
        return json_error(401, "unauthorized", "valid sign-in token required");
    };
    let Ok(body) = serde_json::from_slice::<PutPersonalBindingsBody>(&req.body) else {
        return json_error(400, "invalid_json", "request body must be valid JSON");
    };
    match store.set_personal_keybindings(
        &session.person_id,
        session.role,
        &body.changes,
        body.expected_revision,
        now_ms,
    ) {
        Ok((personal, revision)) => {
            let catalog = default_command_catalog();
            let resolved = store
                .resolve_for_person(&session.person_id, &catalog)
                .map(|(r, _, _, _, _, _)| r)
                .ok();
            RoamHttpResponse::ok_json(&json!({
                "personId": session.person_id,
                "personalRevision": revision,
                "personal": personal,
                "resolved": resolved,
            }))
        }
        Err(err) => map_pref_error(err),
    }
}

fn handle_put_keybindings_json(
    identity: &IdentityStore,
    store: &PreferencesStore,
    req: &AdmittedHttpRequest,
) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    let Ok(session) = authenticate_http_request(identity, req, now_ms) else {
        return json_error(401, "unauthorized", "valid sign-in token required");
    };
    let Ok(body) = serde_json::from_slice::<PutKeybindingsJsonBody>(&req.body) else {
        return json_error(400, "invalid_json", "request body must be valid JSON");
    };
    match store.set_keybindings_json_layer(
        &session.person_id,
        session.role,
        &body.raw,
        body.expected_revision,
        now_ms,
    ) {
        Ok((parsed, revision)) => {
            let catalog = default_command_catalog();
            let resolved = store
                .resolve_for_person(&session.person_id, &catalog)
                .map(|(r, _, _, _, _, _)| r)
                .ok();
            RoamHttpResponse::ok_json(&json!({
                "personId": session.person_id,
                "keybindingsJsonRevision": revision,
                "keybindingsJson": parsed,
                "resolved": resolved,
            }))
        }
        Err(err) => map_pref_error(err),
    }
}

fn handle_reset_bindings(
    identity: &IdentityStore,
    store: &PreferencesStore,
    req: &AdmittedHttpRequest,
) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    let Ok(session) = authenticate_http_request(identity, req, now_ms) else {
        return json_error(401, "unauthorized", "valid sign-in token required");
    };
    let body = if req.body.is_empty() {
        ResetBindingsBody { command_id: None }
    } else {
        let Ok(parsed) = serde_json::from_slice::<ResetBindingsBody>(&req.body) else {
            return json_error(400, "invalid_json", "request body must be valid JSON");
        };
        parsed
    };
    match store.reset_keybindings(&session.person_id, body.command_id.as_deref(), now_ms) {
        Ok(()) => RoamHttpResponse::ok_json(&json!({ "reset": true, "commandId": body.command_id })),
        Err(err) => map_pref_error(err),
    }
}

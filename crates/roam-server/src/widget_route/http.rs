use crate::http::{AdmittedHttpRequest, HttpRouter, RoamHttpResponse, RouteHandler};
use crate::widget_route::store::{
    DEFAULT_PRINCIPAL, IssueLoadTokenInput, OpenFrameInput, SetPresenceInput, WidgetRouteService,
};
use crate::widget_route::types::{AskAnswer, StateDeltaOp, WidgetErrorReport, WidgetRouteError};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const WIDGETS_LIST_PATH: &str = "/_ultron-roam/widgets/list";
pub const WIDGETS_CREATE_PATH: &str = "/_ultron-roam/widgets/create";
pub const WIDGETS_VERSION_READ_PATH: &str = "/_ultron-roam/widgets/version/:widget_id/:version";
pub const WIDGETS_ACCESS_PATH: &str = "/_ultron-roam/widgets/access";
pub const WIDGETS_LOAD_TOKEN_PATH: &str = "/_ultron-roam/widgets/load-token";
pub const WIDGETS_FRAME_PATH: &str = "/_ultron-roam/widgets/frame/:widget_id/:version/:token";
pub const WIDGETS_STATE_PATH: &str = "/_ultron-roam/widgets/state/:widget_id";
pub const WIDGETS_PRESENCE_PATH: &str = "/_ultron-roam/widgets/presence/:widget_id";
pub const WIDGETS_SEND_PATH: &str = "/_ultron-roam/widgets/send/:widget_id";
pub const WIDGETS_ERRORS_PATH: &str = "/_ultron-roam/widgets/errors/:widget_id";
pub const WIDGETS_FRAMES_PATH: &str = "/_ultron-roam/widgets/frames/:widget_id";
pub const WIDGETS_RUN_PATH: &str = "/_ultron-roam/widgets/run/:widget_id";

const PRINCIPAL_HEADER: &str = "x-roam-principal";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateWidgetBody {
    widget_id: String,
    #[serde(default)]
    title: String,
    html: String,
    #[serde(default)]
    principal: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessBody {
    widget_id: String,
    principal: String,
    allow: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadTokenBody {
    widget_id: String,
    #[serde(default)]
    version: Option<u64>,
    #[serde(default)]
    principal: Option<String>,
    #[serde(default)]
    framer: Option<String>,
    #[serde(default)]
    ttl_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateOpsBody {
    ops: Vec<StateDeltaOp>,
    #[serde(default)]
    principal: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PresenceBody {
    frame_id: String,
    #[serde(default)]
    principal: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    visible: Option<bool>,
    #[serde(default)]
    json: Option<String>,
    #[serde(default)]
    clear: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendBody {
    id: String,
    #[serde(default)]
    frame_id: String,
    #[serde(default)]
    principal: Option<String>,
    json: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ErrorsBody {
    version: u64,
    #[serde(default)]
    principal: Option<String>,
    reports: Vec<WidgetErrorReport>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameLifecycleBody {
    action: String,
    frame_id: String,
    #[serde(default)]
    version: u64,
    #[serde(default)]
    principal: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    #[serde(default)]
    visible: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunBody {
    action: String,
    frame_id: String,
    #[serde(default)]
    principal: Option<String>,
    #[serde(default)]
    code: String,
    #[serde(default)]
    ask_id: String,
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    json: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

type WidgetHandlerFn = fn(&WidgetRouteService, &AdmittedHttpRequest) -> RoamHttpResponse;

fn bind_route(svc: &Arc<WidgetRouteService>, f: WidgetHandlerFn) -> RouteHandler {
    let service = Arc::clone(svc);
    Arc::new(move |req| f(&service, req))
}

pub fn register_widget_routes(router: &HttpRouter, service: Arc<WidgetRouteService>) {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();
    let specs: [(&str, &str, WidgetHandlerFn); 17] = [
        ("GET", WIDGETS_LIST_PATH, handle_list),
        ("POST", WIDGETS_CREATE_PATH, handle_create),
        ("GET", WIDGETS_VERSION_READ_PATH, handle_read_version),
        ("POST", WIDGETS_ACCESS_PATH, handle_access),
        ("POST", WIDGETS_LOAD_TOKEN_PATH, handle_load_token),
        ("GET", WIDGETS_FRAME_PATH, handle_serve_frame),
        ("GET", WIDGETS_STATE_PATH, handle_get_state),
        ("POST", WIDGETS_STATE_PATH, handle_post_state),
        ("GET", WIDGETS_PRESENCE_PATH, handle_get_presence),
        ("POST", WIDGETS_PRESENCE_PATH, handle_post_presence),
        ("GET", WIDGETS_SEND_PATH, handle_get_send),
        ("POST", WIDGETS_SEND_PATH, handle_post_send),
        ("GET", WIDGETS_ERRORS_PATH, handle_get_errors),
        ("POST", WIDGETS_ERRORS_PATH, handle_post_errors),
        ("GET", WIDGETS_FRAMES_PATH, handle_get_frames),
        ("POST", WIDGETS_FRAMES_PATH, handle_post_frames),
        ("POST", WIDGETS_RUN_PATH, handle_run),
    ];
    for (method, path, handler) in specs {
        routes.insert(format!("{method} {path}"), bind_route(&service, handler));
    }
    let _ = router.register_base_routes("pi.html-widgets", routes);
}

fn json_or_err(result: Result<Value, WidgetRouteError>) -> RoamHttpResponse {
    match result {
        Ok(value) => RoamHttpResponse::ok_json(&value),
        Err(err) => err_response(err),
    }
}

fn widget_get(
    req: &AdmittedHttpRequest,
    marker: &str,
    f: impl FnOnce(&str, &str) -> Result<Value, WidgetRouteError>,
) -> RoamHttpResponse {
    let Some(widget_id) = parse_one_param(&req.path, marker) else {
        return err_response(WidgetRouteError::BadRequest("invalid widget path".to_owned()));
    };
    let principal = resolve_principal(req, None);
    json_or_err(f(&widget_id, &principal))
}

fn handle_list(svc: &WidgetRouteService, _req: &AdmittedHttpRequest) -> RoamHttpResponse {
    json_or_err(svc.list_widgets().map(|widgets| json!({ "widgets": widgets })))
}

fn handle_create(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let body: CreateWidgetBody = match parse_json_body(req) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let principal = resolve_principal(req, body.principal.as_deref());
    json_or_err(
        svc.create_or_update_widget(
            &body.widget_id,
            &body.title,
            &body.html,
            &principal,
            WidgetRouteService::now_ms(),
        )
        .map(|record| {
            json!({
                "widgetId": body.widget_id,
                "version": record.version,
                "sha256": record.sha256,
                "writtenAtMs": record.written_at_ms,
            })
        }),
    )
}

fn handle_read_version(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let Some((widget_id, version)) = parse_two_params(&req.path, "/widgets/version/") else {
        return err_response(WidgetRouteError::BadRequest("invalid version path".to_owned()));
    };
    let Ok(version_num) = version.parse::<u64>() else {
        return err_response(WidgetRouteError::BadRequest("invalid version number".to_owned()));
    };
    let principal = resolve_principal(req, None);
    json_or_err(svc.get_version(&widget_id, version_num, &principal).map(|r| json!(r)))
}

fn handle_access(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let body: AccessBody = match parse_json_body(req) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    json_or_err(
        svc.set_read_access(&body.widget_id, &body.principal, body.allow)
            .map(|aborted_frames| {
                json!({
                    "widgetId": body.widget_id,
                    "principal": body.principal,
                    "allow": body.allow,
                    "abortedFrames": aborted_frames,
                })
            }),
    )
}

fn handle_load_token(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let body: LoadTokenBody = match parse_json_body(req) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let principal = resolve_principal(req, body.principal.as_deref());
    let framer = body.framer.as_deref().or_else(|| header_value(req, "x-roam-framer"));
    let input = IssueLoadTokenInput {
        widget_id: &body.widget_id,
        version: body.version,
        principal: &principal,
        framer_origin: framer,
        now_ms: WidgetRouteService::now_ms(),
        ttl_ms: body.ttl_ms,
    };
    json_or_err(svc.issue_load_token(input).map(|issued| json!(issued)))
}

fn handle_serve_frame(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let Some((widget_id, version_str, token)) = parse_three_params(&req.path, "/widgets/frame/") else {
        return err_response(WidgetRouteError::Forbidden("invalid widget frame URL".to_owned()));
    };
    let Ok(version) = version_str.parse::<u64>() else {
        return err_response(WidgetRouteError::Forbidden("invalid widget version".to_owned()));
    };
    match svc.consume_load_token_and_serve(&widget_id, version, &token, WidgetRouteService::now_ms()) {
        Ok(served) => {
            let mut resp = RoamHttpResponse::new(200, served.html.into_bytes())
                .with_header("Content-Type", "text/html; charset=utf-8");
            for (name, value) in served.headers {
                resp = resp.with_header(name, value);
            }
            resp
        }
        Err(err) => err_response(err),
    }
}

fn handle_get_state(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    widget_get(req, "/widgets/state/", |id, principal| {
        svc.get_state(id, principal).map(|s| json!(s))
    })
}

fn handle_post_state(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let Some(widget_id) = parse_one_param(&req.path, "/widgets/state/") else {
        return err_response(WidgetRouteError::BadRequest("invalid state path".to_owned()));
    };
    let body: StateOpsBody = match parse_json_body(req) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let principal = resolve_principal(req, body.principal.as_deref());
    json_or_err(svc.apply_state_ops(&widget_id, &principal, &body.ops).map(|s| json!(s)))
}

fn handle_get_presence(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    widget_get(req, "/widgets/presence/", |id, principal| {
        svc.list_presence(id, principal, WidgetRouteService::now_ms())
            .map(|people| json!({ "people": people }))
    })
}

fn handle_post_presence(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let Some(widget_id) = parse_one_param(&req.path, "/widgets/presence/") else {
        return err_response(WidgetRouteError::BadRequest("invalid presence path".to_owned()));
    };
    let body: PresenceBody = match parse_json_body(req) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if body.clear {
        return json_or_err(
            svc.clear_presence(&widget_id, &body.frame_id)
                .map(|()| json!({ "cleared": true })),
        );
    }
    let principal = resolve_principal(req, body.principal.as_deref());
    let input = SetPresenceInput {
        widget_id: &widget_id,
        frame_id: &body.frame_id,
        principal: &principal,
        name: &body.name,
        visible: body.visible.unwrap_or(true),
        value_json: body.json.as_deref().unwrap_or("null"),
        now_ms: WidgetRouteService::now_ms(),
    };
    json_or_err(svc.set_presence(input).map(|people| json!({ "people": people })))
}

fn handle_get_send(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    widget_get(req, "/widgets/send/", |id, principal| {
        svc.list_sends(id, principal).map(|sends| json!({ "sends": sends }))
    })
}

fn handle_post_send(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let Some(widget_id) = parse_one_param(&req.path, "/widgets/send/") else {
        return err_response(WidgetRouteError::BadRequest("invalid send path".to_owned()));
    };
    let body: SendBody = match parse_json_body(req) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let principal = resolve_principal(req, body.principal.as_deref());
    json_or_err(
        svc.record_send(
            &widget_id,
            &body.frame_id,
            &principal,
            &body.id,
            &body.json,
            WidgetRouteService::now_ms(),
        )
        .map(|record| json!({ "ok": true, "record": record })),
    )
}

fn handle_get_errors(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    widget_get(req, "/widgets/errors/", |id, principal| {
        svc.list_errors(id, principal)
            .map(|(version, errors)| json!({ "version": version, "errors": errors }))
    })
}

fn handle_post_errors(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let Some(widget_id) = parse_one_param(&req.path, "/widgets/errors/") else {
        return err_response(WidgetRouteError::BadRequest("invalid errors path".to_owned()));
    };
    let body: ErrorsBody = match parse_json_body(req) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let principal = resolve_principal(req, body.principal.as_deref());
    json_or_err(
        svc.record_errors(
            &widget_id,
            body.version,
            &principal,
            &body.reports,
            WidgetRouteService::now_ms(),
        )
        .map(|errors| json!({ "errors": errors })),
    )
}

fn handle_get_frames(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    widget_get(req, "/widgets/frames/", |id, principal| {
        svc.list_frames(id, principal).map(|frames| json!({ "frames": frames }))
    })
}

fn handle_post_frames(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let Some(widget_id) = parse_one_param(&req.path, "/widgets/frames/") else {
        return err_response(WidgetRouteError::BadRequest("invalid frames path".to_owned()));
    };
    let body: FrameLifecycleBody = match parse_json_body(req) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let principal = resolve_principal(req, body.principal.as_deref());
    match body.action.as_str() {
        "open" => {
            let input = OpenFrameInput {
                widget_id: &widget_id,
                version: body.version,
                frame_id: &body.frame_id,
                principal: &principal,
                name: &body.name,
                width: body.width,
                height: body.height,
                visible: body.visible.unwrap_or(true),
                now_ms: WidgetRouteService::now_ms(),
            };
            json_or_err(svc.open_frame(input).map(|frame| json!({ "frame": frame })))
        }
        "close" => json_or_err(
            svc.close_frame(&widget_id, &body.frame_id)
                .map(|closed| json!({ "closed": closed })),
        ),
        _ => err_response(WidgetRouteError::BadRequest("unknown frame action".to_owned())),
    }
}

fn handle_run(svc: &WidgetRouteService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let Some(widget_id) = parse_one_param(&req.path, "/widgets/run/") else {
        return err_response(WidgetRouteError::BadRequest("invalid run path".to_owned()));
    };
    let body: RunBody = match parse_json_body(req) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let principal = resolve_principal(req, body.principal.as_deref());
    match body.action.as_str() {
        "ask" => json_or_err(
            svc.submit_ask(
                &widget_id,
                &body.frame_id,
                &principal,
                &body.code,
                WidgetRouteService::now_ms(),
            )
            .map(|ask| json!({ "ask": ask })),
        ),
        "poll" => json_or_err(
            svc.take_pending_asks(&widget_id, &body.frame_id, &principal)
                .map(|asks| json!({ "asks": asks })),
        ),
        "answer" => {
            let answer = AskAnswer {
                id: body.ask_id,
                ok: body.ok,
                json: body.json,
                error: body.error,
            };
            json_or_err(
                svc.submit_answer(&widget_id, &body.frame_id, &principal, answer)
                    .map(|()| json!({ "ok": true })),
            )
        }
        "take-answer" => json_or_err(
            svc.take_answer(&widget_id, &body.ask_id)
                .map(|answer| json!({ "answer": answer })),
        ),
        _ => err_response(WidgetRouteError::BadRequest("unknown run action".to_owned())),
    }
}

fn parse_json_body<T: for<'de> Deserialize<'de>>(req: &AdmittedHttpRequest) -> Result<T, RoamHttpResponse> {
    serde_json::from_slice(&req.body)
        .map_err(|err| err_response(WidgetRouteError::BadRequest(format!("invalid JSON body: {err}"))))
}

fn resolve_principal(req: &AdmittedHttpRequest, explicit: Option<&str>) -> String {
    if let Some(p) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return p.to_owned();
    }
    if let Some(p) = header_value(req, PRINCIPAL_HEADER)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return p.to_owned();
    }
    if let Some(q) = &req.query {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k == "principal"
                && !v.is_empty()
            {
                return v.to_owned();
            }
        }
    }
    DEFAULT_PRINCIPAL.to_owned()
}

fn header_value<'a>(req: &'a AdmittedHttpRequest, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn parse_one_param(path: &str, marker: &str) -> Option<String> {
    let idx = path.find(marker)?;
    let rest = &path[idx + marker.len()..];
    if rest.is_empty() || rest.contains('/') {
        return None;
    }
    Some(rest.to_owned())
}

fn parse_two_params(path: &str, marker: &str) -> Option<(String, String)> {
    let idx = path.find(marker)?;
    let rest = &path[idx + marker.len()..];
    let mut parts = rest.split('/');
    let a = parts.next().filter(|s| !s.is_empty())?;
    let b = parts.next().filter(|s| !s.is_empty())?;
    if parts.next().is_some() {
        return None;
    }
    Some((a.to_owned(), b.to_owned()))
}

fn parse_three_params(path: &str, marker: &str) -> Option<(String, String, String)> {
    let idx = path.find(marker)?;
    let rest = &path[idx + marker.len()..];
    let mut parts = rest.split('/');
    let a = parts.next().filter(|s| !s.is_empty())?;
    let b = parts.next().filter(|s| !s.is_empty())?;
    let c = parts.next().filter(|s| !s.is_empty())?;
    if parts.next().is_some() {
        return None;
    }
    Some((a.to_owned(), b.to_owned(), c.to_owned()))
}

fn err_response(err: WidgetRouteError) -> RoamHttpResponse {
    let status = err.status_code();
    let body: Value = json!({ "error": err.to_string(), "status": status });
    let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| b"{\"error\":\"internal\"}".to_vec());
    RoamHttpResponse::new(status, bytes)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

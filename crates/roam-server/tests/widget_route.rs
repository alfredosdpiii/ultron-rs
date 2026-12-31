use roam_core::ports::AdmittedOrigin;
use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, ReactorConfig};
use roam_server::http::{AdmittedHttpRequest, HttpRouter};
use roam_server::origin::{HostPolicy, SharedHostPolicy, SignInLinks};
use roam_server::widget_route::{
    AskAnswer, DEFAULT_PRESENCE_TTL_MS, ERROR_MAX, ERRORS_MAX, FRAME_CSP, IssueLoadTokenInput, OpenFrameInput,
    PRESENCE_MAX, RUN_VALUE_MAX, SEND_MAX, STATE_OPS_MAX, SetPresenceInput, StateDeltaOp, WIDGET_BYTES_MAX,
    WidgetErrorKind, WidgetErrorReport, WidgetRouteError, WidgetRouteService, frame_headers, framed_page,
    redact_error_text, register_widget_routes, validate_framer_origin,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

fn make_req(method: &str, path: &str, body: Value, principal: Option<&str>) -> AdmittedHttpRequest {
    let mut headers = Vec::new();
    if let Some(p) = principal {
        headers.push(("x-roam-principal".to_owned(), p.to_owned()));
    }
    let body_bytes = if body.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(&body).expect("serialize request body")
    };
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8799);
    AdmittedHttpRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        query: None,
        headers,
        body: body_bytes,
        admitted: AdmittedOrigin {
            host: "127.0.0.1:8799".to_owned(),
            origin: "http://127.0.0.1:8799".to_owned(),
        },
        peer: addr,
        local: addr,
    }
}

fn dispatch(router: &HttpRouter, req: AdmittedHttpRequest) -> roam_server::http::RoamHttpResponse {
    let parsed = roam_server::http::ParsedHttpRequest {
        method: req.method,
        raw_target: req.path.clone(),
        path: req.path,
        query: req.query,
        version: "HTTP/1.1".to_owned(),
        headers: req.headers,
        body: req.body,
        leftover: Vec::new(),
    };
    router.dispatch_http(parsed, req.admitted, req.peer, req.local)
}

#[test]
fn widget_route_immutable_versions_and_size_bound() {
    let svc = WidgetRouteService::new();
    let v1 = svc
        .create_or_update_widget(
            "chart-1",
            "Chart",
            "<!doctype html><html><body>v1</body></html>",
            "alice",
            1000,
        )
        .expect("create v1");
    assert_eq!(v1.version, 1);

    let v2 = svc
        .create_or_update_widget(
            "chart-1",
            "Chart",
            "<!doctype html><html><body>v2</body></html>",
            "alice",
            2000,
        )
        .expect("create v2");
    assert_eq!(v2.version, 2);
    assert_ne!(v1.sha256, v2.sha256);

    let read_v1 = svc.get_version("chart-1", 1, "alice").expect("read v1");
    let read_v2 = svc.get_version("chart-1", 2, "alice").expect("read v2");
    assert_eq!(read_v1.html, v1.html, "v1 must remain immutable");
    assert_eq!(read_v2.html, v2.html);

    let oversized = "x".repeat(WIDGET_BYTES_MAX + 1);
    let err = svc
        .create_or_update_widget("chart-1", "TooBig", &oversized, "alice", 3000)
        .expect_err("oversized widget must be rejected");
    assert_eq!(err.status_code(), 413);
}

#[test]
fn widget_route_one_time_token_single_use_and_read_withdrawal_abort() {
    let svc = WidgetRouteService::new();
    svc.create_or_update_widget(
        "w-sec",
        "Sec",
        "<!doctype html><html><body>hi</body></html>",
        "alice",
        1000,
    )
    .expect("create widget");

    let denied = svc
        .issue_load_token(IssueLoadTokenInput {
            widget_id: "w-sec",
            version: Some(1),
            principal: "mallory",
            framer_origin: None,
            now_ms: 1000,
            ttl_ms: Some(10_000),
        })
        .expect_err("mallory lacks read access");
    assert_eq!(denied.status_code(), 403);

    let tok1 = svc
        .issue_load_token(IssueLoadTokenInput {
            widget_id: "w-sec",
            version: Some(1),
            principal: "alice",
            framer_origin: None,
            now_ms: 1000,
            ttl_ms: Some(10_000),
        })
        .expect("issue tok1");
    let served = svc
        .consume_load_token_and_serve("w-sec", 1, &tok1.token, 1100)
        .expect("first consume succeeds");
    assert!(served.html.starts_with("<!doctype html><script>"));
    assert!(served.html.contains("pi.html-widgets"));

    let replay = svc
        .consume_load_token_and_serve("w-sec", 1, &tok1.token, 1200)
        .expect_err("token replay must fail");
    assert_eq!(replay.status_code(), 403);

    svc.open_frame(OpenFrameInput {
        widget_id: "w-sec",
        version: 1,
        frame_id: "frame-a",
        principal: "alice",
        name: "Alice",
        width: 800,
        height: 600,
        visible: true,
        now_ms: 1300,
    })
    .expect("open frame");
    svc.set_presence(SetPresenceInput {
        widget_id: "w-sec",
        frame_id: "frame-a",
        principal: "alice",
        name: "Alice",
        visible: true,
        value_json: r#"{"cursor":1}"#,
        now_ms: 1300,
    })
    .expect("set presence");
    let tok2 = svc
        .issue_load_token(IssueLoadTokenInput {
            widget_id: "w-sec",
            version: Some(1),
            principal: "alice",
            framer_origin: None,
            now_ms: 1300,
            ttl_ms: Some(10_000),
        })
        .expect("issue tok2");

    let aborted = svc.set_read_access("w-sec", "alice", false).expect("revoke read");
    assert_eq!(aborted, 1, "revoking Read must abort active frame");

    let post_revoke = svc
        .consume_load_token_and_serve("w-sec", 1, &tok2.token, 1400)
        .expect_err("revoked principal token must return 403");
    assert_eq!(post_revoke.status_code(), 403);

    assert!(svc.list_frames("w-sec", "owner").expect("list frames").is_empty());
    assert!(
        svc.list_presence("w-sec", "owner", 1400)
            .expect("list presence")
            .is_empty()
    );
}

#[test]
fn widget_route_dual_sandbox_headers_standalone_and_radius_framer() {
    let standalone = frame_headers(None);
    let csp = standalone
        .iter()
        .find(|(k, _)| k == "Content-Security-Policy")
        .map(|(_, v)| v.as_str())
        .expect("standalone CSP");
    assert_eq!(csp, format!("{FRAME_CSP}; frame-ancestors 'self'"));
    assert!(csp.contains("sandbox allow-scripts allow-modals"));
    assert!(!csp.contains("allow-same-origin"));
    assert!(
        standalone
            .iter()
            .any(|(k, v)| k == "X-Frame-Options" && v == "SAMEORIGIN")
    );
    assert!(standalone.iter().any(|(k, v)| k == "Cache-Control" && v == "no-store"));
    assert!(
        standalone
            .iter()
            .any(|(k, v)| k == "X-Content-Type-Options" && v == "nosniff")
    );

    let framed = frame_headers(Some("https://radius.example:8443"));
    let framed_csp = framed
        .iter()
        .find(|(k, _)| k == "Content-Security-Policy")
        .map(|(_, v)| v.as_str())
        .expect("framed CSP");
    assert_eq!(
        framed_csp,
        format!("{FRAME_CSP}; frame-ancestors 'self' https://radius.example:8443")
    );
    assert!(
        !framed.iter().any(|(k, _)| k == "X-Frame-Options"),
        "framed Radius response relies on frame-ancestors without X-Frame-Options"
    );

    assert!(validate_framer_origin("https://radius.example").is_some());
    assert!(validate_framer_origin("http://127.0.0.1:8799").is_some());
    assert!(validate_framer_origin("https://evil.example/path").is_none());
    assert!(validate_framer_origin("https://evil.example; script-src *").is_none());
    assert!(validate_framer_origin("javascript:alert(1)").is_none());
}

#[test]
fn widget_route_url_redaction_and_error_deduplication() {
    let secret_url = "http://127.0.0.1:8799/_ultron-roam/widgets/frame/w1/1/SUPER_SECRET_TOKEN_XYZ";
    let raw = format!("TypeError at {secret_url}:42:7");
    let redacted = redact_error_text(&raw, Some(secret_url));
    assert!(!redacted.contains("SUPER_SECRET_TOKEN_XYZ"));
    assert!(redacted.contains("widget:42:7"));

    let long_err = "e".repeat(ERROR_MAX + 500);
    assert_eq!(redact_error_text(&long_err, None).chars().count(), ERROR_MAX);

    let svc = WidgetRouteService::new();
    svc.create_or_update_widget("w-err", "Err", "<html><body>err</body></html>", "owner", 1000)
        .expect("create");
    let reports = vec![
        WidgetErrorReport {
            kind: WidgetErrorKind::Uncaught,
            text: format!("Boom at {secret_url}:10:1"),
        },
        WidgetErrorReport {
            kind: WidgetErrorKind::Uncaught,
            text: "Boom at http://127.0.0.1:8799/_ultron-roam/widgets/frame/w1/1/ANOTHER_TOKEN:10:1".to_owned(),
        },
    ];
    let stored = svc
        .record_errors("w-err", 1, "owner", &reports, 1000)
        .expect("record errors");
    assert_eq!(
        stored.len(),
        1,
        "identical redacted errors must deduplicate across opens"
    );
    assert_eq!(stored[0].count, 2);
    assert!(!stored[0].text.contains("SUPER_SECRET_TOKEN_XYZ"));
    assert!(!stored[0].text.contains("ANOTHER_TOKEN"));

    let many: Vec<WidgetErrorReport> = (0..(ERRORS_MAX + 5))
        .map(|i| WidgetErrorReport {
            kind: WidgetErrorKind::Console,
            text: format!("err-{i}"),
        })
        .collect();
    let capped = svc.record_errors("w-err", 1, "owner", &many, 2000).expect("cap errors");
    assert_eq!(capped.len(), ERRORS_MAX);
}

#[test]
fn widget_route_state_presence_send_run_and_http_dispatch() {
    let svc = Arc::new(WidgetRouteService::new());
    let shared = SharedHostPolicy::new(HostPolicy::new(), Arc::new(SignInLinks::new()));
    let router = HttpRouter::new(shared, ChordReactor::new(ReactorConfig::standard()), WsConfig::chord());
    register_widget_routes(&router, Arc::clone(&svc));

    let create_resp = dispatch(
        &router,
        make_req(
            "POST",
            "/_ultron-roam/widgets/create",
            json!({ "widgetId": "demo", "title": "Demo", "html": "<!doctype html><html><body>ok</body></html>" }),
            Some("owner"),
        ),
    );
    assert_eq!(create_resp.status, 200);

    let tok_resp = dispatch(
        &router,
        make_req(
            "POST",
            "/_ultron-roam/widgets/load-token",
            json!({ "widgetId": "demo", "version": 1 }),
            Some("owner"),
        ),
    );
    assert_eq!(tok_resp.status, 200);
    let tok_json: Value = serde_json::from_slice(&tok_resp.body).expect("parse token json");
    let load_url = tok_json["loadUrl"].as_str().expect("loadUrl");

    let frame_resp = dispatch(&router, make_req("GET", load_url, Value::Null, None));
    assert_eq!(frame_resp.status, 200);
    assert!(
        frame_resp
            .headers
            .iter()
            .any(|(k, v)| k == "Content-Security-Policy" && v.contains("sandbox allow-scripts allow-modals"))
    );
    assert!(
        frame_resp
            .headers
            .iter()
            .any(|(k, v)| k == "X-Frame-Options" && v == "SAMEORIGIN")
    );
    let replay_resp = dispatch(&router, make_req("GET", load_url, Value::Null, None));
    assert_eq!(replay_resp.status, 403);

    let state_resp = dispatch(
        &router,
        make_req(
            "POST",
            "/_ultron-roam/widgets/state/demo",
            json!({
                "ops": [
                    { "op": "set", "key": "count", "value": 1 },
                    { "op": "increment", "key": "count", "delta": 4.0 },
                    { "op": "merge", "values": { "label": "ready", "temp": true } },
                    { "op": "delete", "key": "temp" }
                ]
            }),
            Some("owner"),
        ),
    );
    assert_eq!(state_resp.status, 200);
    let state_json: Value = serde_json::from_slice(&state_resp.body).expect("state json");
    assert_eq!(state_json["revision"], 1);
    assert_eq!(state_json["value"]["count"], 5.0);
    assert_eq!(state_json["value"]["label"], "ready");
    assert!(state_json["value"].get("temp").is_none());

    let too_many_ops: Vec<StateDeltaOp> = (0..=STATE_OPS_MAX)
        .map(|i| StateDeltaOp::Set {
            key: format!("k{i}"),
            value: json!(i),
        })
        .collect();
    assert_eq!(
        svc.apply_state_ops("demo", "owner", &too_many_ops)
            .expect_err("too many ops")
            .status_code(),
        400
    );

    svc.set_presence(SetPresenceInput {
        widget_id: "demo",
        frame_id: "f1",
        principal: "owner",
        name: "Owner",
        visible: true,
        value_json: r#"{"x":10}"#,
        now_ms: 1_000,
    })
    .expect("set presence");
    assert_eq!(svc.list_presence("demo", "owner", 1_500).expect("present").len(), 1);
    assert!(
        svc.list_presence("demo", "owner", 1_000 + DEFAULT_PRESENCE_TTL_MS + 1)
            .expect("pruned")
            .is_empty()
    );
    assert_eq!(
        svc.set_presence(SetPresenceInput {
            widget_id: "demo",
            frame_id: "f1",
            principal: "owner",
            name: "Owner",
            visible: true,
            value_json: &format!("\"{}\"", "a".repeat(PRESENCE_MAX)),
            now_ms: 2_000,
        })
        .expect_err("presence max")
        .status_code(),
        413
    );

    let send_ok = svc
        .record_send("demo", "f1", "owner", "s1", r#"{"hello":"world"}"#, 2_000)
        .expect("send ok");
    assert_eq!(send_ok.id, "s1");
    let big_send = format!("\"{}\"", "s".repeat(SEND_MAX));
    assert_eq!(
        svc.record_send("demo", "f1", "owner", "s2", &big_send, 2_000)
            .expect_err("send max")
            .status_code(),
        413
    );

    svc.open_frame(OpenFrameInput {
        widget_id: "demo",
        version: 1,
        frame_id: "f1",
        principal: "owner",
        name: "Owner",
        width: 400,
        height: 300,
        visible: true,
        now_ms: 2_000,
    })
    .expect("open f1");
    let ask = svc.submit_ask("demo", "f1", "owner", "return 42;", 2_100).expect("ask");
    let polled = svc.take_pending_asks("demo", "f1", "owner").expect("poll");
    assert_eq!(polled.len(), 1);
    assert_eq!(polled[0].id, ask.id);
    svc.submit_answer(
        "demo",
        "f1",
        "owner",
        AskAnswer {
            id: ask.id.clone(),
            ok: true,
            json: Some("x".repeat(RUN_VALUE_MAX + 1)),
            error: None,
        },
    )
    .expect("submit oversized answer");
    let ans = svc.take_answer("demo", &ask.id).expect("take").expect("some answer");
    assert!(!ans.ok, "oversized run answer must convert to error");
    assert!(ans.json.is_none());

    let page = framed_page("<!-- comment -->\n<!DOCTYPE html><html><body>hi</body></html>");
    assert!(page.starts_with("<!-- comment -->\n<!DOCTYPE html><script>"));
    let _ = BTreeMap::<String, Value>::new();
    let _ = WidgetRouteError::BadRequest(String::new());
}

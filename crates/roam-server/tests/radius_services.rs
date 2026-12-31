//! Integration tests, live no-charge gateway twin E2E, and warm dispatch overhead benchmark for PR-53.

use roam_core::id::MachineId;
use roam_core::ports::machine::{
    ForwardOpen, ForwardPublic, Machine, MachineAccess, MachineConnector, MachineStatus, PortCarrier as CorePortCarrier,
};
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::forward::carrier::PortCarrier;
use roam_server::forward::types::{ForwardState, ForwardVisibility};
use roam_server::identity::wall_now_ms;
use roam_server::lease::PeerAuthPolicy;
use roam_server::radius::{
    ExecutionTarget, GatewayMcpCallRequest, GatewayModelCallRequest, RadiusAuthGate, RadiusServiceError,
    RadiusServicesManager, RemoteAccessPolicy, RemoteFileOp, SessionExecutionContext,
};
use roam_server::terminal_attach::types::TerminalState;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn short_tmp_base() -> PathBuf {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return path;
            }
        }
    }
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(&path).expect("mkdir target tmp");
    path
}

async fn boot_test_server() -> (TempDir, BootedServer) {
    let td = TempDir::new_in(short_tmp_base()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let data_dir = td.path().join("data");
    let state_dir = td.path().join("state");
    let runtime_dir = td.path().join("rt");
    for d in [&data_dir, &state_dir, &runtime_dir] {
        fs::create_dir_all(d).expect("mkdir");
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir,
            state_dir,
            runtime_dir: Some(runtime_dir),
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        version: "1.0.2-test".to_owned(),
        build: Some("radius-services-it".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    let server = BootedServer::boot(cfg).await.expect("boot server");
    (td, server)
}

async fn http_json(port: u16, method: &str, path: &str, bearer: Option<&str>, body: Option<&Value>) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect http");
    let payload = body.map_or_default(ToString::to_string);
    let auth_hdr = bearer.map_or_default(|t| format!("Authorization: Bearer {t}\r\n"));
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n{auth_hdr}Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(req.as_bytes()).await.expect("write http");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read http");
    let text = String::from_utf8_lossy(&raw);
    let (head, body_str) = text.split_once("\r\n\r\n").expect("http split");
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("http status");
    let json_val = serde_json::from_str(body_str).unwrap_or(Value::Null);
    (status, json_val)
}

fn full_perms() -> Vec<String> {
    vec![
        "machines.select".to_owned(),
        "machines.allocate".to_owned(),
        "machines.attach".to_owned(),
        "machines.suspend".to_owned(),
        "machines.delete".to_owned(),
        "models.call".to_owned(),
        "mcp.call".to_owned(),
        "files.op".to_owned(),
        "terminals.attach".to_owned(),
        "forwards.open".to_owned(),
        "forwards.withdraw".to_owned(),
        "radius.stream".to_owned(),
    ]
}

struct GatewayTwin {
    origin: String,
    revoked: Arc<AtomicBool>,
    call_count: Arc<AtomicUsize>,
    handle: tokio::task::JoinHandle<()>,
}

impl GatewayTwin {
    fn stop(self) {
        self.handle.abort();
    }
}

async fn start_no_charge_gateway_twin(simulated_rtt_ms: u64) -> GatewayTwin {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind twin");
    let port = listener.local_addr().expect("twin addr").port();
    let revoked = Arc::new(AtomicBool::new(false));
    let call_count = Arc::new(AtomicUsize::new(0));
    let revoked_bg = Arc::clone(&revoked);
    let count_bg = Arc::clone(&call_count);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let revoked_req = Arc::clone(&revoked_bg);
            let count_req = Arc::clone(&count_bg);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let text = String::from_utf8_lossy(&buf[..n]);
                let first_line = text.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                if simulated_rtt_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(simulated_rtt_ms)).await;
                }
                count_req.fetch_add(1, Ordering::SeqCst);

                let (status, payload) = if revoked_req.load(Ordering::SeqCst) {
                    (
                        401u16,
                        json!({
                            "ok": false,
                            "code": "radius_account_revoked",
                            "error": "gateway token revoked",
                            "gatewayRttMs": simulated_rtt_ms,
                        }),
                    )
                } else {
                    match path {
                        "/v1/models/call" => (
                            200u16,
                            json!({
                                "ok": true,
                                "outputText": "twin-model-reply",
                                "tokensUsed": 24,
                                "costMicros": 0,
                                "gatewayRttMs": simulated_rtt_ms,
                            }),
                        ),
                        "/v1/mcp/call" => (
                            200u16,
                            json!({
                                "ok": true,
                                "result": { "tool": "radius_echo", "pong": true },
                                "gatewayRttMs": simulated_rtt_ms,
                            }),
                        ),
                        "/v1/files/op" => (
                            200u16,
                            json!({
                                "ok": true,
                                "gatewayRttMs": simulated_rtt_ms,
                            }),
                        ),
                        "/v1/terminals/reconnect" => (
                            200u16,
                            json!({
                                "ok": true,
                                "reconnected": true,
                                "gatewayRttMs": simulated_rtt_ms,
                            }),
                        ),
                        "/v1/forwards/open" => (
                            200u16,
                            json!({
                                "ok": true,
                                "opened": true,
                                "gatewayRttMs": simulated_rtt_ms,
                            }),
                        ),
                        _ => (
                            200u16,
                            json!({
                                "ok": true,
                                "gatewayRttMs": simulated_rtt_ms,
                            }),
                        ),
                    }
                };
                let body = payload.to_string();
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nX-Radius-Gateway-Rtt-Ms: {simulated_rtt_ms}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    GatewayTwin {
        origin: format!("http://127.0.0.1:{port}"),
        revoked,
        call_count,
        handle,
    }
}

#[tokio::test]
async fn radius_services_policy_quotas_billing_loss_exposure_and_orphan_cleanup() {
    let mgr = RadiusServicesManager::new();
    let now = 10_000u64;
    let ctx = SessionExecutionContext::radius("sess-alpha", "principal-owner", full_perms(), None);

    // Signed-out catalog reports unavailable and dispatch fails closed without fallback.
    let cat0 = mgr.catalog(now).expect("catalog");
    assert!(!cat0.available);
    assert_eq!(cat0.auth_gate, RadiusAuthGate::SignedOut);
    let err = mgr
        .call_model(
            &ctx,
            &GatewayModelCallRequest {
                model_id: "radius/gpt-5.4-mini".to_owned(),
                prompt: "hi".to_owned(),
                max_tokens: 16,
            },
            now,
        )
        .await
        .expect_err("signed out must fail");
    assert!(matches!(err, RadiusServiceError::NotAuthorized(_)));
    assert_eq!(mgr.fallback_attempts_blocked(), 1);

    mgr.authorize_gateway(None, "tok-1", now + 3_600_000, false)
        .expect("authorize");

    // ThisDevice target is forbidden on Radius adapter (no silent fallback).
    let this_dev_ctx = SessionExecutionContext {
        session_id: "sess-alpha".to_owned(),
        principal_id: "principal-owner".to_owned(),
        permissions: full_perms().into_iter().collect(),
        target: ExecutionTarget::ThisDevice,
    };
    let fb_err = mgr
        .remote_file_op(&this_dev_ctx, None, &RemoteFileOp::List { path: "/".to_owned() }, now)
        .await
        .expect_err("ThisDevice target rejected");
    assert_eq!(fb_err, RadiusServiceError::FallbackForbidden);

    // Missing permission is rejected while preserving session identity.
    let limited_ctx = SessionExecutionContext::radius("sess-limited", "principal-guest", vec![], None);
    let perm_err = mgr
        .allocate_machine(&limited_ctx, "m1", Some("Box 1"), now)
        .expect_err("permission denied");
    assert!(matches!(
        perm_err,
        RadiusServiceError::PermissionDenied { ref session_id, .. } if session_id == "sess-limited"
    ));

    // No selected machine denial before allocating any machine.
    let no_mach = mgr
        .remote_file_op(&ctx, None, &RemoteFileOp::List { path: "/".to_owned() }, now)
        .await
        .expect_err("no selected machine");
    assert_eq!(no_mach, RadiusServiceError::NoSelectedMachine);

    // Allocation denial via policy toggle and lease limit.
    let mut pol = RemoteAccessPolicy {
        allocation_denied: true,
        max_active_leases: 1,
        lease_ttl_ms: 5_000,
        ..Default::default()
    };
    mgr.set_policy(pol.clone()).expect("set policy");
    let alloc_err = mgr
        .allocate_machine(&ctx, "m1", Some("Box 1"), now)
        .expect_err("policy denies allocation");
    assert!(matches!(alloc_err, RadiusServiceError::AllocationDenied(_)));

    pol.allocation_denied = false;
    mgr.set_policy(pol).expect("allow allocation");
    mgr.allocate_machine(&ctx, "m1", Some("Box 1"), now)
        .expect("allocate m1");
    let limit_err = mgr
        .allocate_machine(&ctx, "m2", Some("Box 2"), now)
        .expect_err("lease limit 1 exceeded");
    assert!(matches!(limit_err, RadiusServiceError::AllocationDenied(_)));

    // Quota & billing visibility: 1 request cap allows 1 call, denies 2nd.
    mgr.set_quota_limits(1, 500, 10_000).expect("set quota");
    let call1 = mgr
        .call_model(
            &ctx,
            &GatewayModelCallRequest {
                model_id: "radius/gpt-5.4-mini".to_owned(),
                prompt: "hello".to_owned(),
                max_tokens: 32,
            },
            now,
        )
        .await
        .expect("first model call succeeds");
    assert_eq!(call1.session_id, "sess-alpha");
    let (quota, billing) = mgr.billing_visibility(now).expect("billing");
    assert_eq!(quota.requests_used, 1);
    assert_eq!(billing.estimated_cost_micros, 1_500);
    assert_eq!(billing.remaining_budget_micros, 8_500);
    assert_eq!(billing.quota_utilization_bps, 10_000);
    assert_eq!(billing.billable_events, 1);

    let quota_err = mgr
        .call_model(
            &ctx,
            &GatewayModelCallRequest {
                model_id: "radius/gpt-5.4-mini".to_owned(),
                prompt: "second".to_owned(),
                max_tokens: 32,
            },
            now,
        )
        .await
        .expect_err("quota exceeded");
    assert!(matches!(quota_err, RadiusServiceError::QuotaExceeded(_)));

    // Raise quota, then test provider loss and MCP loss.
    mgr.set_quota_limits(100, 100_000, 1_000_000).expect("raise quota");
    mgr.set_model_available("radius/gpt-5.4-mini", false)
        .expect("disable model");
    let loss_err = mgr
        .call_model(
            &ctx,
            &GatewayModelCallRequest {
                model_id: "radius/gpt-5.4-mini".to_owned(),
                prompt: "lost".to_owned(),
                max_tokens: 16,
            },
            now,
        )
        .await
        .expect_err("provider loss");
    assert!(matches!(loss_err, RadiusServiceError::ProviderUnavailable(_)));
    mgr.set_model_available("radius/gpt-5.4-mini", true)
        .expect("restore model");

    mgr.set_mcp_server_available("radius", false).expect("disable mcp");
    let mcp_loss = mgr
        .call_mcp_tool(
            &ctx,
            &GatewayMcpCallRequest {
                server_id: "radius".to_owned(),
                tool_name: "radius_echo".to_owned(),
                arguments: json!({"x": 1}),
            },
            now,
        )
        .await
        .expect_err("mcp loss");
    assert!(matches!(mcp_loss, RadiusServiceError::McpUnavailable(_)));
    mgr.set_mcp_server_available("radius", true).expect("restore mcp");

    // Private/public forward exposure policy and withdrawal.
    let priv_fwd = mgr
        .open_forward(
            &ctx,
            None,
            "127.0.0.1",
            8080,
            ForwardVisibility::Private,
            false,
            Some("web".to_owned()),
            now,
        )
        .await
        .expect("private forward allowed");
    assert_eq!(priv_fwd.state, ForwardState::Active);

    let pub_denied = mgr
        .open_forward(
            &ctx,
            None,
            "127.0.0.1",
            8081,
            ForwardVisibility::Public,
            true,
            None,
            now,
        )
        .await
        .expect_err("public forward denied by default policy");
    assert!(matches!(pub_denied, RadiusServiceError::PublicExposureDenied(_)));

    let mut pub_pol = mgr.policy().expect("policy");
    pub_pol.allow_public_forwards = true;
    pub_pol.require_public_exposure_confirmation = true;
    mgr.set_policy(pub_pol).expect("enable public with confirm");
    let unconfirmed = mgr
        .open_forward(
            &ctx,
            None,
            "127.0.0.1",
            8081,
            ForwardVisibility::Public,
            false,
            None,
            now,
        )
        .await
        .expect_err("unconfirmed public forward denied");
    assert!(matches!(unconfirmed, RadiusServiceError::PublicExposureDenied(_)));
    let pub_ok = mgr
        .open_forward(
            &ctx,
            None,
            "127.0.0.1",
            8081,
            ForwardVisibility::Public,
            true,
            None,
            now,
        )
        .await
        .expect("confirmed public forward allowed");
    assert_eq!(pub_ok.visibility, ForwardVisibility::Public);

    let withdrawn = mgr
        .withdraw_forward(&ctx, &pub_ok.forward_id, now)
        .expect("withdraw forward");
    assert_eq!(withdrawn.state, ForwardState::Withdrawn);

    // Port adapters: Machine, MachineConnector, PortCarrier (server + core), MCP port binding.
    let m_adapter = mgr.machine_adapter("m1").expect("machine adapter");
    assert_eq!(m_adapter.status(), MachineStatus::Online);
    assert!(m_adapter.check_access(MachineAccess::Use).is_ok());
    let host = m_adapter.host().await.expect("machine host");
    assert_eq!(host.id.as_str(), "m1");

    let conn = mgr.machine_connector().expect("connector");
    let m1_id = MachineId::try_from("m1").expect("machine id");
    assert_eq!(conn.status(&m1_id).await.expect("status"), MachineStatus::Online);
    assert_eq!(conn.connect(&m1_id).await.expect("connect").id, m1_id);

    let carrier = mgr.forward_carrier().expect("carrier");
    assert!(carrier.check_available("m1").is_ok());
    assert!(carrier.check_available("this-device").is_err());
    let core_opened = CorePortCarrier::open(
        &carrier,
        &m1_id,
        ForwardOpen {
            port: 9090,
            name: Some("api".to_owned()),
            public: Some(false),
            opened_by: "principal-owner".to_owned(),
        },
    )
    .await
    .expect("core carrier open");
    let _ = CorePortCarrier::set_public(
        &carrier,
        &m1_id,
        ForwardPublic {
            forward: core_opened.id.clone(),
            public: true,
        },
    )
    .await
    .expect("core carrier set public");
    assert!(!CorePortCarrier::read(&carrier, &m1_id).await.expect("read").is_empty());
    CorePortCarrier::close(&carrier, &m1_id, &core_opened.id)
        .await
        .expect("core carrier close");

    let (mcp_origin, _mcp_transport) = mgr
        .build_mcp_port_binding("m1", "radius", now)
        .expect("mcp port binding");
    assert_eq!(mcp_origin.machine_id, "m1");

    // Orphan lease cleanup after lease TTL elapses (5_000 ms).
    let reaped = mgr.reap_orphan_leases(now + 6_000).expect("reap orphans");
    assert_eq!(reaped, 1);
    assert_eq!(mgr.active_lease_count(), 0);

    // Re-allocate, open terminal + stream, then test gateway disconnect cleanup & credential expiry.
    mgr.allocate_machine(&ctx, "m1", Some("Box 1"), now + 7_000)
        .expect("re-allocate m1");
    let term = mgr
        .reconnect_terminal(&ctx, None, None, Some("bash"), Some("/"), now + 7_000)
        .await
        .expect("open terminal");
    assert_eq!(term.handle.state, TerminalState::Running);
    let stream = mgr
        .open_tracked_stream("model", &ctx, Some("m1".to_owned()), now + 7_000)
        .expect("open tracked stream");
    assert!(mgr.is_stream_active(&stream.stream_id));

    let disc = mgr.on_gateway_disconnected(now + 7_500);
    assert!(!disc.fallback_to_this_device);
    assert_eq!(disc.closed_streams, 1);
    assert_eq!(disc.closed_terminals, 1);
    assert!(disc.withdrawn_forwards >= 1);
    assert_eq!(disc.released_leases, 1);
    assert_eq!(mgr.active_lease_count(), 0);
    assert_eq!(mgr.active_terminal_count(), 0);
    assert_eq!(mgr.active_forward_count(), 0);
    assert!(!mgr.catalog(now + 7_500).expect("catalog after disconnect").available);
    assert!(m_adapter.check_access(MachineAccess::Use).is_err());

    // Re-authorize with short credential TTL, then trigger automatic expiry.
    mgr.authorize_gateway(None, "tok-2", now + 20_000, false)
        .expect("re-authorize");
    mgr.allocate_machine(&ctx, "m1", Some("Box 1"), now + 10_000)
        .expect("alloc before expiry");
    let stream2 = mgr
        .open_tracked_stream("mcp", &ctx, Some("m1".to_owned()), now + 10_000)
        .expect("stream before expiry");
    let exp_err = mgr
        .call_model(
            &ctx,
            &GatewayModelCallRequest {
                model_id: "radius/gpt-5.4-mini".to_owned(),
                prompt: "after expiry".to_owned(),
                max_tokens: 16,
            },
            now + 25_000,
        )
        .await
        .expect_err("expired credential must fail");
    assert!(matches!(exp_err, RadiusServiceError::CredentialExpired(_)));
    assert!(!mgr.is_stream_active(&stream2.stream_id));
    assert_eq!(mgr.active_stream_count(), 0);
    assert_eq!(mgr.active_lease_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn radius_services_live_no_charge_gateway_twin_e2e() {
    let twin = start_no_charge_gateway_twin(5).await;
    let (_td, server) = boot_test_server().await;
    let port = server.port();
    let now_ms = wall_now_ms();
    let owner = server.identity().ensure_owner("Owner", now_ms).expect("owner");
    let issued = server
        .identity()
        .issue_sign_in(&owner.person_id, "local", "local-browser", None, now_ms)
        .expect("issue local");
    let owner_token = issued.token;

    // Sign in to Radius pointing at our live no-charge gateway twin.
    let (st, start_body) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/login/start",
        Some(&owner_token),
        Some(&json!({
            "gatewayUrl": twin.origin,
            "deviceId": "dev-pr53",
        })),
    )
    .await;
    assert_eq!(st, 200, "login start: {start_body}");
    let nonce = start_body["nonce"].as_str().expect("nonce");

    let (st, cb_body) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/login/callback",
        Some(&owner_token),
        Some(&json!({
            "nonce": nonce,
            "deviceId": "dev-pr53",
            "codeVerifier": null,
            "accountId": "acct-nocharge",
            "accessToken": "rad-live-token",
            "refreshToken": "rad-live-refresh",
            "installations": [
                { "id": "inst-1", "name": "Test Inst", "origin": twin.origin, "allowedAddresses": [] }
            ],
            "selectedInstallationId": "inst-1",
            "origin": twin.origin,
            "joinUrl": null
        })),
    )
    .await;
    assert_eq!(st, 200, "callback: {cb_body}");

    // Put services manager in explicit no-charge mode pointing at the live twin.
    server
        .radius()
        .services()
        .authorize_gateway(
            Some(twin.origin.clone()),
            "rad-live-token",
            wall_now_ms().saturating_add(3_600_000),
            true,
        )
        .expect("authorize live twin");

    let ctx = json!({
        "sessionId": "sess-live-e2e",
        "principalId": "owner-e2e",
        "permissions": full_perms(),
        "target": { "kind": "radius", "machine_id": "m-live-1" }
    });

    // Allocate & attach Radius machine via HTTP route.
    let (st, alloc) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/services/machine/allocate",
        Some(&owner_token),
        Some(&json!({ "context": ctx, "machineId": "m-live-1", "name": "Live Twin Box" })),
    )
    .await;
    assert_eq!(st, 200, "allocate: {alloc}");

    // 1. Model call through booted server -> live gateway twin.
    let (st, model_resp) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/services/models/call",
        Some(&owner_token),
        Some(&json!({
            "context": ctx,
            "request": {
                "modelId": "radius/gpt-5.4-mini",
                "prompt": "ping twin",
                "maxTokens": 32
            }
        })),
    )
    .await;
    assert_eq!(st, 200, "model call: {model_resp}");
    assert_eq!(model_resp["result"]["outputText"], "twin-model-reply");
    assert_eq!(model_resp["result"]["sessionId"], "sess-live-e2e");
    assert_eq!(model_resp["result"]["costMicros"], 0);

    // 2. MCP tool call through /_ultron-roam mirror route -> live gateway twin.
    let (st, mcp_resp) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/services/mcp/call",
        Some(&owner_token),
        Some(&json!({
            "context": ctx,
            "request": {
                "serverId": "radius",
                "toolName": "radius_echo",
                "arguments": { "hello": "world" }
            }
        })),
    )
    .await;
    assert_eq!(st, 200, "mcp call: {mcp_resp}");
    assert_eq!(mcp_resp["result"]["result"]["pong"], true);

    // 3. Remote file op (write + read) -> live gateway twin.
    let (st, write_resp) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/services/files/op",
        Some(&owner_token),
        Some(&json!({
            "context": ctx,
            "op": { "op": "write", "path": "/workspace/note.txt", "content": "hello radius" }
        })),
    )
    .await;
    assert_eq!(st, 200, "file write: {write_resp}");
    let (st, read_resp) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/services/files/op",
        Some(&owner_token),
        Some(&json!({
            "context": ctx,
            "op": { "op": "read", "path": "/workspace/note.txt" }
        })),
    )
    .await;
    assert_eq!(st, 200, "file read: {read_resp}");
    assert_eq!(read_resp["result"]["content"], "hello radius");

    // 4. Terminal open + reconnect -> live gateway twin.
    let (st, term1) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/services/terminals/reconnect",
        Some(&owner_token),
        Some(&json!({ "context": ctx, "terminalId": "t-live-1", "command": "sh" })),
    )
    .await;
    assert_eq!(st, 200, "term open: {term1}");
    assert_eq!(term1["terminal"]["reconnectCount"], 0);
    let (st, term2) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/services/terminals/reconnect",
        Some(&owner_token),
        Some(&json!({ "context": ctx, "terminalId": "t-live-1" })),
    )
    .await;
    assert_eq!(st, 200, "term reconnect: {term2}");
    assert_eq!(term2["terminal"]["reconnectCount"], 1);

    // 5. Private forward -> live gateway twin.
    let (st, fwd_resp) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/services/forwards/open",
        Some(&owner_token),
        Some(&json!({
            "context": ctx,
            "targetHost": "127.0.0.1",
            "targetPort": 3000,
            "visibility": "private",
            "name": "dev-server"
        })),
    )
    .await;
    assert_eq!(st, 200, "forward open: {fwd_resp}");
    assert_eq!(fwd_resp["forward"]["state"], "active");

    let (st, billing_resp) = http_json(
        port,
        "GET",
        "/_ultron-roam/radius/services/billing",
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(st, 200, "billing: {billing_resp}");
    assert_eq!(billing_resp["billing"]["noChargeMode"], true);
    assert_eq!(billing_resp["billing"]["estimatedCostMicros"], 0);
    assert!(twin.call_count.load(Ordering::SeqCst) >= 6);

    // Open an active mid-stream handle, then revoke the account via logout.
    let active_stream = server
        .radius()
        .services()
        .open_tracked_stream(
            "model",
            &SessionExecutionContext::radius("sess-live-e2e", "owner-e2e", full_perms(), Some("m-live-1".to_owned())),
            Some("m-live-1".to_owned()),
            wall_now_ms(),
        )
        .expect("open mid-stream");
    assert!(server.radius().services().is_stream_active(&active_stream.stream_id));

    twin.revoked.store(true, Ordering::SeqCst);
    let (st, logout_resp) = http_json(port, "POST", "/_ultron-roam/radius/logout", Some(&owner_token), None).await;
    assert_eq!(st, 200, "logout: {logout_resp}");

    // All active streams, terminals, forwards, and leases must be torn down immediately.
    assert!(!server.radius().services().is_stream_active(&active_stream.stream_id));
    assert_eq!(server.radius().services().active_stream_count(), 0);
    assert_eq!(server.radius().services().active_terminal_count(), 0);
    assert_eq!(server.radius().services().active_forward_count(), 0);
    assert_eq!(server.radius().services().active_lease_count(), 0);

    // All new work stops (401) with zero fallback to This device.
    let calls_before = twin.call_count.load(Ordering::SeqCst);
    for (path, body) in [
        (
            "/_ultron-roam/radius/services/models/call",
            json!({ "context": ctx, "request": { "modelId": "radius/gpt-5.4-mini", "prompt": "blocked", "maxTokens": 8 } }),
        ),
        (
            "/_ultron-roam/radius/services/mcp/call",
            json!({ "context": ctx, "request": { "serverId": "radius", "toolName": "radius_echo", "arguments": {} } }),
        ),
        (
            "/_ultron-roam/radius/services/files/op",
            json!({ "context": ctx, "op": { "op": "list", "path": "/" } }),
        ),
        (
            "/_ultron-roam/radius/services/terminals/reconnect",
            json!({ "context": ctx, "terminalId": "t-live-1" }),
        ),
        (
            "/_ultron-roam/radius/services/forwards/open",
            json!({ "context": ctx, "targetPort": 3001, "visibility": "private" }),
        ),
    ] {
        let (code, resp) = http_json(port, "POST", path, Some(&owner_token), Some(&body)).await;
        assert_eq!(code, 401, "expected 401 after revocation on {path}: {resp}");
        assert_eq!(resp["code"], "radius_account_revoked");
    }
    assert_eq!(twin.call_count.load(Ordering::SeqCst), calls_before);
    assert!(server.radius().services().fallback_attempts_blocked() >= 5);

    twin.stop();
    server.shutdown().await;
}

#[tokio::test]
async fn radius_services_warm_dispatch_overhead_perf() {
    let simulated_rtt_ms = 20u64;
    let twin = start_no_charge_gateway_twin(simulated_rtt_ms).await;
    let mgr = RadiusServicesManager::new();
    let now = wall_now_ms();
    mgr.authorize_gateway(Some(twin.origin.clone()), "perf-token", now + 3_600_000, true)
        .expect("authorize perf");
    let ctx = SessionExecutionContext::radius("sess-perf", "owner-perf", full_perms(), Some("m-perf".to_owned()));
    mgr.allocate_machine(&ctx, "m-perf", Some("Perf Box"), now)
        .expect("allocate perf machine");

    // Warmup 3 calls before measuring.
    for _ in 0..3 {
        let _ = mgr
            .call_model(
                &ctx,
                &GatewayModelCallRequest {
                    model_id: "radius/gpt-5.4-mini".to_owned(),
                    prompt: "warmup".to_owned(),
                    max_tokens: 16,
                },
                now,
            )
            .await
            .expect("warmup");
    }

    let before_len = mgr.recorded_spans().len();
    let samples = 30usize;
    for idx in 0..samples {
        match idx % 3 {
            0 => {
                mgr.call_model(
                    &ctx,
                    &GatewayModelCallRequest {
                        model_id: "radius/gpt-5.4-mini".to_owned(),
                        prompt: format!("perf-{idx}"),
                        max_tokens: 16,
                    },
                    now,
                )
                .await
                .expect("perf model");
            }
            1 => {
                mgr.call_mcp_tool(
                    &ctx,
                    &GatewayMcpCallRequest {
                        server_id: "radius".to_owned(),
                        tool_name: "radius_echo".to_owned(),
                        arguments: json!({ "idx": idx }),
                    },
                    now,
                )
                .await
                .expect("perf mcp");
            }
            _ => {
                mgr.remote_file_op(
                    &ctx,
                    Some("m-perf"),
                    &RemoteFileOp::Write {
                        path: format!("/perf/{idx}.txt"),
                        content: "ok".to_owned(),
                    },
                    now,
                )
                .await
                .expect("perf file");
            }
        }
    }

    let spans = mgr.recorded_spans();
    let mut overheads: Vec<u64> = spans[before_len..]
        .iter()
        .map(|s| {
            assert!(s.ok);
            assert_eq!(s.gateway_rtt_ms, simulated_rtt_ms);
            s.overhead_ms
        })
        .collect();
    assert_eq!(overheads.len(), samples);
    overheads.sort_unstable();
    let p50 = overheads[overheads.len() / 2];
    let p95_idx = ((overheads.len() * 95) / 100).min(overheads.len() - 1);
    let p95 = overheads[p95_idx];
    println!(
        "radius_services_warm_dispatch_overhead_perf: samples={samples} rtt_ms={simulated_rtt_ms} p50={p50}ms p95={p95}ms"
    );
    assert!(
        p95 <= 150,
        "warm gateway dispatch overhead p95 {p95}ms exceeded 150ms cap"
    );

    twin.stop();
}

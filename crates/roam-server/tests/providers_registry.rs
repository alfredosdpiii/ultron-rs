use roam_core::ThingId;
use roam_server::identity::wall_now_ms;
use roam_server::providers::{
    AccountStatus, CatalogQuery, ModelsJsonFile, ModelsJsonModelEntry, ModelsJsonProviderOverride, OAuthTokenRefresher,
    ProviderError, ProviderKind, ProviderRegistry, RateLimitState, RefreshFuture, RefreshedToken, RegisterApiKeyParams,
    RegisterEnvParams, RegisterOAuthParams, RequiredCapabilities, SignInSource,
};
use roam_server::vault::{FileVaultBackend, SecretVault};
use roam_server::{BootedServer, ListenSpec, PeerAuthPolicy, ServerBootConfig, ServerPaths};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

fn make_scratch_dir() -> TempDir {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = std::path::PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return TempDir::new_in(path).unwrap();
            }
        }
    }
    let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&base).unwrap();
    TempDir::new_in(base).unwrap()
}
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Notify};

fn make_test_boot_config() -> (TempDir, ServerBootConfig) {
    let dir = make_scratch_dir();
    let data_dir = dir.path().join("d");
    let state_dir = dir.path().join("s");
    let rt_dir = dir.path().join("r");
    for p in [&data_dir, &state_dir, &rt_dir] {
        std::fs::create_dir_all(p).unwrap();
    }
    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir,
            state_dir,
            runtime_dir: Some(rt_dir),
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        version: "1.0.2-test".to_owned(),
        build: Some("test-pr29".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    (dir, cfg)
}

fn open_test_vault(dir: &std::path::Path) -> Arc<SecretVault> {
    let backend = Arc::new(FileVaultBackend::new(dir.join("vault_keys")));
    let vault_id = ThingId::try_from("th_provider_test_vault").unwrap();
    Arc::new(SecretVault::open(&dir.join("vault.db"), backend, &vault_id).unwrap())
}

struct GatedRefresher {
    calls: Arc<AtomicUsize>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl OAuthTokenRefresher for GatedRefresher {
    fn refresh(&self, _person_id: &str, account_id: &str, grant_id: &str, epoch: u64) -> RefreshFuture {
        let calls = Arc::clone(&self.calls);
        let started = Arc::clone(&self.started);
        let release = Arc::clone(&self.release);
        let acct = account_id.to_owned();
        let grant = grant_id.to_owned();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            started.notify_one();
            release.notified().await;
            Ok(RefreshedToken {
                access_token: format!("fresh-secret-token-{acct}-{grant}-{}", epoch + 1),
                expires_at_ms: wall_now_ms().saturating_add(3_600_000),
            })
        })
    }
}

#[test]
fn all_pinned_provider_kinds_have_descriptors_and_catalog_entries() {
    let dir = make_scratch_dir();
    let vault = open_test_vault(dir.path());
    let reg = ProviderRegistry::open(dir.path(), vault).unwrap();

    let kinds = ProviderKind::all();
    assert_eq!(kinds.len(), 14);

    let catalog = reg.catalog(&CatalogQuery::default()).unwrap();
    let catalog_kinds: HashSet<ProviderKind> = catalog.entries.iter().map(|e| e.provider_kind).collect();

    for &kind in kinds {
        let desc = kind.descriptor();
        assert!(!desc.api_id.is_empty(), "api_id must be non-empty for {kind:?}");
        assert!(!desc.label.is_empty(), "label must be non-empty for {kind:?}");
        assert!(!desc.login_copy.is_empty(), "login_copy must be non-empty for {kind:?}");
        assert!(
            !desc.supported_sign_in_sources.is_empty(),
            "supported_sign_in_sources must be non-empty for {kind:?}"
        );
        assert!(
            catalog_kinds.contains(&kind),
            "built-in catalog missing entry for pinned provider kind {kind:?}"
        );
    }
}

#[test]
fn sign_in_forms_missing_capability_custom_endpoints_rate_limits_and_accounting() {
    let dir = make_scratch_dir();
    let vault = open_test_vault(dir.path());
    let reg = ProviderRegistry::open(dir.path(), vault).unwrap();

    let bad = reg.register_api_key_account(RegisterApiKeyParams {
        person_id: "p1".to_owned(),
        account_id: "sub-bad".to_owned(),
        provider_kind: ProviderKind::ClaudeSubscription,
        label: "Bad".to_owned(),
        api_key: "sk-nope".to_owned(),
        endpoint_url: None,
    });
    assert!(matches!(
        bad,
        Err(ProviderError::UnsupportedSignInSource {
            kind: ProviderKind::ClaudeSubscription,
            source: SignInSource::ApiKey
        })
    ));

    let raw_api_key = "sk-live-super-secret-xyz-9999";
    let raw_oauth = "ya29.super-secret-oauth-token-8888";
    reg.register_api_key_account(RegisterApiKeyParams {
        person_id: "p1".to_owned(),
        account_id: "acct-compat".to_owned(),
        provider_kind: ProviderKind::OpenAiCompatible,
        label: "Local Compat".to_owned(),
        api_key: raw_api_key.to_owned(),
        endpoint_url: Some("http://127.0.0.1:9999/v1/chat/completions".to_owned()),
    })
    .unwrap();
    reg.register_oauth_account(RegisterOAuthParams {
        person_id: "p1".to_owned(),
        account_id: "acct-codex".to_owned(),
        provider_kind: ProviderKind::OpenAiCodexResponses,
        label: "Codex OAuth".to_owned(),
        grant_id: "grant-1".to_owned(),
        access_token: raw_oauth.to_owned(),
        expires_at_ms: Some(wall_now_ms() + 60_000),
        endpoint_url: None,
    })
    .unwrap();
    reg.register_env_account(RegisterEnvParams {
        person_id: "p1".to_owned(),
        account_id: "acct-cli".to_owned(),
        provider_kind: ProviderKind::ClaudeCodeCli,
        label: "Claude CLI".to_owned(),
        env_var: "CLAUDE_CODE_SESSION".to_owned(),
        endpoint_url: None,
    })
    .unwrap();

    let snap_json = serde_json::to_string(&reg.snapshot("p1").unwrap()).unwrap();
    let worker_json = serde_json::to_string(&reg.worker_view("p1").unwrap()).unwrap();
    assert!(!snap_json.contains(raw_api_key));
    assert!(!snap_json.contains(raw_oauth));
    assert!(!worker_json.contains(raw_api_key));
    assert!(!worker_json.contains(raw_oauth));

    reg.select_model("p1", "acct-compat", "fixture-text-only").unwrap();
    let cap_err = reg.resolve_for_turn(
        "p1",
        None,
        None,
        RequiredCapabilities {
            streaming: true,
            tool_use: true,
            vision: false,
            reasoning: false,
        },
        wall_now_ms(),
    );
    assert!(matches!(
        cap_err,
        Err(ProviderError::MissingCapability {
            capability: "tool_use",
            ..
        })
    ));

    assert!(matches!(
        reg.update_custom_endpoint("p1", "acct-compat", "ftp://bad"),
        Err(ProviderError::InvalidEndpoint(_))
    ));
    let updated = reg
        .update_custom_endpoint("p1", "acct-compat", "http://127.0.0.1:7777/v1/stream")
        .unwrap();
    assert_eq!(updated.endpoint_url, "http://127.0.0.1:7777/v1/stream");

    let now = wall_now_ms();
    reg.record_rate_limit(
        "p1",
        "acct-compat",
        RateLimitState {
            requests_remaining: Some(0),
            tokens_remaining: Some(0),
            reset_at_ms: Some(now + 10_000),
            limited_until_ms: Some(now + 10_000),
            last_error: Some("429 Too Many Requests".to_owned()),
        },
    )
    .unwrap();
    assert!(matches!(
        reg.resolve_for_turn("p1", None, None, RequiredCapabilities::default(), now + 100),
        Err(ProviderError::RateLimited { .. })
    ));
    let resolved = reg
        .resolve_for_turn("p1", None, None, RequiredCapabilities::default(), now + 15_000)
        .unwrap();
    assert_eq!(resolved.endpoint_url, "http://127.0.0.1:7777/v1/stream");

    let usage = reg
        .record_turn_usage("p1", "acct-compat", "claude-sonnet-4-5", 1_000_000, 500_000)
        .unwrap();
    assert_eq!(usage.prompt_tokens, 1_000_000);
    assert_eq!(usage.completion_tokens, 500_000);
    assert_eq!(usage.total_tokens, 1_500_000);
    assert_eq!(usage.turn_count, 1);
    assert!((usage.estimated_cost_usd - 10.5).abs() < 1e-6);

    assert!(reg.snapshot("p2").unwrap().accounts.is_empty());
    assert!(matches!(
        reg.select_model("p2", "acct-compat", "fixture-model-a"),
        Err(ProviderError::AccountNotFound(_))
    ));
    assert!(matches!(
        reg.revoke_account("p2", "acct-compat"),
        Err(ProviderError::AccountNotFound(_))
    ));
}

#[tokio::test]
async fn single_flight_oauth_refresh_coalesces_concurrent_callers_and_rejects_stale_epoch() {
    let dir = make_scratch_dir();
    let vault = open_test_vault(dir.path());
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let refresher = Arc::new(GatedRefresher {
        calls: Arc::clone(&calls),
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    });
    let reg = ProviderRegistry::with_refresher(dir.path(), vault, refresher).unwrap();

    reg.register_oauth_account(RegisterOAuthParams {
        person_id: "p1".to_owned(),
        account_id: "acct-oauth".to_owned(),
        provider_kind: ProviderKind::ClaudeSubscription,
        label: "Claude Sub".to_owned(),
        grant_id: "grant-sf".to_owned(),
        access_token: "initial-oauth-secret".to_owned(),
        expires_at_ms: Some(1),
        endpoint_url: None,
    })
    .unwrap();
    reg.select_model("p1", "acct-oauth", "claude-sub-sonnet").unwrap();

    assert!(matches!(
        reg.resolve_for_turn("p1", None, None, RequiredCapabilities::default(), wall_now_ms()),
        Err(ProviderError::CredentialExpired { .. })
    ));

    let leader_reg = Arc::clone(&reg);
    let leader = tokio::spawn(async move { leader_reg.refresh_oauth_account("p1", "acct-oauth", Some(1)).await });
    started.notified().await;

    let mut handles = vec![leader];
    for _ in 0..15 {
        let r = Arc::clone(&reg);
        handles.push(tokio::spawn(async move {
            r.refresh_oauth_account("p1", "acct-oauth", Some(1)).await
        }));
    }
    tokio::task::yield_now().await;
    release.notify_waiters();

    let mut leader_count = 0usize;
    let mut coalesced_count = 0usize;
    for h in handles {
        let out = h.await.unwrap().unwrap();
        assert_eq!(out.new_epoch, 2);
        if out.coalesced {
            coalesced_count += 1;
        } else {
            leader_count += 1;
        }
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "single-flight must issue exactly 1 upstream refresh"
    );
    assert_eq!(leader_count, 1);
    assert_eq!(coalesced_count, 15);
    assert_eq!(reg.in_flight_refresh_count(), 0);

    let stale = reg.refresh_oauth_account("p1", "acct-oauth", Some(1)).await;
    assert!(matches!(
        stale,
        Err(ProviderError::StaleCredentialEpoch {
            expected: 2,
            actual: 1,
            ..
        })
    ));

    let resolved = reg
        .resolve_for_turn("p1", None, None, RequiredCapabilities::default(), wall_now_ms())
        .unwrap();
    assert_eq!(resolved.credential_epoch, 2);
}

#[test]
fn models_json_atomic_write_and_external_invalidation() {
    let dir = make_scratch_dir();
    let vault = open_test_vault(dir.path());
    let reg = ProviderRegistry::open(dir.path(), vault).unwrap();

    let initial = reg.models_json_store().snapshot().unwrap();
    assert_eq!(initial.generation, 1);

    let mut providers = BTreeMap::new();
    providers.insert(
        "openai-compatible".to_owned(),
        ModelsJsonProviderOverride {
            base_url: Some("http://127.0.0.1:4444/v1/stream".to_owned()),
            api_key_env: None,
        },
    );
    let file = ModelsJsonFile {
        version: 1,
        providers,
        models: vec![ModelsJsonModelEntry {
            id: "custom-local-llama".to_owned(),
            provider_kind: ProviderKind::OpenAiCompatible,
            display_name: "Custom Local Llama".to_owned(),
            context_window: 65_536,
            max_output_tokens: 4_096,
            cost: Default::default(),
            capabilities: Default::default(),
            endpoint_override: None,
        }],
    };
    let written = reg.write_models_json(file).unwrap();
    assert_eq!(written.generation, 2);
    assert_ne!(written.etag, initial.etag);

    let page = reg
        .catalog(&CatalogQuery {
            q: Some("custom-local-llama".to_owned()),
            ..CatalogQuery::default()
        })
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(
        page.entries[0].endpoint_override.as_deref(),
        Some("http://127.0.0.1:4444/v1/stream")
    );

    let (same, changed) = reg.reload_models_json().unwrap();
    assert!(!changed);
    assert_eq!(same.generation, 2);

    let mut updated = same.file;
    updated.models[0].display_name = "Custom Local Llama v2".to_owned();
    std::fs::write(
        reg.models_json_store().path(),
        serde_json::to_vec_pretty(&updated).unwrap(),
    )
    .unwrap();
    let (reloaded, changed_after) = reg.reload_models_json().unwrap();
    assert!(changed_after);
    assert_eq!(reloaded.generation, 3);
}

async fn send_http_json(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let payload = body.map_or_default(|b| serde_json::to_vec(b).unwrap());
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n",
        addr.port()
    );
    if body.is_some() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    if !payload.is_empty() {
        stream.write_all(&payload).await.unwrap();
    }
    stream.flush().await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body_str) = text.split_once("\r\n\r\n").unwrap();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let json_val: Value = serde_json::from_str(body_str.trim()).unwrap_or(json!({}));
    (status, json_val)
}

#[tokio::test]
async fn live_http_swap_model_and_revoke_blocks_outbound_request() {
    let logged_models: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let log_clone = Arc::clone(&logged_models);

    let mock_task = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let log = Arc::clone(&log_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                if let Some((_, body)) = req_str.split_once("\r\n\r\n")
                    && let Ok(val) = serde_json::from_str::<Value>(body.trim())
                    && let Some(model) = val.get("model").and_then(Value::as_str)
                {
                    log.lock().await.push(model.to_owned());
                }
                let sse = concat!(
                    "data: {\"type\":\"text_delta\",\"text\":\"hello from mock\"}\n\n",
                    "data: {\"type\":\"usage\",\"input_tokens\":10,\"output_tokens\":5}\n\n",
                    "data: {\"type\":\"done\",\"stop_reason\":\"end_turn\"}\n\n",
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                drop(sock.write_all(resp.as_bytes()).await);
            });
        }
    });

    let (_dir, cfg) = make_test_boot_config();
    let server = BootedServer::boot(cfg).await.unwrap();
    let addr: std::net::SocketAddr = format!("127.0.0.1:{}", server.port()).parse().unwrap();
    let now = wall_now_ms();
    let _owner = server.identity().ensure_owner("Owner", now).unwrap();
    let (_, owner_link_tok, _) = server.identity().mint_owner_link(now).unwrap();
    let session = server
        .identity()
        .redeem_owner_link(&owner_link_tok, "Owner", now)
        .unwrap();
    let token = session.token;

    let (st, body) = send_http_json(
        addr,
        "POST",
        "/_ultron-roam/providers/accounts/api-key",
        &token,
        Some(&json!({
            "accountId": "local-stream",
            "providerKind": "openai-compatible",
            "label": "Local Mock",
            "apiKey": "sk-mock-secret-never-leaked",
            "endpointUrl": format!("http://{mock_addr}/v1/stream"),
        })),
    )
    .await;
    assert_eq!(st, 200, "register failed: {body}");
    assert!(!body.to_string().contains("sk-mock-secret-never-leaked"));

    let (st, _) = send_http_json(
        addr,
        "POST",
        "/_ultron-roam/providers/select",
        &token,
        Some(&json!({ "accountId": "local-stream", "modelId": "fixture-model-a" })),
    )
    .await;
    assert_eq!(st, 200);

    let (st, turn1) = send_http_json(
        addr,
        "POST",
        "/_ultron-roam/harness/turn",
        &token,
        Some(&json!({
            "sessionId": "prov-e2e",
            "useSelectedProvider": true,
            "prompt": "first turn",
        })),
    )
    .await;
    assert_eq!(st, 200, "turn 1 failed: {turn1}");

    let (st, _) = send_http_json(
        addr,
        "POST",
        "/_ultron-roam/providers/select",
        &token,
        Some(&json!({ "accountId": "local-stream", "modelId": "fixture-model-b" })),
    )
    .await;
    assert_eq!(st, 200);

    let (st, turn2) = send_http_json(
        addr,
        "POST",
        "/_ultron-roam/harness/turn",
        &token,
        Some(&json!({
            "sessionId": "prov-e2e",
            "useSelectedProvider": true,
            "prompt": "second turn",
        })),
    )
    .await;
    assert_eq!(st, 200, "turn 2 failed: {turn2}");

    let (st, rev) = send_http_json(
        addr,
        "POST",
        "/_ultron-roam/providers/accounts/revoke",
        &token,
        Some(&json!({ "accountId": "local-stream" })),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(
        rev["account"]["status"],
        serde_json::to_value(AccountStatus::Revoked).unwrap()
    );

    let (st, turn3) = send_http_json(
        addr,
        "POST",
        "/_ultron-roam/harness/turn",
        &token,
        Some(&json!({
            "sessionId": "prov-e2e",
            "useSelectedProvider": true,
            "prompt": "third turn must not hit provider",
        })),
    )
    .await;
    assert_eq!(st, 403);
    assert_eq!(turn3["error"], "provider_account_revoked");

    let recorded = logged_models.lock().await.clone();
    assert_eq!(
        recorded,
        vec!["fixture-model-a".to_owned(), "fixture-model-b".to_owned()],
        "mock provider must see only the two intended models and ZERO requests after revoke"
    );

    mock_task.abort();
    server.shutdown().await;
}

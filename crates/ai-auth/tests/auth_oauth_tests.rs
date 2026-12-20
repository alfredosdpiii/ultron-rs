//! Focused integration tests for `ai_auth`: credential resolution, `FileCredentialStore`,
//! OAuth refresh and interactive flows, PKCE/device-code polling, and Google ADC / RS256 JWT
//! signing.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ai_auth::auth::{
    self, ApiKeyCredential, AuthContext, AuthError, AuthEvent, AuthInteraction, AuthOverrides,
    AuthPrompt, AuthType, BuiltinOAuth, Credential, CredentialEnv, CredentialStore,
    FileCredentialStore, ModelAuth, ModifyFn, OAuthAuth, OAuthCredential, StoreError,
    filter_models, merge_headers, resolve_provider_auth,
};
use ai_auth::google_auth::{self, AwsCredentials};
use ai_auth::oauth::{
    OAuthProvider, codex_account_id, copilot_base_url, normalize_domain,
};
use ai_auth::oauth_flow::{
    LoginEnv, Poll, form_urlencode, generate_pkce_from, oauth_error_html, oauth_redirect_host,
    oauth_success_html, pkce_challenge, poll_device_code_flow, trusted_http_url,
};
use ai_auth::oauth_kimi::KimiCodingOAuth;
use ai_auth::oauth_login::{
    CallbackKind, CallbackServer, LoginContext, callback_reply, parse_authorization_input,
};
use ai_auth::oauth_meta::MetaOAuth;
use ai_auth::oauth_openrouter::OpenRouterOAuth;
use ai_auth::oauth_radius::RadiusOAuth;
use ai_auth::oauth_xai::XaiOAuth;
use ai_types::env::ProviderEnv;
use ai_types::http::{
    AbortSignal, Body, BoxFuture, HeaderMap, HttpRequest, HttpResponse, Transport,
};
use ai_types::options::ProviderHeaders;
use ultron_async::block_on;
use ultron_encoding::encode_url;
use ultron_hash::uuid_v4;
use ultron_json::{JsonMap, JsonValue, parse as parse_json, stringify};

struct StaticBody(Option<Vec<u8>>);

impl Body for StaticBody {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
        let bytes = self.0.take();
        Box::pin(async move { Ok(bytes) })
    }
}

struct MockReply {
    status: u16,
    headers: HeaderMap,
    body: String,
}

impl MockReply {
    fn json(status: u16, body: &str) -> Self {
        let mut headers = HeaderMap::new();
        headers.insert("content-type".into(), "application/json".into());
        Self {
            status,
            headers,
            body: body.to_string(),
        }
    }
}

struct MockTransport {
    replies: Mutex<VecDeque<MockReply>>,
    requests: Mutex<Vec<HttpRequest>>,
}

impl MockTransport {
    fn new(replies: Vec<MockReply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn recorded(&self) -> Vec<HttpRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl Transport for MockTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        self.requests
            .lock()
            .expect("requests lock")
            .push(request);
        let reply = self.replies.lock().expect("replies lock").pop_front();
        Box::pin(async move {
            let reply = reply.ok_or_else(|| "unexpected HTTP request".to_string())?;
            Ok(HttpResponse {
                status: reply.status,
                headers: reply.headers,
                body: Box::new(StaticBody(Some(reply.body.into_bytes()))),
            })
        })
    }
}

struct MockAuthContext {
    env: BTreeMap<String, String>,
    files: Vec<String>,
    now: f64,
}

impl MockAuthContext {
    fn new(now: f64) -> Self {
        Self {
            env: BTreeMap::new(),
            files: Vec::new(),
            now,
        }
    }

    fn with_env(mut self, key: &str, value: &str) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    fn with_file(mut self, path: &str) -> Self {
        self.files.push(path.into());
        self
    }
}

impl AuthContext for MockAuthContext {
    fn env(&self, name: &str) -> Option<String> {
        self.env.get(name).filter(|val| !val.is_empty()).cloned()
    }

    fn file_exists(&self, path: &str) -> bool {
        self.files.iter().any(|existing| existing == path)
    }

    fn now_ms(&self) -> f64 {
        self.now
    }
}

#[derive(Default)]
struct MemoryStore {
    entries: Mutex<BTreeMap<String, Credential>>,
}

impl MemoryStore {
    fn with_credential(provider: &str, cred: Credential) -> Self {
        let mut map = BTreeMap::new();
        map.insert(provider.to_string(), cred);
        Self {
            entries: Mutex::new(map),
        }
    }
}

impl CredentialStore for MemoryStore {
    fn read<'a>(
        &'a self,
        provider_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Credential>, String>> {
        let value = self
            .entries
            .lock()
            .expect("store lock")
            .get(provider_id)
            .cloned();
        Box::pin(async move { Ok(value) })
    }

    fn list(&self) -> BoxFuture<'_, Result<Vec<ai_auth::CredentialInfo>, String>> {
        let items = self
            .entries
            .lock()
            .expect("store lock")
            .iter()
            .map(|(provider_id, cred)| ai_auth::CredentialInfo {
                provider_id: provider_id.clone(),
                kind: cred.kind(),
            })
            .collect();
        Box::pin(async move { Ok(items) })
    }

    fn modify<'a>(
        &'a self,
        provider_id: &'a str,
        func: ModifyFn<'a>,
        _signal: Option<&'a AbortSignal>,
    ) -> BoxFuture<'a, Result<Option<Credential>, StoreError>> {
        Box::pin(async move {
            let current = self
                .entries
                .lock()
                .expect("store lock")
                .get(provider_id)
                .cloned();
            let next = func(current.clone()).await.map_err(StoreError::Callback)?;
            let Some(updated) = next else {
                return Ok(current);
            };
            self.entries
                .lock()
                .expect("store lock")
                .insert(provider_id.to_string(), updated.clone());
            Ok(Some(updated))
        })
    }

    fn delete<'a>(&'a self, provider_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        self.entries
            .lock()
            .expect("store lock")
            .remove(provider_id);
        Box::pin(async move { Ok(()) })
    }
}

struct MockInteraction {
    answers: Mutex<VecDeque<Result<String, String>>>,
    events: Mutex<Vec<AuthEvent>>,
    signal: Option<AbortSignal>,
}

impl MockInteraction {
    fn new(answers: Vec<Result<String, String>>) -> Self {
        Self {
            answers: Mutex::new(answers.into()),
            events: Mutex::new(Vec::new()),
            signal: None,
        }
    }

    fn events(&self) -> Vec<AuthEvent> {
        self.events.lock().expect("events lock").clone()
    }
}

impl AuthInteraction for MockInteraction {
    fn prompt<'a>(
        &'a self,
        _prompt: AuthPrompt,
        _cancel: Option<AbortSignal>,
    ) -> BoxFuture<'a, Result<String, String>> {
        let answer = self.answers.lock().expect("answers lock").pop_front();
        Box::pin(async move { answer.unwrap_or_else(|| Err("no scripted answer".into())) })
    }

    fn notify(&self, event: AuthEvent) {
        self.events.lock().expect("events lock").push(event);
    }

    fn signal(&self) -> Option<AbortSignal> {
        self.signal.clone()
    }
}

struct FakeLoginEnv {
    now: Mutex<f64>,
    seed: u8,
}

impl FakeLoginEnv {
    fn new(now: f64, seed: u8) -> Self {
        Self {
            now: Mutex::new(now),
            seed,
        }
    }
}

impl LoginEnv for FakeLoginEnv {
    fn now_ms(&self) -> f64 {
        *self.now.lock().expect("clock lock")
    }

    fn sleep(&self, ms: f64) -> BoxFuture<'_, ()> {
        *self.now.lock().expect("clock lock") += ms;
        Box::pin(async {})
    }

    fn fill_random(&self, buf: &mut [u8]) {
        for (idx, byte) in buf.iter_mut().enumerate() {
            *byte = self.seed.wrapping_add(idx as u8);
        }
    }
}

fn fixed_clock() -> i64 {
    1_700_000_000_000
}

fn make_codex_jwt(account_id: &str) -> String {
    let header = encode_url(br#"{"alg":"none"}"#);
    let payload_json = format!(
        r#"{{"https://api.openai.com/auth":{{"chatgpt_account_id":"{account_id}"}}}}"#
    );
    let payload = encode_url(payload_json.as_bytes());
    format!("{header}.{payload}.sig")
}

#[test]
fn pkce_form_urlencode_and_html_helpers() {
    let env = FakeLoginEnv::new(1000.0, 7);
    let (verifier, challenge) = generate_pkce_from(&env);
    assert_eq!(verifier.len(), 43);
    assert_eq!(challenge, pkce_challenge(&verifier));

    let encoded = form_urlencode(&[("a b", "c&d=e"), ("key", "val_1-2.3*")]);
    assert_eq!(encoded, "a+b=c%26d%3De&key=val_1-2.3*");

    assert_eq!(oauth_redirect_host("0.0.0.0"), "127.0.0.1");
    assert_eq!(oauth_redirect_host("::"), "127.0.0.1");
    assert_eq!(oauth_redirect_host("localhost"), "localhost");

    let success = oauth_success_html("All <good> & done");
    assert!(success.contains("All &lt;good&gt; &amp; done"));
    let failure = oauth_error_html("Oops", Some("bad \"token\""));
    assert!(failure.contains("bad &quot;token&quot;"));

    let http_val = JsonValue::String("http://example.com/path".into());
    assert!(trusted_http_url(Some(&http_val), false).is_some());
    assert!(trusted_http_url(Some(&http_val), true).is_none());
    let js_val = JsonValue::String("javascript:alert(1)".into());
    assert!(trusted_http_url(Some(&js_val), false).is_none());
}

#[test]
fn device_code_polling_flow() {
    let env = FakeLoginEnv::new(10_000.0, 1);
    let attempts = Mutex::new(0u32);

    let outcome = block_on(poll_device_code_flow(
        &env,
        None,
        Some(2.0),
        Some(60.0),
        false,
        || {
            let step = {
                let mut count = attempts.lock().expect("attempts lock");
                *count += 1;
                *count
            };
            async move {
                match step {
                    1 => Ok(Poll::Pending),
                    2 => Ok(Poll::SlowDown(Some(4.0))),
                    _ => Ok(Poll::Complete("token-ok".to_string())),
                }
            }
        },
    ));

    assert_eq!(outcome.expect("device flow completes"), "token-ok");
    assert_eq!(env.now_ms(), 16_000.0);

    let timeout_env = FakeLoginEnv::new(0.0, 1);
    let timed_out = block_on(poll_device_code_flow::<String, _, _>(
        &timeout_env,
        None,
        Some(5.0),
        Some(10.0),
        false,
        || async { Ok(Poll::SlowDown(None)) },
    ));
    let message = timed_out.expect_err("should time out");
    assert!(message.contains("clock drift"), "got {message}");
}

#[test]
fn builtin_provider_auth_resolution() {
    let transport = MockTransport::new(Vec::new());
    let empty_store = MemoryStore::default();

    let anthropic =
        auth::builtin_provider_auth_with_clock("anthropic", transport.clone(), fixed_clock)
            .expect("anthropic auth");
    let ctx = MockAuthContext::new(fixed_clock() as f64)
        .with_env("ANTHROPIC_AUTH_TOKEN", "bearer-tok");
    let resolved = block_on(resolve_provider_auth(
        "anthropic",
        &anthropic,
        &empty_store,
        &ctx,
        &AuthOverrides::default(),
    ))
    .expect("resolve succeeds")
    .expect("configured");
    assert_eq!(resolved.source.as_deref(), Some("ANTHROPIC_AUTH_TOKEN"));
    assert_eq!(
        resolved
            .auth
            .headers
            .as_ref()
            .and_then(|headers| headers.get("Authorization"))
            .and_then(|val| val.as_deref()),
        Some("Bearer bearer-tok")
    );

    let vertex =
        auth::builtin_provider_auth_with_clock("google-vertex", transport.clone(), fixed_clock)
            .expect("vertex auth");
    let vertex_ctx = MockAuthContext::new(fixed_clock() as f64)
        .with_env("GOOGLE_CLOUD_PROJECT", "proj-1")
        .with_env("GOOGLE_CLOUD_LOCATION", "us-central1")
        .with_file("~/.config/gcloud/application_default_credentials.json");
    let vertex_res = block_on(resolve_provider_auth(
        "google-vertex",
        &vertex,
        &empty_store,
        &vertex_ctx,
        &AuthOverrides::default(),
    ))
    .expect("vertex resolve")
    .expect("vertex configured");
    assert_eq!(
        vertex_res.source.as_deref(),
        Some("gcloud application default credentials")
    );

    let cf_gateway = auth::builtin_api_key_auth("cloudflare-ai-gateway").expect("cf gateway");
    let cf_ctx = MockAuthContext::new(fixed_clock() as f64)
        .with_env("CLOUDFLARE_API_KEY", "cf-secret")
        .with_env("CLOUDFLARE_ACCOUNT_ID", "acct-1")
        .with_env("CLOUDFLARE_GATEWAY_ID", "gw-1");
    let cf_res = block_on(cf_gateway.resolve(&cf_ctx, None))
        .expect("cf resolve")
        .expect("cf configured");
    assert_eq!(
        cf_res
            .auth
            .headers
            .as_ref()
            .and_then(|headers| headers.get("cf-aig-authorization"))
            .and_then(|val| val.as_deref()),
        Some("Bearer cf-secret")
    );

    let bedrock = auth::builtin_api_key_auth("amazon-bedrock").expect("bedrock");
    let bedrock_ctx = MockAuthContext::new(fixed_clock() as f64)
        .with_env("AWS_ACCESS_KEY_ID", "AKIA123")
        .with_env("AWS_SECRET_ACCESS_KEY", "secret");
    let bedrock_res = block_on(bedrock.resolve(&bedrock_ctx, None))
        .expect("bedrock resolve")
        .expect("bedrock configured");
    assert_eq!(bedrock_res.source.as_deref(), Some("AWS access keys"));

    let mut base = ProviderHeaders::new();
    base.insert("X-Custom".into(), Some("one".into()));
    let mut over = ProviderHeaders::new();
    over.insert("x-custom".into(), Some("two".into()));
    over.insert("X-Extra".into(), None);
    let merged = merge_headers(Some(&base), Some(&over)).expect("merged");
    assert_eq!(merged.len(), 2);
    assert_eq!(
        merged.get("x-custom").and_then(|val| val.as_deref()),
        Some("two")
    );
}

#[test]
fn oauth_refresh_and_copilot_filter() {
    let jwt = make_codex_jwt("acct-99");
    let reply_body = format!(
        r#"{{"access_token":"{jwt}","refresh_token":"ref-2","expires_in":3600}}"#
    );
    let transport = MockTransport::new(vec![MockReply::json(200, &reply_body)]);
    let provider_auth =
        auth::builtin_provider_auth_with_clock("openai-codex", transport.clone(), fixed_clock)
            .expect("codex auth");

    let expired = OAuthCredential {
        refresh: "ref-1".into(),
        access: "old-token".into(),
        expires: fixed_clock() as f64 + 1000.0,
        extra: JsonMap::new(),
    };
    let store = MemoryStore::with_credential("openai-codex", Credential::OAuth(expired));
    let ctx = MockAuthContext::new(fixed_clock() as f64);

    let resolved = block_on(resolve_provider_auth(
        "openai-codex",
        &provider_auth,
        &store,
        &ctx,
        &AuthOverrides::default(),
    ))
    .expect("refresh succeeds")
    .expect("configured");

    assert_eq!(resolved.auth.api_key.as_deref(), Some(jwt.as_str()));
    assert_eq!(codex_account_id(&jwt).as_deref(), Some("acct-99"));

    let aborted_signal = AbortSignal::new();
    aborted_signal.abort();
    let aborted = block_on(resolve_provider_auth(
        "openai-codex",
        &provider_auth,
        &store,
        &ctx,
        &AuthOverrides {
            signal: Some(aborted_signal),
            ..Default::default()
        },
    ));
    assert_eq!(aborted, Err(AuthError::Aborted));

    let mut extra = JsonMap::new();
    extra.insert(
        "availableModelIds".into(),
        JsonValue::Array(vec![JsonValue::String("gpt-4o".into())]),
    );
    let copilot_cred = Credential::OAuth(OAuthCredential {
        refresh: "gh".into(),
        access: "tok;proxy-ep=proxy.enterprise.githubcopilot.com;exp=1".into(),
        expires: 9999.0,
        extra,
    });
    assert_eq!(
        copilot_base_url(
            Some("tid=1;proxy-ep=proxy.enterprise.githubcopilot.com;x=2"),
            None
        ),
        "https://api.enterprise.githubcopilot.com"
    );
    assert_eq!(
        normalize_domain("https://Company.GHE.com/path").as_deref(),
        Some("company.ghe.com")
    );

    let models = ["gpt-4o", "claude-sonnet"];
    let filtered = filter_models(
        "github-copilot",
        &models,
        |id| id,
        || Some(copilot_cred.clone()),
    );
    assert_eq!(filtered, vec![&"gpt-4o"]);
}

#[test]
fn file_store_crud_roundtrip() {
    let dir = std::env::temp_dir().join(format!("ai-auth-test-{}", uuid_v4()));
    let path: PathBuf = dir.join("auth.json");
    let store = FileCredentialStore::new(&path);

    block_on(async {
        let mut env = CredentialEnv::new();
        env.insert("CLOUDFLARE_ACCOUNT_ID".into(), "acct-7".into());
        let api_cred = Credential::ApiKey(ApiKeyCredential {
            key: Some("secret-key".into()),
            env: Some(env),
        });

        let saved = store
            .modify(
                "cloudflare-workers-ai",
                Box::new(move |_| Box::pin(async move { Ok(Some(api_cred)) })),
                None,
            )
            .await
            .expect("modify succeeds");
        assert!(saved.is_some());

        let loaded = store
            .read("cloudflare-workers-ai")
            .await
            .expect("read succeeds")
            .expect("credential present");
        assert_eq!(loaded.kind(), AuthType::ApiKey);

        let listed = store.list().await.expect("list succeeds");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].provider_id, "cloudflare-workers-ai");

        store
            .delete("cloudflare-workers-ai")
            .await
            .expect("delete succeeds");
        let after = store
            .read("cloudflare-workers-ai")
            .await
            .expect("read after delete");
        assert!(after.is_none());
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn oauth_callback_and_login_flows() {
    let parsed = parse_authorization_input("http://localhost:53692/callback?code=abc&state=xyz");
    assert_eq!(parsed.code.as_deref(), Some("abc"));
    assert_eq!(parsed.state.as_deref(), Some("xyz"));

    let hash_parsed = parse_authorization_input("mycode#mystate");
    assert_eq!(hash_parsed.code.as_deref(), Some("mycode"));
    assert_eq!(hash_parsed.state.as_deref(), Some("mystate"));

    let ok_reply = callback_reply(CallbackKind::Anthropic, "/callback?code=c1&state=s1", "s1");
    assert_eq!(ok_reply.status, 200);
    assert_eq!(ok_reply.code, Some(("c1".into(), "s1".into())));

    let bad_state = callback_reply(CallbackKind::OpenAiCodex, "/auth/callback?code=c1&state=no", "s1");
    assert_eq!(bad_state.status, 400);
    assert!(bad_state.code.is_none());

    let transport = MockTransport::new(vec![
        MockReply::json(
            200,
            r#"{"access_token":"at-1","refresh_token":"rt-1","expires_in":3600}"#,
        ),
    ]);
    let env = FakeLoginEnv::new(fixed_clock() as f64, 9);
    let interaction = MockInteraction::new(vec![Ok("code123".into())]);
    let mut ctx = LoginContext::new(transport.as_ref(), &interaction, &env);
    ctx.callback_host = "127.0.0.1".into();
    ctx.callback_port = Some(0);

    let cred = block_on(OAuthProvider::Anthropic.login(&ctx)).expect("anthropic login");
    assert_eq!(cred.access, "at-1");
    assert_eq!(cred.refresh, "rt-1");

    let server = CallbackServer::start("127.0.0.1", 0, CallbackKind::Anthropic, "st-ok")
        .expect("callback server binds");
    drop(server);
}

#[test]
fn provider_specific_oauth_flows() {
    let kimi_device_body = concat!(
        r#"{"device_code":"dc","user_code":"UC","#,
        r#""verification_uri":"https://auth.kimi.com/d","#,
        r#""verification_uri_complete":"https://auth.kimi.com/d?c=UC","#,
        r#""interval":1,"expires_in":60}"#,
    );
    let kimi_transport = MockTransport::new(vec![
        MockReply::json(200, kimi_device_body),
        MockReply::json(
            200,
            r#"{"access_token":"kimi-at","refresh_token":"kimi-rt","expires_in":3600}"#,
        ),
    ]);
    let kimi = KimiCodingOAuth {
        transport: kimi_transport,
        clock: fixed_clock,
    };
    let kimi_ui = MockInteraction::new(Vec::new());
    let kimi_cred = block_on(kimi.login(&kimi_ui)).expect("kimi login");
    assert_eq!(kimi_cred.access, "kimi-at");
    let kimi_auth: ModelAuth = kimi.to_auth(&kimi_cred).expect("kimi to_auth");
    assert_eq!(
        kimi_auth
            .headers
            .as_ref()
            .and_then(|headers| headers.get("Authorization"))
            .and_then(|val| val.as_deref()),
        Some("Bearer kimi-at")
    );

    let meta_transport = MockTransport::new(vec![
        MockReply::json(200, r#"{"api_key":"meta-key-1"}"#),
    ]);
    let meta = MetaOAuth {
        transport: meta_transport,
        clock: fixed_clock,
    };
    let refreshed = block_on(meta.refresh(
        &OAuthCredential {
            refresh: "id-tok".into(),
            access: "old".into(),
            expires: 0.0,
            extra: JsonMap::new(),
        },
        None,
    ))
    .expect("meta refresh");
    assert_eq!(refreshed.access, "meta-key-1");

    let xai_transport = MockTransport::new(vec![MockReply::json(
        200,
        r#"{"access_token":"xai-at","refresh_token":"xai-rt","expires_in":3600}"#,
    )]);
    let xai = XaiOAuth {
        transport: xai_transport,
        clock: fixed_clock,
    };
    let xai_cred = block_on(xai.refresh(
        &OAuthCredential {
            refresh: "old-rt".into(),
            access: "old-at".into(),
            expires: 0.0,
            extra: JsonMap::new(),
        },
        None,
    ))
    .expect("xai refresh");
    assert_eq!(xai_cred.access, "xai-at");

    let or_transport = MockTransport::new(vec![MockReply::json(200, r#"{"key":"sk-or-123"}"#)]);
    let openrouter = OpenRouterOAuth {
        transport: or_transport,
    };
    let or_ui = MockInteraction::new(vec![Ok("https://example.com/cb?code=or-code".into())]);
    let or_cred = block_on(openrouter.login(&or_ui)).expect("openrouter login");
    assert_eq!(or_cred.access, "sk-or-123");

    let radius_transport = MockTransport::new(vec![
        MockReply::json(
            200,
            r#"{"authorizationEndpoint":"https://gw.example.com/authorize"}"#,
        ),
        MockReply::json(
            200,
            r#"{"access_token":"rad-at","refresh_token":"rad-rt","expires_in":3600,"scope":"gateway"}"#,
        ),
    ]);
    let radius = RadiusOAuth::new(
        "Radius",
        "https://gw.example.com/",
        radius_transport,
        fixed_clock,
    )
    .with_callback_port(0);
    let radius_ui = MockInteraction::new(vec![
        Ok("browser".into()),
        Ok("manual-code-1".into()),
    ]);
    let radius_cred = block_on(radius.login(&radius_ui)).expect("radius browser login");
    assert_eq!(radius_cred.access, "rad-at");
    assert_eq!(
        radius_cred.extra.get("scope").and_then(JsonValue::as_str),
        Some("gateway")
    );
    assert!(!radius_ui.events().is_empty());
}

#[test]
fn google_adc_sigv4_and_jwt() {
    let dir = std::env::temp_dir().join(format!("ai-auth-google-{}", uuid_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let adc_path = dir.join("adc.json");
    let adc_json = r#"{
        "type": "authorized_user",
        "client_id": "cid",
        "client_secret": "csec",
        "refresh_token": "rtok",
        "quota_project_id": "my-quota-proj"
    }"#;
    std::fs::write(&adc_path, adc_json).expect("write adc");

    let transport = MockTransport::new(vec![MockReply::json(
        200,
        r#"{"access_token":"ya29.test-token"}"#,
    )]);
    let mut env = ProviderEnv::new();
    env.insert(
        "GOOGLE_APPLICATION_CREDENTIALS".into(),
        adc_path.display().to_string(),
    );

    let headers = block_on(google_auth::request_headers(
        Some(&env),
        transport.as_ref(),
    ))
    .expect("google auth headers");
    assert_eq!(headers.authorization, "Bearer ya29.test-token");
    assert_eq!(headers.user_project.as_deref(), Some("my-quota-proj"));
    assert_eq!(transport.recorded().len(), 1);

    let aws_token = google_auth::aws_subject_token(
        "https://sts.us-east-1.amazonaws.com?Action=GetCallerIdentity&Version=2011-06-15",
        "us-east-1",
        &AwsCredentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            token: Some("sess-tok".into()),
        },
        "//iam.googleapis.com/projects/123/locations/global/workloadIdentityPools/p/providers/a",
        1_700_000_000_000,
    )
    .expect("aws subject token");
    assert!(aws_token.contains("AWS4-HMAC-SHA256"));

    let key_path = dir.join("rsa.pem");
    let gen_status = std::process::Command::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
            "-out",
        ])
        .arg(&key_path)
        .status();

    if gen_status.is_ok_and(|status| status.success()) {
        let pem = std::fs::read_to_string(&key_path).expect("read generated pem");
        let assertion = google_auth::service_account_assertion(
            "sa@proj.iam.gserviceaccount.com",
            &pem,
            1_700_000_000,
        )
        .expect("sign service account assertion");
        assert_eq!(assertion.split('.').count(), 3);

        let jwt = google_auth::self_signed_jwt(
            "sa@proj.iam.gserviceaccount.com",
            &pem,
            Some("kid-1"),
            1_700_000_000,
        )
        .expect("sign self-signed jwt");
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let decoded_header = jsrt::base64::atob(parts[0]).expect("decode header");
        let header_json = parse_json(&String::from_utf8_lossy(&decoded_header)).expect("parse header");
        assert_eq!(header_json.get("kid").and_then(JsonValue::as_str), Some("kid-1"));
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn builtin_oauth_and_credential_json() {
    let transport = MockTransport::new(Vec::new());
    let builtin = BuiltinOAuth {
        provider: OAuthProvider::GitHubCopilot,
        transport,
        clock: fixed_clock,
        callback_port: Some(0),
    };
    assert_eq!(builtin.name(), "GitHub Copilot");
    assert!(builtin.is_subscription());

    let cred = OAuthCredential {
        refresh: "gh".into(),
        access: "tok".into(),
        expires: 0.0,
        extra: JsonMap::new(),
    };
    let auth = builtin.to_auth(&cred).expect("to_auth");
    assert_eq!(
        auth.base_url.as_deref(),
        Some("https://api.individual.githubcopilot.com")
    );

    let json_cred = Credential::OAuth(cred.clone()).to_json();
    let roundtrip = Credential::from_json(&json_cred).expect("credential roundtrip");
    assert_eq!(roundtrip, Credential::OAuth(cred));

    let payload = stringify(&json_cred);
    assert!(payload.contains("\"type\":\"oauth\""));
}

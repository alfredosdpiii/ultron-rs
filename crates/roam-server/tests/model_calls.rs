use base64::Engine;
use roam_server::identity::wall_now_ms;
use roam_server::model_calls::{
    BoxModelFuture, ClassificationAnswer, ClassifyQuestion, ClassifyRequest, CostConsent, GeneratedImageBytes,
    ImageGenRequest, MODEL_CALLS_BLOBS_PATH, MODEL_CALLS_CANCEL_PATH, MODEL_CALLS_CLASSIFY_PATH,
    MODEL_CALLS_IMAGE_GEN_PATH, MODEL_CALLS_MODELS_PATH, MODEL_CALLS_MODELS_TOGGLE_PATH, MODEL_CALLS_RECORDS_PATH,
    MODEL_TOOL_CLASSIFY, MODEL_TOOL_GENERATE_IMAGE, ModelCallError, ModelCallOutcome, ModelCallService,
    ModelCallStatus, ModelCallUsage, ModelCapability, ModelEndpointSpec, ModelToolProvider, ProviderClassifyResult,
    ProviderImageGenResult, register_model_call_tools,
};
use roam_server::{
    BootedServer, DefaultToolAuthorizer, EpochFence, ListenSpec, PeerAuthPolicy, PersonRole, RoamSessionStorage,
    ServerBootConfig, ServerPaths, SessionAccessContext, ThingToolRegistry, ToolCallRequest, ToolDispatcher,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

fn make_tempdir() -> TempDir {
    if let Some(val) = std::env::var_os("XDG_RUNTIME_DIR") {
        let path = std::path::PathBuf::from(val);
        if path.is_dir() && path.as_os_str().len() < 48 {
            return TempDir::new_in(path).expect("tempdir");
        }
    }
    let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&base).expect("mkdir target tmpdir");
    TempDir::new_in(&base).expect("tempdir")
}

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Notify, watch};

fn sample_png_bytes(extra_len: usize) -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bytes.extend(std::iter::repeat_n(0x42, extra_len));
    bytes
}

#[derive(Clone)]
enum MockMode {
    OkImage(Vec<u8>, String),
    OkClassify(Vec<ClassificationAnswer>),
    Denied,
    Timeout,
    BlockedImage(Arc<Notify>, Arc<Notify>, Vec<u8>),
}

struct ScriptedModelProvider {
    dispatches: Arc<AtomicUsize>,
    mode: Arc<Mutex<MockMode>>,
}

impl ScriptedModelProvider {
    fn new(mode: MockMode) -> Self {
        Self {
            dispatches: Arc::new(AtomicUsize::new(0)),
            mode: Arc::new(Mutex::new(mode)),
        }
    }

    fn dispatches(&self) -> usize {
        self.dispatches.load(Ordering::SeqCst)
    }
}

impl ModelToolProvider for ScriptedModelProvider {
    fn invoke_image_gen<'a>(
        &'a self,
        _model: &'a ModelEndpointSpec,
        _req: &'a ImageGenRequest,
    ) -> BoxModelFuture<'a, Result<ProviderImageGenResult, ModelCallError>> {
        Box::pin(async move {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            let mode = self.mode.lock().await.clone();
            match mode {
                MockMode::OkImage(bytes, mime) => Ok(ProviderImageGenResult {
                    images: vec![GeneratedImageBytes { mime_type: mime, bytes }],
                    revised_prompt: Some("revised".to_owned()),
                    usage: ModelCallUsage {
                        input_tokens: 12,
                        output_tokens: 0,
                        cost_usd_micros: 40_000,
                        latency_ms: 5,
                    },
                }),
                MockMode::BlockedImage(started, release, bytes) => {
                    started.notify_one();
                    release.notified().await;
                    Ok(ProviderImageGenResult {
                        images: vec![GeneratedImageBytes {
                            mime_type: "image/png".to_owned(),
                            bytes,
                        }],
                        revised_prompt: None,
                        usage: ModelCallUsage::default(),
                    })
                }
                MockMode::Denied => Err(ModelCallError::ProviderDenied("quota exceeded".to_owned())),
                MockMode::Timeout => Err(ModelCallError::ProviderTimeout("upstream timeout".to_owned())),
                MockMode::OkClassify(_) => Err(ModelCallError::ProviderError("wrong mock mode".to_owned())),
            }
        })
    }

    fn invoke_classify<'a>(
        &'a self,
        _model: &'a ModelEndpointSpec,
        _req: &'a ClassifyRequest,
    ) -> BoxModelFuture<'a, Result<ProviderClassifyResult, ModelCallError>> {
        Box::pin(async move {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            let mode = self.mode.lock().await.clone();
            match mode {
                MockMode::OkClassify(answers) => Ok(ProviderClassifyResult {
                    answers,
                    usage: ModelCallUsage {
                        input_tokens: 20,
                        output_tokens: 8,
                        cost_usd_micros: 2_000,
                        latency_ms: 3,
                    },
                }),
                MockMode::Denied => Err(ModelCallError::ProviderDenied("forbidden".to_owned())),
                MockMode::Timeout => Err(ModelCallError::ProviderTimeout("timed out".to_owned())),
                _ => Err(ModelCallError::ProviderError("wrong mock mode".to_owned())),
            }
        })
    }
}

fn image_model(id: &str) -> ModelEndpointSpec {
    ModelEndpointSpec {
        model_id: id.to_owned(),
        provider_id: "fixture-provider".to_owned(),
        display_name: format!("Image {id}"),
        capabilities: vec![ModelCapability::ImageGen],
        endpoint_url: None,
        enabled: true,
        estimated_cost_usd_micros: 40_000,
        max_image_bytes: 2 * 1024 * 1024,
        allowed_image_mimes: vec!["image/png".to_owned(), "image/jpeg".to_owned(), "image/webp".to_owned()],
    }
}

fn classify_model(id: &str) -> ModelEndpointSpec {
    ModelEndpointSpec {
        model_id: id.to_owned(),
        provider_id: "fixture-provider".to_owned(),
        display_name: format!("Classifier {id}"),
        capabilities: vec![ModelCapability::Classify],
        endpoint_url: None,
        enabled: true,
        estimated_cost_usd_micros: 2_000,
        max_image_bytes: 2 * 1024 * 1024,
        allowed_image_mimes: vec!["image/png".to_owned()],
    }
}

fn accepted_consent() -> CostConsent {
    CostConsent {
        accepted: true,
        max_cost_usd_micros: Some(100_000),
        accepted_by: Some("owner".to_owned()),
    }
}

fn sample_classify_req(call_id: &str, model_id: &str, account_id: &str) -> ClassifyRequest {
    ClassifyRequest {
        call_id: call_id.to_owned(),
        account_id: account_id.to_owned(),
        model_id: model_id.to_owned(),
        state: json!({ "subject": "invoice #42" }),
        questions: vec![ClassifyQuestion {
            id: "urgency".to_owned(),
            instructions: "Classify urgency".to_owned(),
            allowed_labels: vec!["low".to_owned(), "high".to_owned()],
        }],
        cost_consent: accepted_consent(),
        explicit_retry: false,
    }
}

#[tokio::test]
async fn model_calls_capability_filtering_and_incompatible_model_rejected() {
    let dir = make_tempdir();
    let provider = Arc::new(ScriptedModelProvider::new(MockMode::OkImage(
        sample_png_bytes(64),
        "image/png".to_owned(),
    )));
    let svc = ModelCallService::open_with_provider(dir.path(), Arc::clone(&provider) as Arc<dyn ModelToolProvider>)
        .expect("open service");

    svc.register_model(image_model("img-1")).expect("register img");
    svc.register_model(classify_model("cls-1")).expect("register cls");

    let img_models = svc
        .list_eligible_models(Some(ModelCapability::ImageGen), false)
        .expect("list img");
    assert_eq!(img_models.len(), 1);
    assert_eq!(img_models[0].model_id, "img-1");

    let cls_models = svc
        .list_eligible_models(Some(ModelCapability::Classify), false)
        .expect("list cls");
    assert_eq!(cls_models.len(), 1);
    assert_eq!(cls_models[0].model_id, "cls-1");

    let err = svc
        .invoke_image_gen(ImageGenRequest {
            call_id: "call-mismatch".to_owned(),
            account_id: "acc-1".to_owned(),
            model_id: "cls-1".to_owned(),
            prompt: "lighthouse".to_owned(),
            aspect_ratio: None,
            size: None,
            cost_consent: accepted_consent(),
            explicit_retry: false,
        })
        .await
        .expect_err("classifier model must be rejected for image_gen");
    assert!(matches!(err, ModelCallError::CapabilityMismatch { .. }));
    assert_eq!(provider.dispatches(), 0);
}

#[tokio::test]
async fn model_calls_cost_consent_and_bounds_enforced() {
    let dir = make_tempdir();
    let provider = Arc::new(ScriptedModelProvider::new(MockMode::OkImage(
        sample_png_bytes(64),
        "image/png".to_owned(),
    )));
    let svc = ModelCallService::open_with_provider(dir.path(), Arc::clone(&provider) as Arc<dyn ModelToolProvider>)
        .expect("open");
    let mut small_img_model = image_model("img-small");
    small_img_model.max_image_bytes = 32;
    svc.register_model(small_img_model).expect("register");

    let no_consent = svc
        .invoke_image_gen(ImageGenRequest {
            call_id: "c-no-consent".to_owned(),
            account_id: "acc-1".to_owned(),
            model_id: "img-small".to_owned(),
            prompt: "sunset".to_owned(),
            aspect_ratio: None,
            size: None,
            cost_consent: CostConsent::default(),
            explicit_retry: false,
        })
        .await
        .expect_err("missing cost consent must fail");
    assert!(matches!(no_consent, ModelCallError::CostConsentRequired(_)));
    assert_eq!(provider.dispatches(), 0);

    let oversize = svc
        .invoke_image_gen(ImageGenRequest {
            call_id: "c-oversize".to_owned(),
            account_id: "acc-1".to_owned(),
            model_id: "img-small".to_owned(),
            prompt: "sunset".to_owned(),
            aspect_ratio: None,
            size: None,
            cost_consent: accepted_consent(),
            explicit_retry: false,
        })
        .await
        .expect_err("oversize image must fail");
    assert!(matches!(oversize, ModelCallError::BoundsViolation(_)));

    *provider.mode.lock().await = MockMode::OkImage(sample_png_bytes(8), "image/svg+xml".to_owned());
    let bad_mime = svc
        .invoke_image_gen(ImageGenRequest {
            call_id: "c-bad-mime".to_owned(),
            account_id: "acc-1".to_owned(),
            model_id: "img-small".to_owned(),
            prompt: "sunset".to_owned(),
            aspect_ratio: None,
            size: None,
            cost_consent: accepted_consent(),
            explicit_retry: false,
        })
        .await
        .expect_err("unsupported MIME must fail");
    assert!(matches!(bad_mime, ModelCallError::BoundsViolation(_)));
}

#[tokio::test]
async fn model_calls_malformed_classification_rejected() {
    let dir = make_tempdir();
    let bad_label = vec![ClassificationAnswer {
        question_id: "urgency".to_owned(),
        label: "unknown-label".to_owned(),
        confidence: 0.9,
        probabilities: BTreeMap::new(),
    }];
    let provider = Arc::new(ScriptedModelProvider::new(MockMode::OkClassify(bad_label)));
    let svc = ModelCallService::open_with_provider(dir.path(), Arc::clone(&provider) as Arc<dyn ModelToolProvider>)
        .expect("open");
    svc.register_model(classify_model("cls-1")).expect("register");

    let err = svc
        .invoke_classify(sample_classify_req("c-bad-label", "cls-1", "acc-1"))
        .await
        .expect_err("unknown label must fail");
    assert!(matches!(err, ModelCallError::MalformedClassification(_)));

    *provider.mode.lock().await = MockMode::OkClassify(vec![ClassificationAnswer {
        question_id: "urgency".to_owned(),
        label: "high".to_owned(),
        confidence: 1.5,
        probabilities: BTreeMap::new(),
    }]);
    let err2 = svc
        .invoke_classify(sample_classify_req("c-bad-conf", "cls-1", "acc-1"))
        .await
        .expect_err("out-of-range confidence must fail");
    assert!(matches!(err2, ModelCallError::MalformedClassification(_)));
}

#[tokio::test]
async fn model_calls_denial_timeout_duplicate_recovery_disable_and_account_change() {
    let dir = make_tempdir();
    let provider = Arc::new(ScriptedModelProvider::new(MockMode::Denied));
    let svc = ModelCallService::open_with_provider(dir.path(), Arc::clone(&provider) as Arc<dyn ModelToolProvider>)
        .expect("open");
    svc.register_model(image_model("img-1")).expect("register");

    let denied = svc
        .invoke_image_gen(ImageGenRequest {
            call_id: "c-deny".to_owned(),
            account_id: "acc-1".to_owned(),
            model_id: "img-1".to_owned(),
            prompt: "mountain".to_owned(),
            aspect_ratio: None,
            size: None,
            cost_consent: accepted_consent(),
            explicit_retry: false,
        })
        .await
        .expect_err("provider denial must propagate");
    assert!(matches!(denied, ModelCallError::ProviderDenied(_)));

    *provider.mode.lock().await = MockMode::Timeout;
    let timed_out = svc
        .invoke_image_gen(ImageGenRequest {
            call_id: "c-timeout".to_owned(),
            account_id: "acc-1".to_owned(),
            model_id: "img-1".to_owned(),
            prompt: "mountain".to_owned(),
            aspect_ratio: None,
            size: None,
            cost_consent: accepted_consent(),
            explicit_retry: false,
        })
        .await
        .expect_err("timeout must propagate");
    assert!(matches!(timed_out, ModelCallError::ProviderTimeout(_)));

    *provider.mode.lock().await = MockMode::OkImage(sample_png_bytes(128), "image/png".to_owned());
    let req = ImageGenRequest {
        call_id: "c-durable".to_owned(),
        account_id: "acc-1".to_owned(),
        model_id: "img-1".to_owned(),
        prompt: "mountain lake".to_owned(),
        aspect_ratio: Some("16:9".to_owned()),
        size: Some("1K".to_owned()),
        cost_consent: accepted_consent(),
        explicit_retry: false,
    };
    let dispatches_before = provider.dispatches();
    let rec1 = svc.invoke_image_gen(req.clone()).await.expect("first dispatch");
    assert_eq!(rec1.status, ModelCallStatus::Completed);
    assert_eq!(rec1.dispatch_count, 1);
    assert_eq!(provider.dispatches(), dispatches_before + 1);

    let rec2 = svc
        .invoke_image_gen(req.clone())
        .await
        .expect("duplicate returns durable");
    assert_eq!(rec2, rec1);
    assert_eq!(provider.dispatches(), dispatches_before + 1);

    let mut wrong_acc = req.clone();
    wrong_acc.account_id = "acc-other".to_owned();
    let acc_err = svc
        .invoke_image_gen(wrong_acc)
        .await
        .expect_err("account switch must fail");
    assert!(matches!(acc_err, ModelCallError::AccountChanged { .. }));

    svc.set_model_enabled("img-1", false).expect("disable model");
    let provider_after_restart = Arc::new(ScriptedModelProvider::new(MockMode::Denied));
    let reopened = ModelCallService::open_with_provider(
        dir.path(),
        Arc::clone(&provider_after_restart) as Arc<dyn ModelToolProvider>,
    )
    .expect("reopen after restart");

    let rec_after = reopened
        .invoke_image_gen(req)
        .await
        .expect("durable result must reopen even after restart and model disable");
    assert_eq!(rec_after.status, ModelCallStatus::Completed);
    assert_eq!(provider_after_restart.dispatches(), 0);
    let Some(ModelCallOutcome::ImageGen { images, .. }) = rec_after.outcome else {
        panic!("expected image_gen outcome");
    };
    let blob = reopened
        .get_blob(&images[0].sha256)
        .expect("read blob")
        .expect("blob present");
    assert_eq!(blob.bytes.len(), 136);
}

#[tokio::test]
async fn model_calls_cancel_is_idempotent_and_blocks_late_completion() {
    let dir = make_tempdir();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let provider = Arc::new(ScriptedModelProvider::new(MockMode::BlockedImage(
        Arc::clone(&started),
        Arc::clone(&release),
        sample_png_bytes(64),
    )));
    let svc = Arc::new(
        ModelCallService::open_with_provider(dir.path(), Arc::clone(&provider) as Arc<dyn ModelToolProvider>)
            .expect("open"),
    );
    svc.register_model(image_model("img-slow")).expect("register");

    let svc_task = Arc::clone(&svc);
    let handle = tokio::spawn(async move {
        svc_task
            .invoke_image_gen(ImageGenRequest {
                call_id: "c-cancel".to_owned(),
                account_id: "acc-1".to_owned(),
                model_id: "img-slow".to_owned(),
                prompt: "slow render".to_owned(),
                aspect_ratio: None,
                size: None,
                cost_consent: accepted_consent(),
                explicit_retry: false,
            })
            .await
    });

    started.notified().await;
    let c1 = svc.cancel("c-cancel", Some("acc-1")).expect("first cancel");
    assert_eq!(c1.status, ModelCallStatus::Cancelled);
    let c2 = svc.cancel("c-cancel", Some("acc-1")).expect("second cancel idempotent");
    assert_eq!(c2.status, ModelCallStatus::Cancelled);
    release.notify_one();

    let res = handle.await.expect("join").expect("returns cancelled record");
    assert_eq!(res.status, ModelCallStatus::Cancelled);
    assert_eq!(res.dispatch_count, 1);
}

#[tokio::test]
async fn model_calls_agent_tools_register_and_execute() {
    let dir = make_tempdir();
    let provider = Arc::new(ScriptedModelProvider::new(MockMode::OkClassify(vec![
        ClassificationAnswer {
            question_id: "urgency".to_owned(),
            label: "high".to_owned(),
            confidence: 0.94,
            probabilities: BTreeMap::from([("high".to_owned(), 0.94), ("low".to_owned(), 0.06)]),
        },
    ])));
    let svc = Arc::new(
        ModelCallService::open_with_provider(dir.path(), provider as Arc<dyn ModelToolProvider>).expect("open"),
    );
    svc.register_model(classify_model("cls-tool")).expect("register");

    let registry = ThingToolRegistry::new(Arc::new(DefaultToolAuthorizer::new()));
    register_model_call_tools(&registry, Arc::clone(&svc)).expect("register tools");
    assert!(registry.definition(MODEL_TOOL_GENERATE_IMAGE).is_some());
    assert!(registry.definition(MODEL_TOOL_CLASSIFY).is_some());

    let fence = Arc::new(EpochFence::new(1));
    let storage =
        RoamSessionStorage::open_in_memory("sess-1", dir.path().to_string_lossy(), 1, fence).expect("storage");
    let (_tx, cancel_rx) = watch::channel(false);
    let outcome = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "tc-1".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-1".to_owned(),
                tool_name: MODEL_TOOL_CLASSIFY.to_owned(),
                arguments: serde_json::to_value(sample_classify_req("call-tool-1", "cls-tool", "acc-1"))
                    .expect("serialize"),
                caller_access: SessionAccessContext::default(),
                deadline_ms: None,
            },
            cancel_rx,
        )
        .await;
    let out_json = serde_json::to_value(&outcome).expect("serialize outcome");
    assert_eq!(out_json["status"], "succeeded", "unexpected tool outcome: {out_json}");
}

async fn start_fixture_provider() -> (u16, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fixture");
    let port = listener.local_addr().expect("addr").port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let hits_inner = Arc::clone(&hits_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                hits_inner.fetch_add(1, Ordering::SeqCst);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let body = if first_line.contains("/classify") {
                    json!({
                        "answers": [{
                            "questionId": "urgency",
                            "label": "high",
                            "confidence": 0.91,
                            "probabilities": { "high": 0.91, "low": 0.09 }
                        }],
                        "usage": { "inputTokens": 15, "outputTokens": 5, "costUsdMicros": 1500, "latencyMs": 4 }
                    })
                } else {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(sample_png_bytes(512));
                    json!({
                        "images": [{ "mimeType": "image/png", "dataBase64": b64 }],
                        "revisedPrompt": "fixture lighthouse",
                        "usage": { "inputTokens": 10, "outputTokens": 0, "costUsdMicros": 30000, "latencyMs": 6 }
                    })
                };
                let body_bytes = serde_json::to_vec(&body).expect("json");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body_bytes.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.write_all(&body_bytes).await;
            });
        }
    });
    (port, hits, handle)
}

async fn http_raw(port: u16, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let payload = body.map_or_default(|v| serde_json::to_vec(&v).expect("json"));
    let auth_header = token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n{auth_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(req.as_bytes()).await.expect("write head");
    if !payload.is_empty() {
        stream.write_all(&payload).await.expect("write body");
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    let pos = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("http sep");
    let head = String::from_utf8_lossy(&raw[..pos]);
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("status");
    (status, raw[pos + 4..].to_vec())
}

fn build_boot_cfg(dir: &TempDir) -> ServerBootConfig {
    let data = dir.path().join("d");
    let state = dir.path().join("s");
    let rt = dir.path().join("r");
    for d in [&data, &state, &rt] {
        std::fs::create_dir_all(d).expect("mkdir");
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    }
    ServerBootConfig {
        paths: ServerPaths {
            data_dir: data,
            state_dir: state,
            runtime_dir: Some(rt),
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        version: "1.0.2-test".to_owned(),
        build: Some("test".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    }
}

#[tokio::test]
async fn model_calls_booted_server_http_auth_and_end_to_end_routes() {
    let dir = make_tempdir();
    let cfg = build_boot_cfg(&dir);
    let server = BootedServer::boot(cfg).await.expect("boot server");
    let port = server.port();

    let (st_unauth_primary, _) = http_raw(port, "GET", MODEL_CALLS_MODELS_PATH, None, None).await;
    assert_eq!(st_unauth_primary, 401);
    let p4_models = MODEL_CALLS_MODELS_PATH.replace("/_pi-roam/", "/_p4/");
    let (st_unauth_compat, _) = http_raw(port, "GET", &p4_models, None, None).await;
    assert_eq!(st_unauth_compat, 401);

    let now = wall_now_ms();
    let person = server
        .identity()
        .create_person("owner", PersonRole::Owner, now)
        .expect("create person");
    let issued = server
        .identity()
        .issue_sign_in(&person.person_id, "owner", "browser", None, now)
        .expect("issue sign-in");
    let token = issued.token.as_str();

    let (st_auth_primary, _) = http_raw(port, "GET", MODEL_CALLS_MODELS_PATH, Some(token), None).await;
    assert_eq!(st_auth_primary, 200);
    let (st_auth_compat, _) = http_raw(port, "GET", &p4_models, Some(token), None).await;
    assert_eq!(st_auth_compat, 200);

    let (fixture_port, fixture_hits, fixture_handle) = start_fixture_provider().await;

    let mut img_spec = image_model("fixture-img");
    img_spec.endpoint_url = Some(format!("http://127.0.0.1:{fixture_port}/image-gen"));
    let (st_reg_img, _) = http_raw(
        port,
        "POST",
        MODEL_CALLS_MODELS_PATH,
        Some(token),
        Some(serde_json::to_value(&img_spec).expect("json")),
    )
    .await;
    assert_eq!(st_reg_img, 200);

    let mut cls_spec = classify_model("fixture-cls");
    cls_spec.endpoint_url = Some(format!("http://127.0.0.1:{fixture_port}/classify"));
    let (st_reg_cls, _) = http_raw(
        port,
        "POST",
        MODEL_CALLS_MODELS_PATH,
        Some(token),
        Some(serde_json::to_value(&cls_spec).expect("json")),
    )
    .await;
    assert_eq!(st_reg_cls, 200);

    let (st_img, body_img) = http_raw(
        port,
        "POST",
        MODEL_CALLS_IMAGE_GEN_PATH,
        Some(token),
        Some(json!({
            "callId": "http-img-1",
            "accountId": "acc-http",
            "modelId": "fixture-img",
            "prompt": "lighthouse at dusk",
            "costConsent": { "accepted": true, "maxCostUsdMicros": 50000 }
        })),
    )
    .await;
    assert_eq!(st_img, 200);
    let img_json: Value = serde_json::from_slice(&body_img).expect("json");
    let sha = img_json["record"]["outcome"]["images"][0]["sha256"]
        .as_str()
        .expect("sha256");

    let (st_blob, blob_bytes) = http_raw(
        port,
        "GET",
        &format!("{MODEL_CALLS_BLOBS_PATH}?sha256={sha}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(st_blob, 200);
    assert_eq!(blob_bytes.len(), 520);

    let (st_cls, body_cls) = http_raw(
        port,
        "POST",
        MODEL_CALLS_CLASSIFY_PATH,
        Some(token),
        Some(serde_json::to_value(sample_classify_req("http-cls-1", "fixture-cls", "acc-http")).expect("json")),
    )
    .await;
    assert_eq!(st_cls, 200);
    let cls_json: Value = serde_json::from_slice(&body_cls).expect("json");
    assert_eq!(cls_json["record"]["outcome"]["answers"][0]["label"], "high");

    let hits_before_disable = fixture_hits.load(Ordering::SeqCst);
    assert_eq!(hits_before_disable, 2);
    let (st_toggle, _) = http_raw(
        port,
        "POST",
        MODEL_CALLS_MODELS_TOGGLE_PATH,
        Some(token),
        Some(json!({ "modelId": "fixture-img", "enabled": false })),
    )
    .await;
    assert_eq!(st_toggle, 200);

    let (st_rec, _) = http_raw(
        port,
        "GET",
        &format!("{MODEL_CALLS_RECORDS_PATH}?callId=http-img-1&accountId=acc-http"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(st_rec, 200);
    assert_eq!(fixture_hits.load(Ordering::SeqCst), hits_before_disable);

    let (st_cancel_404, _) = http_raw(
        port,
        "POST",
        MODEL_CALLS_CANCEL_PATH,
        Some(token),
        Some(json!({ "callId": "does-not-exist" })),
    )
    .await;
    assert_eq!(st_cancel_404, 404);

    fixture_handle.abort();
    server.shutdown().await;
}

use roam_server::model_calls::{
    BoxModelFuture, ClassificationAnswer, ClassifyQuestion, ClassifyRequest, CostConsent, GeneratedImageBytes,
    ImageGenRequest, ModelCallError, ModelCallRecord, ModelCallService, ModelCallStatus, ModelCallUsage,
    ModelCapability, ModelEndpointSpec, ModelToolProvider, ProviderClassifyResult, ProviderImageGenResult,
};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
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

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn range(&mut self, max: usize) -> usize {
        usize::try_from(self.next_u64() % (max as u64)).unwrap_or(0)
    }
}

struct CountingFuzzProvider {
    dispatches: Arc<AtomicUsize>,
    per_call: Arc<std::sync::Mutex<HashMap<String, usize>>>,
}

impl CountingFuzzProvider {
    fn new() -> Self {
        Self {
            dispatches: Arc::new(AtomicUsize::new(0)),
            per_call: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    fn count_for(&self, call_id: &str) -> usize {
        self.per_call.lock().expect("lock").get(call_id).copied().unwrap_or(0)
    }
}

impl ModelToolProvider for CountingFuzzProvider {
    fn invoke_image_gen<'a>(
        &'a self,
        model: &'a ModelEndpointSpec,
        req: &'a ImageGenRequest,
    ) -> BoxModelFuture<'a, Result<ProviderImageGenResult, ModelCallError>> {
        Box::pin(async move {
            assert!(
                model.supports(ModelCapability::ImageGen),
                "InvCapabilityMatched violated at provider boundary"
            );
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            *self
                .per_call
                .lock()
                .expect("lock")
                .entry(req.call_id.clone())
                .or_insert(0) += 1;
            let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
            png.extend_from_slice(req.call_id.as_bytes());
            Ok(ProviderImageGenResult {
                images: vec![GeneratedImageBytes {
                    mime_type: "image/png".to_owned(),
                    bytes: png,
                }],
                revised_prompt: None,
                usage: ModelCallUsage {
                    input_tokens: 4,
                    output_tokens: 0,
                    cost_usd_micros: model.estimated_cost_usd_micros,
                    latency_ms: 1,
                },
            })
        })
    }

    fn invoke_classify<'a>(
        &'a self,
        model: &'a ModelEndpointSpec,
        req: &'a ClassifyRequest,
    ) -> BoxModelFuture<'a, Result<ProviderClassifyResult, ModelCallError>> {
        Box::pin(async move {
            assert!(
                model.supports(ModelCapability::Classify),
                "InvCapabilityMatched violated at provider boundary"
            );
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            *self
                .per_call
                .lock()
                .expect("lock")
                .entry(req.call_id.clone())
                .or_insert(0) += 1;
            Ok(ProviderClassifyResult {
                answers: vec![ClassificationAnswer {
                    question_id: "q1".to_owned(),
                    label: "ok".to_owned(),
                    confidence: 0.85,
                    probabilities: BTreeMap::from([("ok".to_owned(), 0.85), ("flag".to_owned(), 0.15)]),
                }],
                usage: ModelCallUsage {
                    input_tokens: 6,
                    output_tokens: 2,
                    cost_usd_micros: model.estimated_cost_usd_micros,
                    latency_ms: 1,
                },
            })
        })
    }
}

fn verify_call_outcome(
    completed_calls: &mut HashMap<String, String>,
    call_id: String,
    account_id: &str,
    before: usize,
    after: usize,
    res: Result<ModelCallRecord, ModelCallError>,
) {
    if let Some(owner_acc) = completed_calls.get(&call_id) {
        assert_eq!(after, before, "InvDurableResultNoReinvoke violated on {call_id}");
        if owner_acc != account_id {
            assert!(matches!(res, Err(ModelCallError::AccountChanged { .. })));
            return;
        }
        assert_eq!(res.expect("reopen durable").status, ModelCallStatus::Completed);
        return;
    }
    if let Ok(rec) = res {
        assert_eq!(rec.status, ModelCallStatus::Completed);
        assert!(rec.dispatch_count <= 1, "InvSingleDispatchPerId violated");
        completed_calls.insert(call_id, account_id.to_owned());
    }
}

fn seed_models(svc: &ModelCallService) {
    svc.register_model(ModelEndpointSpec {
        model_id: "m-img".to_owned(),
        provider_id: "p".to_owned(),
        display_name: "Img".to_owned(),
        capabilities: vec![ModelCapability::ImageGen],
        endpoint_url: None,
        enabled: true,
        estimated_cost_usd_micros: 10_000,
        max_image_bytes: 1024 * 1024,
        allowed_image_mimes: vec!["image/png".to_owned()],
    })
    .expect("reg img");
    svc.register_model(ModelEndpointSpec {
        model_id: "m-cls".to_owned(),
        provider_id: "p".to_owned(),
        display_name: "Cls".to_owned(),
        capabilities: vec![ModelCapability::Classify],
        endpoint_url: None,
        enabled: true,
        estimated_cost_usd_micros: 1_000,
        max_image_bytes: 1024 * 1024,
        allowed_image_mimes: vec!["image/png".to_owned()],
    })
    .expect("reg cls");
}

#[tokio::test]
async fn model_calls_stateful_fuzzer_64_seeds_16k_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260;
    let mut total_ops = 0usize;

    for seed in 1..=SEEDS {
        let dir = make_tempdir();
        let mut provider = Arc::new(CountingFuzzProvider::new());
        let mut svc =
            ModelCallService::open_with_provider(dir.path(), Arc::clone(&provider) as Arc<dyn ModelToolProvider>)
                .expect("open");
        seed_models(&svc);

        let mut rng = SplitMix64(seed.wrapping_mul(0x517c_c1b7_2722_0a95));
        let mut completed_calls: HashMap<String, String> = HashMap::new();
        let mut img_enabled = true;
        let mut cls_enabled = true;

        for _ in 0..OPS_PER_SEED {
            total_ops += 1;
            let op = rng.range(8);
            let call_id = format!("s{seed}-c{}", rng.range(12));
            let account_id = if rng.range(4) == 0 { "acc-b" } else { "acc-a" };

            match op {
                0 | 1 => {
                    let model_id = if rng.range(5) == 0 { "m-cls" } else { "m-img" };
                    let before = provider.count_for(&call_id);
                    let res = svc
                        .invoke_image_gen(ImageGenRequest {
                            call_id: call_id.clone(),
                            account_id: account_id.to_owned(),
                            model_id: model_id.to_owned(),
                            prompt: "fuzz prompt".to_owned(),
                            aspect_ratio: None,
                            size: None,
                            cost_consent: CostConsent {
                                accepted: rng.range(6) != 0,
                                max_cost_usd_micros: Some(50_000),
                                accepted_by: Some("fuzz".to_owned()),
                            },
                            explicit_retry: false,
                        })
                        .await;
                    let after = provider.count_for(&call_id);
                    verify_call_outcome(&mut completed_calls, call_id, account_id, before, after, res);
                }
                2 | 3 => {
                    let model_id = if rng.range(5) == 0 { "m-img" } else { "m-cls" };
                    let before = provider.count_for(&call_id);
                    let res = svc
                        .invoke_classify(ClassifyRequest {
                            call_id: call_id.clone(),
                            account_id: account_id.to_owned(),
                            model_id: model_id.to_owned(),
                            state: json!({ "seed": seed }),
                            questions: vec![ClassifyQuestion {
                                id: "q1".to_owned(),
                                instructions: "check".to_owned(),
                                allowed_labels: vec!["ok".to_owned(), "flag".to_owned()],
                            }],
                            cost_consent: CostConsent {
                                accepted: rng.range(6) != 0,
                                max_cost_usd_micros: Some(50_000),
                                accepted_by: Some("fuzz".to_owned()),
                            },
                            explicit_retry: false,
                        })
                        .await;
                    let after = provider.count_for(&call_id);
                    verify_call_outcome(&mut completed_calls, call_id, account_id, before, after, res);
                }
                4 => {
                    let r1 = svc.cancel(&call_id, Some(account_id));
                    let r2 = svc.cancel(&call_id, Some(account_id));
                    if let (Ok(a), Ok(b)) = (r1, r2) {
                        assert_eq!(a.status, b.status, "InvCancelIdempotent violated");
                    }
                }
                5 => {
                    if rng.range(2) == 0 {
                        img_enabled = !img_enabled;
                        svc.set_model_enabled("m-img", img_enabled).expect("toggle img");
                    } else {
                        cls_enabled = !cls_enabled;
                        svc.set_model_enabled("m-cls", cls_enabled).expect("toggle cls");
                    }
                }
                6 => {
                    provider = Arc::new(CountingFuzzProvider::new());
                    svc = ModelCallService::open_with_provider(
                        dir.path(),
                        Arc::clone(&provider) as Arc<dyn ModelToolProvider>,
                    )
                    .expect("reopen");
                }
                _ => {
                    let imgs = svc
                        .list_eligible_models(Some(ModelCapability::ImageGen), false)
                        .expect("list");
                    assert!(imgs.iter().all(|m| m.enabled && m.supports(ModelCapability::ImageGen)));
                    let clss = svc
                        .list_eligible_models(Some(ModelCapability::Classify), false)
                        .expect("list");
                    assert!(clss.iter().all(|m| m.enabled && m.supports(ModelCapability::Classify)));
                }
            }
        }
    }

    assert!(total_ops >= 16_000, "expected >= 16000 ops, ran {total_ops}");
}

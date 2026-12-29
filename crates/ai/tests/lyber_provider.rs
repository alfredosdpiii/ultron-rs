use ai::env::{EnvSource, env_api_key_in, find_env_keys_in};
use ai::http::{Body, BoxFuture, HeaderMap, HttpRequest, HttpResponse, Transport};
use ai::model_config::ModelConfig;
use ai::model_registry::ModelRegistry;
use ai::model_resolver::{DEFAULT_MODEL_PER_PROVIDER, InitialSettings, find_initial_model};
use ai::models::builtin_model;
use ai::openai_completions::{OpenAICompletionsOptions, stream, stream_simple};
use ai::{
    AssistantContent, AssistantMessageEvent, CacheRetention, Mapped, Message, Model, SimpleStreamOptions, StopReason,
    StreamOptions, SystemContent, SystemMessage, TranscriptContext, UserMessage, UserMessageContent,
};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

struct ChunkBody(VecDeque<Vec<u8>>);

impl Body for ChunkBody {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
        let next = self.0.pop_front();
        Box::pin(async move { Ok(next) })
    }
}

#[derive(Clone, Default)]
struct FakeTransport {
    requests: Arc<Mutex<Vec<HttpRequest>>>,
    responses: Arc<Mutex<VecDeque<Vec<Vec<u8>>>>>,
}

impl FakeTransport {
    fn with_sse(sse: &str) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            responses: Arc::new(Mutex::new(VecDeque::from([vec![sse.as_bytes().to_vec()]]))),
        }
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Transport for FakeTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        self.requests.lock().unwrap().push(request);
        let chunks = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("queued fake SSE response");
        Box::pin(async move {
            Ok(HttpResponse {
                status: 200,
                headers: HeaderMap::from([("content-type".to_string(), "text/event-stream".to_string())]),
                body: Box::new(ChunkBody(chunks.into())),
            })
        })
    }
}

fn minimal_done_sse() -> &'static str {
    concat!(
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    )
}

fn simple_context() -> TranscriptContext {
    TranscriptContext {
        messages: vec![
            Message::System(SystemMessage {
                content: SystemContent::Text("You are helpful.".into()),
                sections: None,
                tools_added: None,
                tools_removed: None,
                timestamp: 1,
            }),
            Message::User(UserMessage {
                content: UserMessageContent::Text("Hello".into()),
                timestamp: 2,
            }),
        ],
    }
}

#[test]
fn lyber_catalog_lookup_and_round_trip() {
    struct Expected {
        id: &'static str,
        name: &'static str,
        input: &'static [&'static str],
        context_window: u64,
        max_tokens: u64,
        cost: (f64, f64, f64, f64),
        off: Option<&'static str>,
        minimal: &'static str,
        low: &'static str,
        medium: &'static str,
        high: &'static str,
        xhigh: &'static str,
        max: &'static str,
    }

    let expected_models = [
        Expected {
            id: "cyberseek-1214",
            name: "CyberSeek 1214",
            input: &["text", "image"],
            context_window: 1_040_000,
            max_tokens: 262_144,
            cost: (0.33, 1.33, 0.033, 0.0),
            off: Some("none"),
            minimal: "low",
            low: "low",
            medium: "high",
            high: "high",
            xhigh: "xhigh",
            max: "max",
        },
        Expected {
            id: "deepseek-v4.1-flash-1214-abliterated",
            name: "DeepSeek V4.1 Flash 1214 Uncensored",
            input: &["text", "image"],
            context_window: 1_048_576,
            max_tokens: 262_144,
            cost: (0.3, 1.2, 0.02, 0.0),
            off: Some("none"),
            minimal: "low",
            low: "low",
            medium: "high",
            high: "high",
            xhigh: "xhigh",
            max: "max",
        },
        Expected {
            id: "deepseek-v4.1-flash-1214-fast-abliterated",
            name: "DeepSeek V4.1 Flash 1214 Fast",
            input: &["text", "image"],
            context_window: 1_040_000,
            max_tokens: 262_144,
            cost: (0.6, 2.4, 0.04, 0.0),
            off: Some("none"),
            minimal: "low",
            low: "low",
            medium: "high",
            high: "high",
            xhigh: "xhigh",
            max: "max",
        },
        Expected {
            id: "ergo-abliterated",
            name: "Ergo Abliterated",
            input: &["text"],
            context_window: 1_048_576,
            max_tokens: 131_072,
            cost: (1.1, 3.33, 0.33, 0.0),
            off: None,
            minimal: "high",
            low: "high",
            medium: "high",
            high: "high",
            xhigh: "high",
            max: "high",
        },
        Expected {
            id: "hy4.1-flash-abliterated",
            name: "HY4.1 Flash Abliterated",
            input: &["text", "image"],
            context_window: 1_048_576,
            max_tokens: 262_144,
            cost: (0.05, 0.2, 0.002, 0.0),
            off: None,
            minimal: "high",
            low: "high",
            medium: "high",
            high: "high",
            xhigh: "high",
            max: "high",
        },
        Expected {
            id: "kimi-k31-pro-abliterated",
            name: "Kimi K3.1 Pro",
            input: &["text"],
            context_window: 1_048_576,
            max_tokens: 262_144,
            cost: (4.0, 15.0, 0.4, 0.0),
            off: Some("none"),
            minimal: "low",
            low: "low",
            medium: "high",
            high: "high",
            xhigh: "max",
            max: "max",
        },
        Expected {
            id: "qwen4-35b-a3b-abliterated",
            name: "Qwen4 35B A3B Abliterated",
            input: &["text", "image"],
            context_window: 1_048_576,
            max_tokens: 524_288,
            cost: (0.04, 0.15, 0.005, 0.0),
            off: Some("none"),
            minimal: "low",
            low: "low",
            medium: "high",
            high: "high",
            xhigh: "xhigh",
            max: "xhigh",
        },
    ];

    let all_lyber: Vec<&Model> = ai::models::builtin_models("lyber").collect();
    assert_eq!(all_lyber.len(), 7, "lyber must register all 7 live models");

    let registry = ModelRegistry::new(ModelConfig::default());
    for exp in expected_models {
        let model = builtin_model("lyber", exp.id).unwrap_or_else(|| panic!("missing builtin model lyber/{}", exp.id));
        assert_eq!(model.name, exp.name);
        assert_eq!(model.api, "openai-completions");
        assert_eq!(model.provider, "lyber");
        assert_eq!(model.base_url, "https://api.lyber.ai/v1");
        assert!(model.reasoning);
        assert_eq!(model.input, exp.input);
        assert_eq!(model.context_window, exp.context_window);
        assert_eq!(model.max_tokens, exp.max_tokens);
        assert_eq!(model.cost.input, exp.cost.0);
        assert_eq!(model.cost.output, exp.cost.1);
        assert_eq!(model.cost.cache_read, exp.cost.2);
        assert_eq!(model.cost.cache_write, exp.cost.3);

        let compat = model.compat.as_ref().expect("lyber model must carry explicit compat");
        assert_eq!(compat["supportsStore"], json!(false));
        assert_eq!(compat["supportsDeveloperRole"], json!(false));
        assert_eq!(compat["supportsReasoningEffort"], json!(true));
        assert_eq!(compat["supportsUsageInStreaming"], json!(true));
        assert_eq!(compat["supportsLongCacheRetention"], json!(false));
        assert_eq!(compat["maxTokensField"], json!("max_tokens"));

        let expected_off = match exp.off {
            Some(v) => Mapped::Value(v),
            None => Mapped::Unsupported,
        };
        assert_eq!(model.thinking_level("off"), expected_off, "id={}", exp.id);
        assert_eq!(model.thinking_level("minimal"), Mapped::Value(exp.minimal));
        assert_eq!(model.thinking_level("low"), Mapped::Value(exp.low));
        assert_eq!(model.thinking_level("medium"), Mapped::Value(exp.medium));
        assert_eq!(model.thinking_level("high"), Mapped::Value(exp.high));
        assert_eq!(model.thinking_level("xhigh"), Mapped::Value(exp.xhigh));
        assert_eq!(model.thinking_level("max"), Mapped::Value(exp.max));

        let serialized = serde_json::to_value(model).unwrap();
        let round_tripped: Model = serde_json::from_value(serialized).unwrap();
        assert_eq!(&round_tripped, model);

        let from_registry = registry
            .find("lyber", exp.id)
            .unwrap_or_else(|| panic!("ModelRegistry missing lyber/{}", exp.id));
        assert_eq!(&from_registry, model);
    }
}

#[test]
fn lyber_env_auth_resolution() {
    let run = |vars: &[(&str, &str)]| {
        let map: HashMap<String, String> = vars.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
        let lookup = |name: &str| map.get(name).filter(|v| !v.is_empty()).cloned();
        let source = EnvSource {
            lookup: &lookup,
            exists: &|_: &Path| false,
            home: None,
        };
        (env_api_key_in("lyber", &source), find_env_keys_in("lyber", &source))
    };

    assert_eq!(
        run(&[("LYBER_API_KEY", "lyb-test-secret")]),
        (Some("lyb-test-secret".into()), Some(vec!["LYBER_API_KEY"]))
    );
    assert_eq!(run(&[("LYBER_API_KEY", "")]), (None, None));
    assert_eq!(run(&[]), (None, None));
}

#[tokio::test]
async fn lyber_request_params_and_thinking_level_mapping() {
    let context = simple_context();

    let deepseek = builtin_model("lyber", "deepseek-v4.1-flash-1214-abliterated")
        .expect("missing lyber/deepseek-v4.1-flash-1214-abliterated");
    let deepseek_levels: &[(Option<&str>, Option<&str>)] = &[
        (None, Some("none")),
        (Some("off"), Some("none")),
        (Some("minimal"), Some("low")),
        (Some("low"), Some("low")),
        (Some("medium"), Some("high")),
        (Some("high"), Some("high")),
        (Some("xhigh"), Some("xhigh")),
        (Some("max"), Some("max")),
    ];

    for &(input_level, expected_effort) in deepseek_levels {
        let transport = FakeTransport::with_sse(minimal_done_sse());
        let options = SimpleStreamOptions {
            base: StreamOptions {
                api_key: Some("test-key".into()),
                max_tokens: Some(4096),
                cache_retention: Some(CacheRetention::Long),
                session_id: Some("session-123".into()),
                ..StreamOptions::default()
            },
            reasoning: input_level.map(str::to_string),
            ..SimpleStreamOptions::default()
        };
        let mut sink = |_: &AssistantMessageEvent| {};
        let msg = stream_simple(deepseek, &context, &options, &transport, &mut sink)
            .await
            .expect("stream_simple succeeds");
        assert_eq!(msg.stop_reason, StopReason::Stop);

        let body: Value = serde_json::from_str(&transport.requests()[0].body).unwrap();
        assert_eq!(body.get("max_tokens"), Some(&json!(4096)));
        assert!(body.get("max_completion_tokens").is_none());
        assert!(body.get("store").is_none(), "store must be omitted for Lyber");
        assert_eq!(body["messages"][0]["role"], json!("system"));
        assert_eq!(body["stream_options"]["include_usage"], json!(true));
        assert!(
            body.get("prompt_cache_retention").is_none(),
            "prompt_cache_retention must be omitted for Lyber even on CacheRetention::Long"
        );
        assert!(
            body.get("prompt_cache_key").is_none(),
            "prompt_cache_key must be omitted for Lyber even on CacheRetention::Long"
        );
        assert_eq!(
            body.get("reasoning_effort").and_then(Value::as_str),
            expected_effort,
            "deepseek input_level={input_level:?}"
        );
    }

    type LevelExpectation<'a> = (Option<&'a str>, Option<&'a str>);
    let cases: &[(&str, &[LevelExpectation<'_>])] = &[
        (
            "kimi-k31-pro-abliterated",
            &[(Some("off"), Some("none")), (Some("xhigh"), Some("max"))],
        ),
        (
            "qwen4-35b-a3b-abliterated",
            &[(Some("off"), Some("none")), (Some("max"), Some("xhigh"))],
        ),
        (
            "hy4.1-flash-abliterated",
            &[
                (None, None),
                (Some("low"), Some("high")),
                (Some("medium"), Some("high")),
                (Some("high"), Some("high")),
            ],
        ),
        (
            "ergo-abliterated",
            &[
                (None, None),
                (Some("low"), Some("high")),
                (Some("medium"), Some("high")),
                (Some("high"), Some("high")),
            ],
        ),
    ];

    for &(model_id, level_expectations) in cases {
        let model = builtin_model("lyber", model_id).unwrap_or_else(|| panic!("missing lyber/{model_id}"));
        for &(input_level, expected_effort) in level_expectations {
            let transport = FakeTransport::with_sse(minimal_done_sse());
            let options = SimpleStreamOptions {
                base: StreamOptions {
                    api_key: Some("test-key".into()),
                    max_tokens: Some(1024),
                    ..StreamOptions::default()
                },
                reasoning: input_level.map(str::to_string),
                ..SimpleStreamOptions::default()
            };
            let mut sink = |_: &AssistantMessageEvent| {};
            let msg = stream_simple(model, &context, &options, &transport, &mut sink)
                .await
                .expect("stream_simple succeeds");
            assert_eq!(msg.stop_reason, StopReason::Stop);
            let body: Value = serde_json::from_str(&transport.requests()[0].body).unwrap();
            assert_eq!(
                body.get("reasoning_effort").and_then(Value::as_str),
                expected_effort,
                "model={model_id} input_level={input_level:?}"
            );
        }
    }
}

#[tokio::test]
async fn lyber_url_detection_applies_compat_defaults_without_explicit_compat() {
    let model: Model = serde_json::from_value(json!({
        "id": "custom-lyber-model",
        "name": "Custom Lyber",
        "api": "openai-completions",
        "provider": "custom-provider",
        "baseUrl": "https://api.lyber.ai/v1",
        "reasoning": true,
        "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 1048576,
        "maxTokens": 262144
    }))
    .unwrap();

    let transport = FakeTransport::with_sse(minimal_done_sse());
    let options = OpenAICompletionsOptions {
        base: StreamOptions {
            api_key: Some("test-key".into()),
            max_tokens: Some(1024),
            cache_retention: Some(CacheRetention::Long),
            session_id: Some("session-abc".into()),
            ..StreamOptions::default()
        },
        reasoning_effort: Some("high".into()),
        ..OpenAICompletionsOptions::default()
    };
    let mut sink = |_: &AssistantMessageEvent| {};
    let msg = stream(&model, &simple_context(), &options, &transport, &mut sink).await;
    assert_eq!(msg.stop_reason, StopReason::Stop);

    let body: Value = serde_json::from_str(&transport.requests()[0].body).unwrap();
    assert_eq!(body.get("max_tokens"), Some(&json!(1024)));
    assert!(body.get("max_completion_tokens").is_none());
    assert!(body.get("store").is_none());
    assert_eq!(body["messages"][0]["role"], json!("system"));
    assert_eq!(body.get("reasoning_effort"), Some(&json!("high")));
    assert!(body.get("prompt_cache_retention").is_none());
    assert!(body.get("prompt_cache_key").is_none());
}

#[tokio::test]
async fn lyber_streaming_reasoning_content_and_usage() {
    let model = builtin_model("lyber", "deepseek-v4.1-flash-1214-abliterated")
        .expect("missing lyber/deepseek-v4.1-flash-1214-abliterated");

    for (field, sse) in [
        (
            "reasoning_content",
            concat!(
                "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"think A \"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"think B\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"id\":\"chatcmpl-1\",\"choices\":[],\"usage\":{\"prompt_tokens\":1000000,\"completion_tokens\":500000,\"prompt_tokens_details\":{\"cached_tokens\":200000},\"completion_tokens_details\":{\"reasoning_tokens\":100000}}}\n\n",
                "data: [DONE]\n\n"
            ),
        ),
        (
            "reasoning",
            concat!(
                "data: {\"id\":\"chatcmpl-2\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"think A \"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chatcmpl-2\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"think B\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chatcmpl-2\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"id\":\"chatcmpl-2\",\"choices\":[],\"usage\":{\"prompt_tokens\":1000000,\"completion_tokens\":500000,\"prompt_tokens_details\":{\"cached_tokens\":200000},\"completion_tokens_details\":{\"reasoning_tokens\":100000}}}\n\n",
                "data: [DONE]\n\n"
            ),
        ),
    ] {
        let transport = FakeTransport::with_sse(sse);
        let options = OpenAICompletionsOptions {
            base: StreamOptions {
                api_key: Some("test-key".into()),
                ..StreamOptions::default()
            },
            reasoning_effort: Some("high".into()),
            ..OpenAICompletionsOptions::default()
        };
        let mut sink = |_: &AssistantMessageEvent| {};
        let msg = stream(model, &simple_context(), &options, &transport, &mut sink).await;
        assert_eq!(msg.stop_reason, StopReason::Stop, "field={field}");

        let thinking = msg
            .content
            .iter()
            .find_map(|c| match c {
                AssistantContent::Thinking(t) => Some(t),
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected thinking block for delta.{field}"));
        assert_eq!(thinking.thinking, "think A think B", "field={field}");
        assert_eq!(thinking.thinking_signature.as_deref(), Some(field));

        let text = msg
            .content
            .iter()
            .find_map(|c| match c {
                AssistantContent::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .expect("expected text block");
        assert_eq!(text, "answer");

        assert_eq!(msg.usage.input, 800_000);
        assert_eq!(msg.usage.cache_read, 200_000);
        assert_eq!(msg.usage.output, 500_000);
        assert_eq!(msg.usage.reasoning, Some(100_000));
        let expected_input_cost = 0.8 * 0.3;
        let expected_output_cost = 0.5 * 1.2;
        let expected_cache_read_cost = 0.2 * 0.02;
        assert!((msg.usage.cost.input - expected_input_cost).abs() < 1e-9);
        assert!((msg.usage.cost.output - expected_output_cost).abs() < 1e-9);
        assert!((msg.usage.cost.cache_read - expected_cache_read_cost).abs() < 1e-9);
        assert!(
            (msg.usage.cost.total - (expected_input_cost + expected_output_cost + expected_cache_read_cost)).abs()
                < 1e-9
        );
    }
}

#[test]
fn lyber_default_model_per_provider() {
    assert!(
        DEFAULT_MODEL_PER_PROVIDER
            .iter()
            .any(|&(provider, id)| provider == "lyber" && id == "deepseek-v4.1-flash-1214-abliterated"),
        "DEFAULT_MODEL_PER_PROVIDER must map lyber to deepseek-v4.1-flash-1214-abliterated"
    );

    let default_model = builtin_model("lyber", "deepseek-v4.1-flash-1214-abliterated")
        .expect("missing lyber/deepseek-v4.1-flash-1214-abliterated")
        .clone();
    let other_model = builtin_model("lyber", "cyberseek-1214")
        .expect("missing lyber/cyberseek-1214")
        .clone();
    let available = vec![other_model, default_model];
    let (picked, _) = find_initial_model(&[], false, &InitialSettings::default(), &available, &available, &|p| {
        p == "lyber"
    });
    let picked = picked.expect("fallback selects a lyber model");
    assert_eq!(picked.provider, "lyber");
    assert_eq!(picked.id, "deepseek-v4.1-flash-1214-abliterated");
}

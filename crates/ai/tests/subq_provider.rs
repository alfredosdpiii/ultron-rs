use ai::env::{EnvSource, env_api_key_in, find_env_keys_in};
use ai::http::{Body, BoxFuture, HeaderMap, HttpRequest, HttpResponse, Transport};
use ai::model_config::ModelConfig;
use ai::model_resolver::{DEFAULT_MODEL_PER_PROVIDER, InitialSettings, find_initial_model};
use ai::models::builtin_model;
use ai::openai_completions::{OpenAICompletionsOptions, stream, stream_simple};
use ai::retry::{is_retryable, is_retryable_text};
use ai::{
    AbortSignal, AssistantContent, AssistantMessageEvent, ConstrainedSampling, ConstrainedSamplingConfig, Message,
    Model, SimpleStreamOptions, StopReason, StreamOptions, StrictMode, SystemContent, SystemMessage, Tool,
    TranscriptContext, UserMessage, UserMessageContent,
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
        Self::with_chunks(vec![vec![sse.as_bytes().to_vec()]])
    }

    fn with_chunks(responses: Vec<Vec<Vec<u8>>>) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            responses: Arc::new(Mutex::new(responses.into())),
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

fn minimal_done_sse() -> String {
    concat!(
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    )
    .to_string()
}

fn simple_context(with_tool: bool) -> TranscriptContext {
    let tools_added = with_tool.then(|| {
        vec![Tool {
            name: "lookup".into(),
            description: "Look up an item".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string"}
                },
                "required": ["id"],
                "additionalProperties": false
            }),
            constrained_sampling: Some(ConstrainedSampling::Config(ConstrainedSamplingConfig::JsonSchema {
                strict: StrictMode::Require,
            })),
        }]
    });
    TranscriptContext {
        messages: vec![
            Message::System(SystemMessage {
                content: SystemContent::Text("You are helpful.".into()),
                sections: None,
                tools_added,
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
fn subq_catalog_lookup_and_round_trip() {
    for (id, expected_name) in [
        ("subq-savant-1.4", "SubQ Savant 1.4"),
        ("subq-savant-latest", "SubQ Savant Latest"),
    ] {
        let model = builtin_model("subq", id).unwrap_or_else(|| panic!("missing builtin model subq/{id}"));
        assert_eq!(model.name, expected_name);
        assert_eq!(model.api, "openai-completions");
        assert_eq!(model.provider, "subq");
        assert_eq!(model.base_url, "https://api.subq.ai/v1");
        assert!(model.reasoning);
        assert_eq!(model.input, vec!["text", "image"]);
        assert_eq!(model.context_window, 4_000_000);
        assert_eq!(model.max_tokens, 65_536);
        assert_eq!(model.cost.input, 0.0);
        assert_eq!(model.cost.output, 0.0);
        assert_eq!(model.cost.cache_read, 0.0);
        assert_eq!(model.cost.cache_write, 0.0);

        let serialized = serde_json::to_value(model).unwrap();
        let round_tripped: Model = serde_json::from_value(serialized).unwrap();
        assert_eq!(&round_tripped, model);
    }
}

#[test]
fn subq_env_auth_resolution_precedence() {
    let run = |vars: &[(&str, &str)]| {
        let map: HashMap<String, String> = vars.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
        let lookup = |name: &str| map.get(name).cloned();
        let source = EnvSource {
            lookup: &lookup,
            exists: &|_: &Path| false,
            home: None,
        };
        (env_api_key_in("subq", &source), find_env_keys_in("subq", &source))
    };

    assert_eq!(
        run(&[("SUBQUADRATIC_API_KEY", "primary"), ("SUBQ_API_KEY", "secondary")]),
        (
            Some("primary".into()),
            Some(vec!["SUBQUADRATIC_API_KEY", "SUBQ_API_KEY"])
        )
    );
    assert_eq!(
        run(&[("SUBQ_API_KEY", "secondary")]),
        (Some("secondary".into()), Some(vec!["SUBQ_API_KEY"]))
    );
    assert_eq!(run(&[]), (None, None));
}

#[tokio::test]
async fn subq_request_params_and_thinking_level_mapping() {
    let model = builtin_model("subq", "subq-savant-1.4").expect("missing subq/subq-savant-1.4");
    let context = simple_context(true);

    let levels: &[(Option<&str>, Option<&str>)] = &[
        (None, None),
        (Some("minimal"), Some("low")),
        (Some("low"), Some("low")),
        (Some("medium"), Some("high")),
        (Some("high"), Some("high")),
        (Some("xhigh"), Some("max")),
        (Some("max"), Some("max")),
    ];

    for &(input_level, expected_effort) in levels {
        let transport = FakeTransport::with_sse(&minimal_done_sse());
        let options = SimpleStreamOptions {
            base: StreamOptions {
                api_key: Some("test-key".into()),
                max_tokens: Some(4096),
                temperature: Some(0.2),
                ..StreamOptions::default()
            },
            reasoning: input_level.map(str::to_string),
            ..SimpleStreamOptions::default()
        };
        let mut sink = |_: &AssistantMessageEvent| {};
        let msg = stream_simple(model, &context, &options, &transport, &mut sink)
            .await
            .expect("stream_simple succeeds");
        assert_eq!(msg.stop_reason, StopReason::Stop, "level={input_level:?}");

        let requests = transport.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url, "https://api.subq.ai/v1/chat/completions");
        let body: Value = serde_json::from_str(&requests[0].body).unwrap();

        assert_eq!(body.get("max_tokens"), Some(&json!(4096)));
        assert!(body.get("max_completion_tokens").is_none());
        assert!(
            body.get("temperature").is_none(),
            "temperature must be omitted for SubQ"
        );
        assert!(body.get("store").is_none(), "store must be omitted for SubQ");
        assert_eq!(body["messages"][0]["role"], json!("system"));
        assert_eq!(body["tools"][0]["function"]["strict"], json!(true));
        assert_eq!(
            body.get("reasoning_effort").and_then(Value::as_str),
            expected_effort,
            "input_level={input_level:?}"
        );
    }
}

#[tokio::test]
async fn subq_url_detection_applies_compat_defaults_without_explicit_compat() {
    let model: Model = serde_json::from_value(json!({
        "id": "subq-savant-1.4",
        "name": "Custom SubQ",
        "api": "openai-completions",
        "provider": "custom-provider",
        "baseUrl": "https://api.subq.ai/v1",
        "reasoning": true,
        "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 4000000,
        "maxTokens": 65536
    }))
    .unwrap();

    let transport = FakeTransport::with_sse(&minimal_done_sse());
    let options = OpenAICompletionsOptions {
        base: StreamOptions {
            api_key: Some("test-key".into()),
            max_tokens: Some(1024),
            temperature: Some(0.5),
            ..StreamOptions::default()
        },
        ..OpenAICompletionsOptions::default()
    };
    let mut sink = |_: &AssistantMessageEvent| {};
    let msg = stream(&model, &simple_context(false), &options, &transport, &mut sink).await;
    assert_eq!(msg.stop_reason, StopReason::Stop);

    let body: Value = serde_json::from_str(&transport.requests()[0].body).unwrap();
    assert_eq!(body.get("max_tokens"), Some(&json!(1024)));
    assert!(body.get("max_completion_tokens").is_none());
    assert!(body.get("temperature").is_none());
    assert!(body.get("store").is_none());
    assert_eq!(body["messages"][0]["role"], json!("system"));
}

#[tokio::test]
async fn subq_streaming_reasoning_replay_and_usage() {
    let model = builtin_model("subq", "subq-savant-1.4").expect("missing subq/subq-savant-1.4");
    let turn1_sse = concat!(
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"step 1 \"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"step 2\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"42\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":30,\"prompt_tokens_details\":{\"cached_tokens\":40},\"completion_tokens_details\":{\"reasoning_tokens\":18}}}\n\n",
        "data: [DONE]\n\n"
    );
    let transport = FakeTransport::with_chunks(vec![
        vec![turn1_sse.as_bytes().to_vec()],
        vec![minimal_done_sse().into_bytes()],
    ]);
    let options = OpenAICompletionsOptions {
        base: StreamOptions {
            api_key: Some("test-key".into()),
            ..StreamOptions::default()
        },
        reasoning_effort: Some("high".into()),
        ..OpenAICompletionsOptions::default()
    };

    let mut sink = |_: &AssistantMessageEvent| {};
    let turn1_ctx = simple_context(false);
    let turn1 = stream(model, &turn1_ctx, &options, &transport, &mut sink).await;
    assert_eq!(turn1.stop_reason, StopReason::Stop);
    assert_eq!(turn1.usage.input, 60);
    assert_eq!(turn1.usage.cache_read, 40);
    assert_eq!(turn1.usage.output, 30);
    assert_eq!(turn1.usage.reasoning, Some(18));

    let thinking = turn1
        .content
        .iter()
        .find_map(|c| match c {
            AssistantContent::Thinking(t) => Some(t),
            _ => None,
        })
        .expect("thinking block parsed from delta.reasoning");
    assert_eq!(thinking.thinking, "step 1 step 2");
    assert_eq!(thinking.thinking_signature.as_deref(), Some("reasoning"));

    let mut turn2_messages = turn1_ctx.messages;
    turn2_messages.push(Message::Assistant(turn1));
    turn2_messages.push(Message::User(UserMessage {
        content: UserMessageContent::Text("Follow up".into()),
        timestamp: 3,
    }));
    let turn2_ctx = TranscriptContext {
        messages: turn2_messages,
    };
    let turn2 = stream(model, &turn2_ctx, &options, &transport, &mut sink).await;
    assert_eq!(turn2.stop_reason, StopReason::Stop);

    let reqs = transport.requests();
    assert_eq!(reqs.len(), 2);
    let turn2_body: Value = serde_json::from_str(&reqs[1].body).unwrap();
    let assistant_msg = turn2_body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("replayed assistant message");
    assert_eq!(assistant_msg["reasoning"], json!("step 1 step 2"));
    assert_eq!(assistant_msg["content"], json!("42"));
}

#[tokio::test]
async fn subq_premature_eof_without_done_marker_is_retryable_error() {
    let model = builtin_model("subq", "subq-savant-1.4").expect("missing subq/subq-savant-1.4");
    let truncated_sse = "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n";
    let transport = FakeTransport::with_sse(truncated_sse);
    let options = OpenAICompletionsOptions {
        base: StreamOptions {
            api_key: Some("test-key".into()),
            ..StreamOptions::default()
        },
        ..OpenAICompletionsOptions::default()
    };
    let mut sink = |_: &AssistantMessageEvent| {};
    let msg = stream(model, &simple_context(false), &options, &transport, &mut sink).await;
    assert_eq!(msg.stop_reason, StopReason::Error);
    assert_eq!(msg.error_message.as_deref(), Some("Stream ended without [DONE]"));
    assert!(is_retryable(&msg), "premature EOF without [DONE] must be retryable");

    let no_done_after_stop = "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n";
    let transport2 = FakeTransport::with_sse(no_done_after_stop);
    let msg2 = stream(model, &simple_context(false), &options, &transport2, &mut sink).await;
    assert_eq!(msg2.stop_reason, StopReason::Error);
    assert_eq!(msg2.error_message.as_deref(), Some("Stream ended without [DONE]"));
    assert!(is_retryable(&msg2));

    let signal = AbortSignal::new();
    let signal_for_sink = signal.clone();
    let transport3 = FakeTransport::with_sse(truncated_sse);
    let abort_options = OpenAICompletionsOptions {
        base: StreamOptions {
            api_key: Some("test-key".into()),
            signal: Some(signal),
            ..StreamOptions::default()
        },
        ..OpenAICompletionsOptions::default()
    };
    let mut abort_sink = |event: &AssistantMessageEvent| {
        if matches!(event, AssistantMessageEvent::TextDelta { .. }) {
            signal_for_sink.abort();
        }
    };
    let aborted = stream(
        model,
        &simple_context(false),
        &abort_options,
        &transport3,
        &mut abort_sink,
    )
    .await;
    assert_eq!(aborted.stop_reason, StopReason::Aborted);
}

#[test]
fn http_529_is_retryable() {
    assert!(is_retryable_text("529 model_overloaded"));
    assert!(is_retryable_text("HTTP 529: service temporarily busy"));
}

#[test]
fn subq_default_model_per_provider() {
    assert!(
        DEFAULT_MODEL_PER_PROVIDER
            .iter()
            .any(|&(provider, id)| provider == "subq" && id == "subq-savant-1.4"),
        "DEFAULT_MODEL_PER_PROVIDER must map subq to subq-savant-1.4"
    );

    let savant_1_4 = builtin_model("subq", "subq-savant-1.4")
        .expect("missing subq/subq-savant-1.4")
        .clone();
    let savant_latest = builtin_model("subq", "subq-savant-latest")
        .expect("missing subq/subq-savant-latest")
        .clone();
    let available = vec![savant_latest, savant_1_4];
    let (picked, _) = find_initial_model(&[], false, &InitialSettings::default(), &available, &available, &|p| {
        p == "subq"
    });
    let picked = picked.expect("fallback selects a subq model");
    assert_eq!(picked.provider, "subq");
    assert_eq!(picked.id, "subq-savant-1.4");
}

#[test]
fn model_config_accepts_subq_compat_flags() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("models.json");
    let content = json!({
        "providers": {
            "custom-subq": {
                "baseUrl": "https://api.subq.ai/v1",
                "api": "openai-completions",
                "apiKey": "SUBQ_API_KEY",
                "models": [
                    {
                        "id": "subq-custom",
                        "compat": {
                            "supportsTemperature": false,
                            "requiresDoneMarker": true
                        }
                    }
                ]
            }
        }
    });
    std::fs::write(&file, serde_json::to_string_pretty(&content).unwrap()).unwrap();
    let config = ModelConfig::load_with_home(Some(file.to_str().unwrap()), tmp.path());
    assert_eq!(config.error(), None);
    let provider = config.provider("custom-subq").expect("custom-subq provider loaded");
    let compat = &provider["models"][0]["compat"];
    assert_eq!(compat["supportsTemperature"], json!(false));
    assert_eq!(compat["requiresDoneMarker"], json!(true));

    for bad_key in ["supportsTemperature", "requiresDoneMarker"] {
        let invalid = json!({
            "providers": {
                "custom-subq": {
                    "baseUrl": "https://api.subq.ai/v1",
                    "api": "openai-completions",
                    "apiKey": "SUBQ_API_KEY",
                    "models": [
                        {
                            "id": "subq-custom",
                            "compat": {
                                bad_key: "not-a-bool",
                                "supportsMaxOutputTokens": "not-a-bool",
                                "supportsEagerToolInputStreaming": "not-a-bool"
                            }
                        }
                    ]
                }
            }
        });
        std::fs::write(&file, serde_json::to_string_pretty(&invalid).unwrap()).unwrap();
        let bad_config = ModelConfig::load_with_home(Some(file.to_str().unwrap()), tmp.path());
        assert!(
            bad_config.error().is_some(),
            "expected schema error for non-bool {bad_key}"
        );
    }
}

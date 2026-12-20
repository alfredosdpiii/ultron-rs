//! Verifies model resolution for frames naming a model other than the session's own.

use crate::common;

use common::{Scripted, TempDir, json_arr, json_obj, model};
use inference::{Frames, Inference, ModelResolver, ModelSettings};
use kernel::{EchoHandler, HostHandler, Signal};
use std::sync::{Arc, Mutex};
use ultron_json::JsonValue;

fn own_model() -> ai::Model {
    model(&json_obj([
        ("provider", JsonValue::from("fake")),
        ("id", JsonValue::from("frame-model")),
        ("api", JsonValue::from("openai-completions")),
        ("contextWindow", JsonValue::from(32_000u64)),
        ("maxTokens", JsonValue::from(8_192u64)),
    ]))
}

fn resolver(asked: Arc<Mutex<Vec<String>>>) -> ModelResolver {
    Arc::new(move |spec: &str| {
        asked.lock().unwrap().push(spec.to_string());
        let (provider, id, key, max_tokens) = match spec {
            "other/m" => ("other", "m", "other-key", 300u64),
            "claude-code/haiku" => ("claude-code", "haiku", "cc-key", 8_192u64),
            _ => return Err(format!("Model \"{spec}\" not found")),
        };
        let mut resolved = model(&json_obj([
            ("provider", JsonValue::from(provider)),
            ("id", JsonValue::from(id)),
            ("api", JsonValue::from("openai-completions")),
            ("contextWindow", JsonValue::from(32_000u64)),
            ("maxTokens", JsonValue::from(max_tokens)),
        ]));
        resolved.base_url = "http://other.invalid/v1".into();
        Ok((resolved, Some(key.to_string())))
    })
}

fn reply(text: &str) -> JsonValue {
    json_obj([
        ("text", JsonValue::from(text)),
        (
            "usage",
            json_obj([
                ("input", JsonValue::from(40u64)),
                ("output", JsonValue::from(8u64)),
                ("cacheRead", JsonValue::from(0u64)),
            ]),
        ),
    ])
}

fn setup(
    replies: Vec<JsonValue>,
    with_resolver: bool,
) -> (Inference, Arc<Scripted>, Arc<Mutex<Vec<String>>>, TempDir) {
    let dir = TempDir::new("frame-models");
    let transport = Arc::new(Scripted::default());
    *transport.replies.lock().unwrap() = replies;
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut handler = Inference::new(
        Arc::new(EchoHandler),
        own_model(),
        Some("own-key".into()),
        transport.clone(),
        dir.path().join("context"),
    );
    if with_resolver {
        handler = handler.with_models(resolver(asked.clone()));
    }
    (handler, transport, asked, dir)
}

fn call(handler: &dyn HostHandler, kind: &str, payload: JsonValue) -> JsonValue {
    let JsonValue::Object(payload) = payload else {
        panic!("payload must be an object");
    };
    handler.handle(kind, payload, &Signal::new()).unwrap()
}

#[test]
fn frame_calls_named_model_with_own_key() {
    let (handler, transport, asked, _dir) = setup(vec![reply("from m")], true);
    let observed = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("t")),
            ("model", JsonValue::from("other/m")),
        ]),
    );
    assert_eq!(observed.get("status").and_then(JsonValue::as_str), Some("complete"));
    assert_eq!(observed.get("value").and_then(JsonValue::as_str), Some("from m"));
    assert_eq!(*asked.lock().unwrap(), ["other/m"]);

    let bodies = transport.bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0].get("model").and_then(JsonValue::as_str), Some("m"));
    let cap = bodies[0]
        .get("max_completion_tokens")
        .or_else(|| bodies[0].get("max_tokens"));
    assert_eq!(cap, Some(&JsonValue::from(300u64)), "{}", bodies[0]);
    assert_eq!(
        *transport.authorizations.lock().unwrap(),
        [Some("Bearer other-key".to_string())]
    );

    let trace = call(
        &handler,
        "rlm.frames",
        json_obj([("id", observed.get("trace_id").cloned().unwrap())]),
    );
    assert_eq!(trace.get("model").and_then(JsonValue::as_str), Some("other/m"), "{trace}");
}

#[test]
fn session_model_needs_no_resolution() {
    let (handler, transport, asked, _dir) = setup(vec![reply("own")], true);
    let observed = call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("t")),
            ("model", JsonValue::from("fake/frame-model")),
        ]),
    );
    assert_eq!(observed.get("value").and_then(JsonValue::as_str), Some("own"));
    assert!(asked.lock().unwrap().is_empty());
    assert_eq!(
        transport.bodies.lock().unwrap()[0]
            .get("model")
            .and_then(JsonValue::as_str),
        Some("frame-model")
    );
    assert_eq!(
        *transport.authorizations.lock().unwrap(),
        [Some("Bearer own-key".to_string())]
    );
}

#[test]
fn unknown_model_refused_unsent() {
    for with_resolver in [true, false] {
        let (handler, transport, _asked, _dir) = setup(vec![], with_resolver);
        let observed = call(
            &handler,
            "rlm.infer",
            json_obj([
                ("task", JsonValue::from("t")),
                ("model", JsonValue::from("nope/x")),
            ]),
        );
        assert_eq!(observed.get("status").and_then(JsonValue::as_str), Some("error"));
        assert_eq!(
            observed.get("error").and_then(JsonValue::as_str),
            Some("Admission refused: model nope/x is not available to this host")
        );
        assert_eq!(
            observed.get("spent"),
            Some(&json_obj([
                ("calls", JsonValue::from(0u64)),
                ("tokens", JsonValue::from(0u64)),
            ]))
        );
        assert!(transport.bodies.lock().unwrap().is_empty());
    }
}

#[test]
fn env_model_routes_code_free_frames() {
    let (handler, transport, asked, _dir) =
        setup(vec![reply("chat"), reply("chat again")], true);
    let env = [(
        config::env::RLM_FRAME_MODEL_ENV.to_string(),
        "claude-code/haiku".to_string(),
    )]
    .into();
    let frames = Frames::new(handler, env, ModelSettings::default);

    let map_reply = call(
        &frames,
        "rlm.map",
        json_obj([(
            "frames",
            json_arr([json_obj([
                ("task", JsonValue::from("cat in French")),
                ("context", json_arr([])),
            ])]),
        )]),
    );
    assert_eq!(
        map_reply
            .get("results")
            .and_then(JsonValue::as_array)
            .unwrap()[0]
            .get("value")
            .and_then(JsonValue::as_str),
        Some("chat")
    );

    let infer_reply = call(
        &frames,
        "rlm.infer",
        json_obj([("task", JsonValue::from("dog in French"))]),
    );
    assert_eq!(
        infer_reply.get("value").and_then(JsonValue::as_str),
        Some("chat again")
    );
    assert_eq!(
        *asked.lock().unwrap(),
        ["claude-code/haiku", "claude-code/haiku"]
    );

    let bodies = transport.bodies.lock().unwrap().clone();
    assert_eq!(
        (
            bodies[0].get("model").cloned(),
            bodies[1].get("model").cloned()
        ),
        (
            Some(JsonValue::from("haiku")),
            Some(JsonValue::from("haiku"))
        )
    );
}

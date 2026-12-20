//! Replays fixtures/exchanges.json (recorded from the TypeScript client by fixtures/generate.mjs) against the same
//! fake Hindsight server: each call's result or error code and every request the server received (request line,
//! headers other than the HTTP stack's own, body bytes) must equal TypeScript's.

mod common;

use common::{FakeHindsight, Normalizer, closed_port, error_text, fill, fixture, strings};
use hindsight::{Endpoint, HindsightBackend, HindsightOptions, hindsight_url};
use kernel::Signal;
use kernel::store::MemoryDocumentStore;
use kernel_apis::{MemoryBackend, MemoryService, worker_gate};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use ultron_json::{JsonMap, JsonValue};

fn json_obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    let mut map = JsonMap::new();
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    JsonValue::Object(map)
}

fn header_pair(name: &str, value: &str) -> JsonValue {
    JsonValue::Array(vec![
        JsonValue::String(name.to_string()),
        JsonValue::String(value.to_string()),
    ])
}

fn options(value: &JsonValue) -> HindsightOptions {
    let base_url = value
        .get("baseUrl")
        .and_then(JsonValue::as_str)
        .expect("baseUrl");
    let bank_id = value
        .get("bankId")
        .and_then(JsonValue::as_str)
        .expect("bankId");
    let scope_tags = value
        .get("scopeTags")
        .and_then(JsonValue::as_object)
        .expect("scopeTags")
        .clone();

    let mut opts = HindsightOptions::new(base_url, bank_id, scope_tags);
    if let Some(headers) = value.get("headers").and_then(JsonValue::as_object) {
        opts.headers = headers
            .iter()
            .map(|(key, val)| (key.clone(), val.as_str().expect("header string").to_string()))
            .collect();
    }
    opts.timeout_ms = value.get("timeoutMs").and_then(JsonValue::as_f64);
    opts.max_response_bytes = value.get("maxResponseBytes").and_then(JsonValue::as_f64);
    opts.ensure_bank = value
        .get("ensureBank")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    opts
}

fn logged(server: &FakeHindsight) -> usize {
    server.raw_requests().as_array().map_or(0, Vec::len)
}

/// Until the server has logged more than `count` requests since the last reset (hang guard 120 s): the fake server
/// offers no signal, so its log is polled.
fn wait_logged_beyond(server: &FakeHindsight, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while logged(server) <= count && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `abortAfterMs` (an abort while the answer is awaited) aborts once the server has logged the call's request, not
/// after a wall-clock delay that a loaded machine can outrun before the request is sent.
fn execute_call(
    server: &FakeHindsight,
    backend: &HindsightBackend,
    planned: &JsonValue,
) -> Result<JsonValue, String> {
    let signal = Signal::new();
    if planned
        .get("abortBefore")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
    {
        signal.abort("aborted");
    }

    let null_value = JsonValue::Null;
    let arg = planned.get("arg").unwrap_or(&null_value);
    let item_id = arg.as_str().unwrap_or_default();
    let operation = planned
        .get("op")
        .and_then(JsonValue::as_str)
        .expect("call op");

    let run = || match operation {
        "recall" => backend.recall(arg, &signal),
        "retain" => backend.retain(arg, &signal),
        "get" => backend.get(item_id, &signal),
        "delete" => backend.delete(item_id, &signal),
        "operation" => backend.operation(item_id, &signal),
        other => panic!("unknown op {other}"),
    };

    if planned.get("abortAfterMs").is_none() {
        return run();
    }

    let before = logged(server);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            wait_logged_beyond(server, before);
            signal.abort("aborted");
        });
        run()
    })
}

fn outcome(result: Result<JsonValue, String>) -> JsonMap {
    let mut out = JsonMap::new();
    match result {
        Ok(value) => {
            out.insert("result".into(), value);
        }
        Err(error) => {
            out.insert("error".into(), JsonValue::String(error_text(&error)));
        }
    }
    out
}

fn merge_maps(mut base: JsonMap, extra: JsonMap) -> JsonValue {
    for (key, value) in extra {
        base.insert(key, value);
    }
    JsonValue::Object(base)
}

fn compare_scenario(
    server: &FakeHindsight,
    expected: &JsonValue,
    closed: u16,
    transport: &[String],
) -> Vec<String> {
    server.reset();
    let normalizer = Normalizer::new(server.port, closed);
    let scenario = fill(expected, &server.base(), closed);
    let scenario_options = scenario.get("options").expect("options");
    let created = HindsightBackend::new(options(scenario_options));

    let created_record = match &created {
        Ok(backend) => json_obj(vec![
            ("namespace", JsonValue::String(backend.namespace())),
            ("scopeTags", JsonValue::Object(backend.scope_tags())),
        ]),
        Err(error) => json_obj(vec![("error", JsonValue::String(error.code.as_str().into()))]),
    };

    let mut calls = Vec::new();
    for planned in scenario
        .get("calls")
        .and_then(JsonValue::as_array)
        .expect("calls array")
    {
        let backend = created.as_ref().expect("calls only on created backends");
        let planned_map = planned.as_object().expect("planned object").clone();
        calls.push(merge_maps(
            planned_map,
            outcome(execute_call(server, backend, planned)),
        ));
    }

    let slow = scenario_options
        .get("bankId")
        .and_then(JsonValue::as_str)
        .is_some_and(|bank| bank.contains("slow"));
    let wanted = expected
        .get("requests")
        .and_then(JsonValue::as_array)
        .map_or(0, Vec::len);
    if slow && wanted > 0 {
        wait_logged_beyond(server, wanted - 1);
    }

    let record = normalizer.apply(&json_obj(vec![
        (
            "name",
            scenario.get("name").cloned().unwrap_or(JsonValue::Null),
        ),
        ("options", scenario_options.clone()),
        ("created", created_record),
        ("calls", JsonValue::Array(calls)),
        ("requests", server.requests(transport)),
    ]));

    let name = expected.get("name").unwrap_or(&JsonValue::Null);
    let mut failures = Vec::new();
    for key in ["created", "calls", "requests"] {
        let rust_val = record.get(key);
        let ts_val = expected.get(key);
        if rust_val != ts_val {
            failures.push(format!(
                "{name} / {key}:\n  rust: {rust_val:?}\n  ts:   {ts_val:?}"
            ));
        }
    }
    failures
}

#[test]
fn backend_matches_typescript() {
    let fixture = fixture();
    let transport = strings(fixture.get("transportHeaders").expect("transportHeaders"));
    let server = FakeHindsight::start();
    let closed = closed_port();
    let mut failures = Vec::new();

    for expected in fixture
        .get("backend")
        .and_then(JsonValue::as_array)
        .expect("backend array")
    {
        failures.extend(compare_scenario(&server, expected, closed, &transport));
    }

    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// What the blocking-http transport sends: transport headers (`host`, `accept`, `connection`, and `content-length`
/// when a body is present) plus the client's sorted headers (`content-type`, `x-extra`). Both `host` and
/// `connection` are in `transportHeaders`, while `accept` is kept and matches TypeScript.
#[test]
fn transport_wire_headers() {
    let fixture = fixture();
    let transport = strings(fixture.get("transportHeaders").expect("transportHeaders"));
    let server = FakeHindsight::start();

    let scope_tags = json_obj(vec![(
        "session",
        JsonValue::Array(vec![JsonValue::String("ultron:session:s1".into())]),
    )])
    .as_object()
    .expect("scope map")
    .clone();

    let mut opts = HindsightOptions::new(server.base(), "ultron", scope_tags);
    opts.headers = vec![
        ("X-Extra".into(), "  v  ".into()),
        ("x-extra".into(), "w".into()),
    ];
    let backend = HindsightBackend::new(opts).expect("create backend");

    assert_eq!(backend.get("d", &Signal::new()), Err("HTTP_ERROR".into()));
    let recall_req = json_obj(vec![
        ("query", JsonValue::String("q".into())),
        (
            "tags",
            JsonValue::Array(vec![JsonValue::String("ultron:session:s1".into())]),
        ),
    ]);
    backend.recall(&recall_req, &Signal::new()).expect("recall");

    let host = format!("127.0.0.1:{}", server.port);
    let raw = server.raw_requests();
    assert_eq!(
        raw.get_index(0).and_then(|req| req.get("headers")),
        Some(&JsonValue::Array(vec![
            header_pair("Host", &host),
            header_pair("Accept", "*/*"),
            header_pair("Connection", "close"),
            header_pair("content-type", "application/json"),
            header_pair("x-extra", "v, w"),
        ]))
    );
    assert_eq!(
        raw.get_index(1).and_then(|req| req.get("headers")),
        Some(&JsonValue::Array(vec![
            header_pair("Host", &host),
            header_pair("Accept", "*/*"),
            header_pair("Connection", "close"),
            header_pair("Content-Length", "42"),
            header_pair("content-type", "application/json"),
            header_pair("x-extra", "v, w"),
        ]))
    );
    assert_eq!(
        raw.get_index(1)
            .and_then(|req| req.get("body"))
            .and_then(JsonValue::as_str),
        Some(r#"{"query":"q","tags":["ultron:session:s1"]}"#)
    );
    assert!(
        transport.iter().any(|item| item == "host")
            && transport.iter().any(|item| item == "connection")
            && !transport.iter().any(|item| item == "accept")
    );
}

#[test]
fn worker_sessions_share_one_bank() {
    let fixture = fixture();
    let expected = fixture.get("worker").expect("worker fixture");
    let transport = strings(fixture.get("transportHeaders").expect("transportHeaders"));
    let server = FakeHindsight::start();
    let closed = closed_port();
    server.reset();

    let normalizer = Normalizer::new(server.port, closed);
    let workers = fill(expected.get("workers").expect("workers"), &server.base(), closed);
    let mut services: HashMap<String, Option<MemoryService>> = HashMap::new();

    for worker in workers.as_array().expect("workers array") {
        let url = worker
            .get("hindsightUrl")
            .and_then(JsonValue::as_str)
            .unwrap_or("off")
            .to_string();
        let bank = worker
            .get("bankId")
            .and_then(JsonValue::as_str)
            .map(String::from);
        let var = move |key: &str| match key {
            hindsight::resolve::HINDSIGHT_BANK_ENV => bank.clone(),
            _ => None,
        };

        let service = Endpoint::at(hindsight_url(Some(&url), None), &var).map(|endpoint| {
            let session_id = worker
                .get("sessionId")
                .and_then(JsonValue::as_str)
                .expect("sessionId");
            let cwd = worker.get("cwd").and_then(JsonValue::as_str).expect("cwd");
            let backend = endpoint
                .session_backend(session_id, cwd, "/home/fixture")
                .expect("session backend");
            MemoryService::new(
                Arc::new(MemoryDocumentStore::new(None)),
                Arc::new(backend),
                worker_gate(),
            )
            .expect("memory service")
        });

        let name = worker
            .get("name")
            .and_then(JsonValue::as_str)
            .expect("worker name");
        services.insert(name.into(), service);
    }

    let mut memory_ids: Vec<JsonValue> = Vec::new();
    let mut steps = Vec::new();

    for step in expected
        .get("steps")
        .and_then(JsonValue::as_array)
        .expect("steps array")
    {
        let worker = step
            .get("worker")
            .and_then(JsonValue::as_str)
            .expect("step worker");
        let kind = step
            .get("type")
            .and_then(JsonValue::as_str)
            .expect("step type");
        let payload = step.get("payload").expect("step payload");

        let mut resolved = payload.clone();
        if let Some(id_val) = resolved.get_mut("id")
            && let Some(index) = id_val.as_str().and_then(|text| text.strip_prefix('$'))
        {
            *id_val = memory_ids[index.parse::<usize>().expect("memory id index")].clone();
        }

        let result = kernel_apis::memory::handle(
            services[worker].as_ref(),
            kind,
            resolved.as_object().expect("payload object"),
            &Signal::new(),
        );
        if kind == "memory.propose"
            && let Ok(value) = &result
            && let Some(mem_id) = value.get("memoryId")
        {
            memory_ids.push(mem_id.clone());
        }

        let head = json_obj(vec![
            ("worker", JsonValue::String(worker.into())),
            ("type", JsonValue::String(kind.into())),
            ("payload", payload.clone()),
        ]);
        steps.push(merge_maps(
            head.as_object().expect("head object").clone(),
            outcome(result),
        ));
    }

    let record = normalizer.apply(&json_obj(vec![
        (
            "workers",
            expected.get("workers").cloned().unwrap_or(JsonValue::Null),
        ),
        ("steps", JsonValue::Array(steps)),
        ("requests", server.requests(&transport)),
    ]));

    let rust_steps = record
        .get("steps")
        .and_then(JsonValue::as_array)
        .expect("rust steps");
    let ts_steps = expected
        .get("steps")
        .and_then(JsonValue::as_array)
        .expect("ts steps");
    for (index, (rust_step, ts_step)) in rust_steps.iter().zip(ts_steps).enumerate() {
        assert_eq!(rust_step, ts_step, "step {index}");
    }
    assert_eq!(record.get("steps"), expected.get("steps"));
    assert_eq!(record.get("requests"), expected.get("requests"));
}

#[test]
fn url_resolution_matches_typescript() {
    for case in fixture()
        .get("urls")
        .and_then(JsonValue::as_array)
        .expect("urls array")
    {
        let env = case.get("env").and_then(JsonValue::as_str);
        let setting = case.get("setting").and_then(JsonValue::as_str);
        let url = hindsight_url(env, setting);
        let url_json = url.clone().map_or(JsonValue::Null, JsonValue::String);

        assert_eq!(Some(&url_json), case.get("worker"), "{case}");
        assert_eq!(Some(&url_json), case.get("autoreview"), "{case}");

        let (effective, source) = hindsight::resolve::resolve(env, setting);
        let mut setup = JsonMap::new();
        if let Some(effective_url) = effective {
            setup.insert("url".into(), JsonValue::String(effective_url));
        }
        setup.insert("source".into(), JsonValue::String(source.as_str().into()));
        assert_eq!(Some(&JsonValue::Object(setup)), case.get("setup"), "{case}");
    }
}

/// `process.env.ULTRON_HINDSIGHT_BANK || "ultron"` (session-worker.ts): an empty bank is the default, any other
/// value is used as it is.
#[test]
fn bank_from_env_uses_default_when_empty() {
    let resolve_endpoint = |bank: Option<&str>| {
        let bank_owned = bank.map(String::from);
        let var = move |key: &str| {
            if key == hindsight::resolve::HINDSIGHT_BANK_ENV {
                bank_owned.clone()
            } else {
                None
            }
        };
        Endpoint::at(hindsight_url(None, None), &var).expect("default endpoint")
    };

    assert_eq!(resolve_endpoint(None).bank, "ultron");
    assert_eq!(resolve_endpoint(Some("")).bank, "ultron");
    assert_eq!(resolve_endpoint(Some(" team ")).bank, " team ");
    assert_eq!(resolve_endpoint(None).url, "http://localhost:8888");
}

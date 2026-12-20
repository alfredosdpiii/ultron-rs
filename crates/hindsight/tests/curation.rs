//! The Rust-only Hindsight 1.1 calls of `HindsightBackend` (memory units, reflect, mental models): no TypeScript
//! reference, so literal requests over a recording transport.

use hindsight::{
    HindsightBackend, HindsightOptions, HttpRequest, HttpResponse, Transport, TransportError,
};
use kernel::Signal;
use kernel_apis::MemoryBackend;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ultron_json::{JsonMap, JsonValue};

fn json_obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    let mut map = JsonMap::new();
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    JsonValue::Object(map)
}

/// Answers each request with the next of `answers` (status, body); keeps `(method, url, body)`.
struct Recorder {
    answers: Mutex<Vec<(u16, JsonValue)>>,
    sent: Mutex<Vec<(String, String, JsonValue)>>,
}

impl Transport for Recorder {
    fn send(
        &self,
        request: HttpRequest,
        _: usize,
        _: Duration,
        _: &Signal,
    ) -> Result<HttpResponse, TransportError> {
        let body = request.body.map_or(JsonValue::Null, |bytes| {
            let text = String::from_utf8(bytes).expect("utf-8 request body");
            ultron_json::parse(&text).expect("json request body")
        });
        self.sent
            .lock()
            .expect("sent lock")
            .push((request.method, request.url, body));

        let (status, answer_body) = self.answers.lock().expect("answers lock").remove(0);
        let response_bytes = if (200..300).contains(&status) {
            answer_body.to_string().into_bytes()
        } else {
            Vec::new()
        };

        Ok(HttpResponse {
            status,
            retry_after: None,
            body: response_bytes,
        })
    }
}

fn backend(answers: Vec<(u16, JsonValue)>) -> (HindsightBackend, Arc<Recorder>) {
    let recorder = Arc::new(Recorder {
        answers: Mutex::new(answers),
        sent: Mutex::new(Vec::new()),
    });
    let tags = json_obj(vec![(
        "project",
        JsonValue::Array(vec![JsonValue::String("ultron:project:p1".into())]),
    )])
    .as_object()
    .expect("scope map")
    .clone();

    let mut options = HindsightOptions::new("http://hs.test", "ultron", tags);
    options.transport = Some(recorder.clone());
    (HindsightBackend::new(options).expect("backend"), recorder)
}

#[test]
fn curation_and_mental_model_endpoints() {
    let model = json_obj(vec![
        ("id", JsonValue::String("ultron-project-p1".into())),
        ("content", JsonValue::String("brief".into())),
    ]);
    let (client, recorder) = backend(vec![
        (
            200,
            json_obj(vec![
                ("id", JsonValue::String("u/1".into())),
                ("tags", JsonValue::Array(Vec::new())),
            ]),
        ),
        (
            200,
            json_obj(vec![
                ("id", JsonValue::String("u/1".into())),
                ("state", JsonValue::String("invalidated".into())),
            ]),
        ),
        (200, json_obj(vec![("text", JsonValue::String("answer".into()))])),
        (404, JsonValue::Null),
        (200, model.clone()),
        (500, JsonValue::Null),
        (
            200,
            json_obj(vec![("operation_id", JsonValue::String("op1".into()))]),
        ),
    ]);

    let signal = Signal::new();
    let invalidate = json_obj(vec![
        ("state", JsonValue::String("invalidated".into())),
        ("reason", JsonValue::String("moved".into())),
    ]);
    let unit_expected = json_obj(vec![
        ("id", JsonValue::String("u/1".into())),
        ("tags", JsonValue::Array(Vec::new())),
    ]);
    let reflect_req = json_obj(vec![("query", JsonValue::String("q".into()))]);
    let reflect_expected = json_obj(vec![("text", JsonValue::String("answer".into()))]);
    let create_model_req = json_obj(vec![("id", JsonValue::String("ultron-project-p1".into()))]);

    assert_eq!(client.unit("u/1", &signal), Ok(unit_expected));
    assert!(client.curate("u/1", &invalidate, &signal).is_ok());
    assert_eq!(client.reflect(&reflect_req, &signal), Ok(reflect_expected));
    assert_eq!(
        client.mental_model("ultron-project-p1", &signal),
        Ok(JsonValue::Null),
        "a missing model is no error"
    );
    assert_eq!(client.mental_model("ultron-project-p1", &signal), Ok(model));
    assert_eq!(
        client.mental_model("ultron-project-p1", &signal),
        Err("HTTP_ERROR".into()),
        "any other failure is"
    );
    assert!(client.create_mental_model(&create_model_req, &signal).is_ok());

    let bank = "http://hs.test/v1/default/banks/ultron";
    let sent: Vec<(String, String, JsonValue)> = recorder.sent.lock().expect("sent lock").clone();
    let expected = [
        ("GET", format!("{bank}/memories/u%2F1"), JsonValue::Null),
        ("PATCH", format!("{bank}/memories/u%2F1"), invalidate),
        ("POST", format!("{bank}/reflect"), reflect_req),
        (
            "GET",
            format!("{bank}/mental-models/ultron-project-p1"),
            JsonValue::Null,
        ),
        (
            "GET",
            format!("{bank}/mental-models/ultron-project-p1"),
            JsonValue::Null,
        ),
        (
            "GET",
            format!("{bank}/mental-models/ultron-project-p1"),
            JsonValue::Null,
        ),
        ("POST", format!("{bank}/mental-models"), create_model_req),
    ];

    assert_eq!(sent.len(), expected.len());
    for ((method, url, body), (want_method, want_url, want_body)) in sent.iter().zip(expected) {
        assert_eq!(
            (method.as_str(), url.as_str(), body),
            (want_method, want_url.as_str(), &want_body)
        );
    }
}

#[test]
fn bank_id_trims_like_javascript() {
    let options = |bank: &str| HindsightOptions::new("http://hs.test", bank, JsonMap::new());
    assert!(HindsightBackend::new(options("\u{85}")).is_ok());
    assert_eq!(
        HindsightBackend::new(options(" \u{a0}\u{feff} "))
            .err()
            .map(|error| error.code.to_string()),
        Some("INVALID_CONFIG".to_string())
    );
}

//! A provider's change to a server's OAuth state is one read-modify-write under the file lock:
//! what another process wrote after this one read the state (a refresh's rotated tokens) is kept,
//! not written back over.

use crate::common::{json_obj, tempdir};
use mcp::oauth::flow::Provider;
use mcp::oauth::store::CredentialStore;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use ultron_json::JsonValue;

const URL: &str = "https://mcp.example.test/mcp";

fn rotate_stored_tokens(other: &mcp::oauth::store::ServerStore) {
    let mut state = other.load().unwrap().unwrap();
    let replacement = json_obj([
        ("access_token", JsonValue::from("a2")),
        ("refresh_token", JsonValue::from("r2")),
    ]);
    if let Some(map) = state.as_object_mut() {
        map.insert("tokens".into(), replacement);
    }
    other.save(&state).unwrap();
}

#[test]
fn provider_update_keeps_rotated_tokens() {
    let dir = tempdir();
    let other = Arc::new(CredentialStore::new(dir.path(), None)).for_server("svc", URL);
    other
        .save(&json_obj([
            ("serverUrl", JsonValue::from(URL)),
            (
                "tokens",
                json_obj([
                    ("access_token", JsonValue::from("a1")),
                    ("refresh_token", JsonValue::from("r1")),
                ]),
            ),
            ("codeVerifier", JsonValue::from("v")),
        ]))
        .unwrap();

    let rotated = Arc::new(AtomicBool::new(false));
    let rotate: Arc<Mutex<Option<mcp::oauth::store::ServerStore>>> =
        Arc::new(Mutex::new(Some(other.clone())));
    let sink: mcp::connection::SecretSink = {
        let rotated = rotated.clone();
        Arc::new(move |_| {
            let Some(store) = rotate.lock().unwrap().take() else {
                return;
            };
            rotate_stored_tokens(&store);
            rotated.store(true, Ordering::SeqCst);
        })
    };

    let store = Arc::new(CredentialStore::new(dir.path(), Some(sink))).for_server("svc", URL);
    let provider = Provider::new(
        URL,
        "http://127.0.0.1:1/callback",
        "c",
        None,
        None,
        &store,
        Box::new(|_| {}),
    );
    provider.invalidate("verifier").unwrap();
    assert!(rotated.load(Ordering::SeqCst));

    let state = other.load().unwrap().unwrap();
    assert_eq!(
        state
            .get("tokens")
            .and_then(|tokens| tokens.get("refresh_token"))
            .and_then(JsonValue::as_str),
        Some("r2")
    );
    assert_eq!(state.get("codeVerifier"), None::<&JsonValue>);
}

//! Ported from packages/coding-agent/test/mcp-oauth-refresh.test.ts and mcp-oauth-store.test.ts
//! with their literal expectations, against fixtures/fake_oauth_server.py.

use crate::common::{http_get_text, http_post_json, json_obj, parse_json, python, tempdir};
use mcp::CancelToken;
use mcp::http::{AuthProvider, Unauthorized};
use mcp::oauth::signin::{OAuthAuth, OAuthSettings, SignInPrompt, sign_in};
use mcp::oauth::store::CredentialStore;
use mcp::oauth::{Challenge, OAuthError};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultron_encoding::Url;
use ultron_json::JsonValue;

struct Server {
    child: Child,
    origin: String,
}

impl Server {
    fn start(args: &[&str]) -> Server {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/fake_oauth_server.py");
        let mut child = Command::new(python())
            .arg(script)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        Server {
            child,
            origin: format!("http://127.0.0.1:{}", line.trim()),
        }
    }

    fn url(&self) -> String {
        format!("{}/mcp", self.origin)
    }

    fn log(&self) -> Vec<String> {
        let text = http_get_text(&format!("{}/__log", self.origin)).unwrap();
        parse_json(&text)
            .as_array()
            .unwrap()
            .iter()
            .filter_map(JsonValue::as_str)
            .map(String::from)
            .collect()
    }

    fn expire_access_tokens(&self) {
        http_post_json(&format!("{}/__expire", self.origin), "{}").unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The browser follows the authorization URL; nobody pastes a redirect URL.
#[derive(Default)]
struct Browser {
    opened: Mutex<Vec<String>>,
}

impl SignInPrompt for Browser {
    fn show_authorization_url(&self, url: &str) {
        self.opened.lock().unwrap().push(url.to_string());
        let url = url.to_string();
        std::thread::spawn(move || {
            let _ = http_get_text(&url);
        });
    }

    fn prompt_for_redirect_url(&self, cancel: &CancelToken) -> Option<String> {
        let start = Instant::now();
        while !cancel.is_cancelled() {
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "the sign-in never ended"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }
}

fn store(dir: &Path) -> Arc<CredentialStore> {
    Arc::new(CredentialStore::new(dir, None))
}

fn signed_in(server: &Server, dir: &Path) {
    let browser = Browser::default();
    sign_in(
        &server.url(),
        &store(dir).for_server("test", &server.url()),
        &OAuthSettings::default(),
        None,
        &browser,
    )
    .unwrap();
}

fn provider(server: &Server, dir: &Path) -> OAuthAuth {
    OAuthAuth::new(
        &server.url(),
        store(dir).for_server("test", &server.url()),
        Box::new(|| Ok(OAuthSettings::default())),
        Arc::default(),
    )
}

fn rejected(server: &Server, token: &str) -> Unauthorized {
    Unauthorized {
        status: 401,
        challenge: None,
        server_url: server.url(),
        token: Some(token.into()),
    }
}

fn lock_entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "lock"))
        .collect()
}

#[test]
fn refreshes_once_across_processes() {
    let server = Server::start(&[]);
    let dir = tempdir();
    signed_in(&server, dir.path());
    server.expire_access_tokens();

    let processes = [
        provider(&server, dir.path()),
        provider(&server, dir.path()),
        provider(&server, dir.path()),
    ];
    std::thread::scope(|scope| {
        for process in &processes {
            let context = rejected(&server, "access-1");
            scope.spawn(move || process.on_unauthorized(&context).unwrap());
        }
    });

    let refreshes = server
        .log()
        .iter()
        .filter(|line| line.starts_with("token refresh "))
        .count();
    assert_eq!(refreshes, 1);
    for process in &processes {
        assert_eq!(process.token().unwrap().as_deref(), Some("access-2"));
    }
    assert_eq!(lock_entries(dir.path()), Vec::<PathBuf>::new());
}

#[test]
fn waits_for_running_refresh() {
    let server = Server::start(&[]);
    let dir = tempdir();
    signed_in(&server, dir.path());
    server.expire_access_tokens();
    let auth = provider(&server, dir.path());
    auth.on_unauthorized(&rejected(&server, "access-1")).unwrap();
    let state = store(dir.path())
        .for_server("test", &server.url())
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(
        state
            .get("tokens")
            .and_then(|tokens| tokens.get("access_token"))
            .and_then(JsonValue::as_str),
        Some("access-2")
    );
}

#[test]
fn rejects_wrong_issuer_response() {
    let server = Server::start(&["--iss", "https://attacker.example"]);
    let dir = tempdir();
    let error = sign_in(
        &server.url(),
        &store(dir.path()).for_server("test", &server.url()),
        &OAuthSettings::default(),
        None,
        &Browser::default(),
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "OAuth issuer mismatch: expected \"{}\", received \"https://attacker.example\"",
            server.origin
        )
    );
}

#[test]
fn step_up_keeps_granted_scope() {
    let server = Server::start(&[]);
    let dir = tempdir();
    let srv_store = store(dir.path()).for_server("test", &server.url());
    let browser = Browser::default();
    let sign_in_with = |challenge: Challenge| {
        sign_in(
            &server.url(),
            &srv_store,
            &OAuthSettings::default(),
            Some(&challenge),
            &browser,
        )
        .unwrap();
    };

    sign_in_with(Challenge {
        scope: Some("issues:read".into()),
        ..Challenge::default()
    });
    assert_eq!(
        srv_store
            .load()
            .unwrap()
            .unwrap()
            .get("tokens")
            .and_then(|tokens| tokens.get("scope"))
            .and_then(JsonValue::as_str),
        Some("issues:read")
    );

    sign_in_with(Challenge {
        error: Some("insufficient_scope".into()),
        scope: Some("issues:write".into()),
        ..Challenge::default()
    });
    let scopes: Vec<Option<String>> = browser
        .opened
        .lock()
        .unwrap()
        .iter()
        .map(|raw| {
            Url::parse(raw)
                .unwrap()
                .query_pairs()
                .into_iter()
                .find(|(key, _)| key == "scope")
                .map(|(_, val)| val)
        })
        .collect();
    assert_eq!(
        scopes,
        [
            Some("issues:read".to_string()),
            Some("issues:read issues:write".to_string())
        ]
    );
    assert_eq!(
        srv_store
            .load()
            .unwrap()
            .unwrap()
            .get("tokens")
            .and_then(|tokens| tokens.get("scope"))
            .and_then(JsonValue::as_str),
        Some("issues:read issues:write")
    );
}

#[test]
fn uses_configured_metadata_url() {
    let server = Server::start(&[]);
    let dir = tempdir();
    let settings = OAuthSettings {
        auth_server_metadata_url: Some(format!("{}/missing", server.origin)),
        ..OAuthSettings::default()
    };
    let error = sign_in(
        &server.url(),
        &store(dir.path()).for_server("test", &server.url()),
        &settings,
        None,
        &Browser::default(),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("HTTP 404 loading authorization server metadata"),
        "{error}"
    );
}

#[test]
fn insufficient_scope_needs_sign_in() {
    let server = Server::start(&[]);
    let dir = tempdir();
    let auth = provider(&server, dir.path());
    let context = Unauthorized {
        status: 403,
        challenge: Some("Bearer error=\"insufficient_scope\", scope=\"issues:write\"".into()),
        server_url: server.url(),
        token: Some("access-1".into()),
    };
    let error = auth.on_unauthorized(&context).unwrap_err();
    assert_eq!(
        error.to_string(),
        OAuthError::AuthorizationRequired.to_string()
    );
}

const SERVER_URL: &str = "https://mcp.example.com/mcp";

fn state(access_token: &str) -> JsonValue {
    json_obj([
        ("serverUrl", JsonValue::from(SERVER_URL)),
        (
            "tokens",
            json_obj([
                ("access_token", JsonValue::from(access_token)),
                ("token_type", JsonValue::from("Bearer")),
            ]),
        ),
    ])
}

fn stored_keys(dir: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join("mcp-auth.json")).unwrap();
    let value = parse_json(&text);
    value.as_object().unwrap().keys().cloned().collect()
}

#[test]
fn store_separates_shared_url() {
    let dir = tempdir();
    let cred_store = store(dir.path());
    cred_store
        .for_server("work", SERVER_URL)
        .save(&state("work-token"))
        .unwrap();
    cred_store
        .for_server("personal", SERVER_URL)
        .save(&state("personal-token"))
        .unwrap();

    let token = |name: &str| {
        cred_store
            .for_server(name, SERVER_URL)
            .load()
            .unwrap()
            .and_then(|obj| obj.get("tokens")?.get("access_token").cloned())
    };
    assert_eq!(token("work"), Some(JsonValue::from("work-token")));
    assert_eq!(token("personal"), Some(JsonValue::from("personal-token")));
    assert!(cred_store.remove("work", SERVER_URL).unwrap());
    assert_eq!(
        cred_store.for_server("work", SERVER_URL).load().unwrap(),
        None
    );
    assert_eq!(
        cred_store
            .tokens("personal", SERVER_URL)
            .unwrap()
            .unwrap()
            .get("access_token")
            .and_then(JsonValue::as_str),
        Some("personal-token")
    );
}

#[test]
fn store_migrates_legacy_url_key() {
    let dir = tempdir();
    std::fs::write(
        dir.path().join("mcp-auth.json"),
        json_obj([(SERVER_URL, state("legacy-token"))]).to_string(),
    )
    .unwrap();
    let cred_store = store(dir.path());
    assert_eq!(
        cred_store
            .tokens("work", SERVER_URL)
            .unwrap()
            .unwrap()
            .get("access_token")
            .and_then(JsonValue::as_str),
        Some("legacy-token")
    );
    assert_eq!(stored_keys(dir.path()), [SERVER_URL]);

    let loaded = cred_store
        .for_server("my_work", SERVER_URL)
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(
        loaded
            .get("tokens")
            .and_then(|tokens| tokens.get("access_token"))
            .and_then(JsonValue::as_str),
        Some("legacy-token")
    );
    assert_eq!(
        cred_store
            .tokens("my-work", SERVER_URL)
            .unwrap()
            .unwrap()
            .get("access_token")
            .and_then(JsonValue::as_str),
        Some("legacy-token")
    );
    assert_eq!(
        cred_store
            .for_server("personal", SERVER_URL)
            .load()
            .unwrap(),
        None
    );
    assert_eq!(
        stored_keys(dir.path()),
        [format!("mcp__my_work|{SERVER_URL}")]
    );
}

#[test]
fn store_signs_out_legacy_key() {
    let dir = tempdir();
    std::fs::write(
        dir.path().join("mcp-auth.json"),
        json_obj([(SERVER_URL, state("legacy-token"))]).to_string(),
    )
    .unwrap();
    let cred_store = store(dir.path());
    assert!(cred_store.remove("work", SERVER_URL).unwrap());
    assert_eq!(stored_keys(dir.path()), Vec::<String>::new());
    assert!(!cred_store.remove("work", SERVER_URL).unwrap());
}

fn wait_for_lock_renewals(lock: &Path, target: usize) {
    let mut seen = std::fs::metadata(lock).unwrap().modified().unwrap();
    let mut renewals = 0;
    let start = Instant::now();
    while renewals < target {
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "the lock was not renewed"
        );
        let modified = std::fs::metadata(lock).unwrap().modified().unwrap();
        if modified != seen {
            renewals += 1;
            seen = modified;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn held_refresh_lock_renews() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempdir();
    let timed = || {
        Arc::new(
            CredentialStore::new(dir.path(), None)
                .with_refresh_timing(Duration::from_secs(2), Duration::from_millis(100)),
        )
    };
    let first = timed().for_server("test", SERVER_URL);
    let second = timed().for_server("test", SERVER_URL);
    let lock = first.refresh_lock_path().unwrap();
    let released = AtomicBool::new(false);
    let (held, holding) = std::sync::mpsc::channel();

    std::thread::scope(|scope| {
        scope.spawn(|| {
            first
                .with_refresh_lock(|| {
                    held.send(()).unwrap();
                    wait_for_lock_renewals(&lock, 30);
                    released.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .unwrap();
        });
        holding
            .recv_timeout(Duration::from_secs(120))
            .expect("the first refresh never took the lock");
        second
            .with_refresh_lock(|| {
                assert!(
                    released.load(Ordering::SeqCst),
                    "the lock was taken over mid-refresh"
                );
                Ok(())
            })
            .unwrap();
    });
    assert!(!lock.exists());
}

#[test]
fn refreshes_do_not_block_other_servers() {
    let dir = tempdir();
    let cred_store = store(dir.path());
    let (one, two) = (
        cred_store.for_server("one", SERVER_URL),
        cred_store.for_server("two", SERVER_URL),
    );
    one.with_refresh_lock(|| {
        let (done, finished) = std::sync::mpsc::channel();
        let two = two.clone();
        std::thread::spawn(move || {
            let _ = done.send(two.with_refresh_lock(|| Ok(())));
        });
        finished
            .recv_timeout(Duration::from_secs(120))
            .expect("the other server's refresh waited")
            .unwrap();
        Ok(())
    })
    .unwrap();
}

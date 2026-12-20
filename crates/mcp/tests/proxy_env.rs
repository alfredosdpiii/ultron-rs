//! The MCP crate's HTTP clients take their proxies from the injected environment
//! (`ConnectionEnv::proxy`, undici's `EnvHttpProxyAgent` semantics through
//! `ai_types::net::ProxyEnv`), as the TypeScript gateway's requests go through the worker's
//! `configureHttpDispatcher`: the streamable HTTP transport, OAuth discovery during sign-in, and
//! the token refresh a connection does on its own. The servers are under `.invalid` (they never
//! resolve), so only the 127.0.0.1 fake proxy can answer; `NO_PROXY` hosts go direct; this
//! process's own environment is never consulted.
#![allow(
    clippy::disallowed_methods,
    reason = "tests may use the system temp directory"
)]

mod common;

#[path = "support/fake_proxy.rs"]
mod fake_proxy;

use ai_types::net::ProxyEnv;
use common::{json_map, json_obj, tempdir};
use fake_proxy::FakeProxy;
use mcp::config::{Scope, ServerEntry};
use mcp::connection::{Connection, ConnectionEnv};
use mcp::http::{HttpOptions, HttpTransport};
use mcp::oauth::store::CredentialStore;
use mcp::{Client, ClientOptions, Transport};
use std::sync::Arc;
use ultron_json::JsonValue;

fn proxy_env(vars: &[(&str, String)]) -> ProxyEnv {
    let vars: Vec<(String, String)> = vars
        .iter()
        .map(|(key, val)| (key.to_string(), val.clone()))
        .collect();
    ProxyEnv::from_lookup(&move |key: &str| {
        vars.iter()
            .find(|(name, _)| name == key)
            .map(|(_, val)| val.clone())
    })
}

fn server_entry(url: &str, headers: Option<JsonValue>) -> ServerEntry {
    let mut config = json_map([("url", JsonValue::from(url))]);
    if let Some(headers) = headers {
        config.insert("headers".into(), headers);
    }
    ServerEntry {
        name: "remote".into(),
        config,
        source: "test".into(),
        scope: Scope::Global,
    }
}

fn conn_env(root: &std::path::Path, proxy: Option<ProxyEnv>) -> ConnectionEnv {
    ConnectionEnv {
        cwd: root.to_path_buf(),
        home: root.to_path_buf(),
        client_version: "1.0.0".into(),
        proxy,
        ..ConnectionEnv::default()
    }
}

fn connect(transport: HttpTransport) -> Result<(), mcp::Error> {
    let client = Client::new(ClientOptions {
        name: "proxy-test".into(),
        version: "1.0.0".into(),
        ..ClientOptions::default()
    });
    let result = client
        .connect(Arc::new(transport) as Arc<dyn Transport>)
        .map(drop);
    client.close();
    result
}

/// A connection (`ConnectionEnv::proxy` from the run's `HTTP_PROXY`) initializes and lists tools
/// through the proxy, in absolute form (the decided deviation from undici's `proxyTunnel: true`).
#[test]
fn http_connection_uses_injected_proxy() {
    let proxy = FakeProxy::start();
    let tmp = tempdir();
    let env = conn_env(tmp.path(), Some(proxy_env(&[("HTTP_PROXY", proxy.url())])));
    let headers = json_obj([("Authorization", JsonValue::from("Bearer fixture-token"))]);
    let connection = Connection::new(server_entry("http://mcp.invalid/mcp", Some(headers)), env);
    connection.get_client().unwrap();

    let tools = connection.tools();
    assert_eq!(tools.len(), 1, "{tools:?}");
    assert_eq!(
        tools[0].get("name").and_then(JsonValue::as_str),
        Some("echo")
    );
    connection.close();
    assert_eq!(
        proxy.next().as_deref(),
        Some("POST http://mcp.invalid/mcp HTTP/1.1")
    );
}

/// `https_proxy` serves `https:` servers through a CONNECT tunnel; a refused tunnel fails the
/// connection.
#[test]
fn https_server_tunnels_with_connect() {
    let proxy = FakeProxy::start();
    let transport = HttpTransport::new(HttpOptions {
        url: "https://mcp.invalid/mcp".into(),
        proxy: Some(proxy_env(&[("https_proxy", proxy.url())])),
        ..HttpOptions::default()
    });
    assert!(connect(transport).is_err());
    assert_eq!(
        proxy.next().as_deref(),
        Some("CONNECT mcp.invalid:443 HTTP/1.1")
    );
}

/// A `NO_PROXY` host is reached directly; the proxy sees nothing.
#[test]
fn no_proxy_server_goes_direct() {
    let proxy = FakeProxy::start();
    let server = FakeProxy::start();
    let transport = HttpTransport::new(HttpOptions {
        url: format!("http://127.0.0.1:{}/mcp", server.port),
        proxy: Some(proxy_env(&[
            ("HTTP_PROXY", proxy.url()),
            ("NO_PROXY", "localhost, 127.0.0.1".into()),
        ])),
        ..HttpOptions::default()
    });
    connect(transport).unwrap();
    assert_eq!(server.next().as_deref(), Some("POST /mcp HTTP/1.1"));
    assert_eq!(
        proxy.drain(),
        Vec::<String>::new(),
        "the proxy saw a NO_PROXY request"
    );
}

/// Sign-in discovery (`ultron mcp login`, `/mcp login`) goes through the connection's proxies.
#[test]
fn oauth_sign_in_discovers_via_proxy() {
    let proxy = FakeProxy::start();
    let tmp = tempdir();
    let env = conn_env(tmp.path(), Some(proxy_env(&[("HTTP_PROXY", proxy.url())])));
    let connection = Connection::new(server_entry("http://mcp.invalid/mcp", None), env);
    let settings = connection.oauth_settings().unwrap();
    let credentials = Arc::new(CredentialStore::new(&tmp.path().join("agent"), None));

    struct NoBrowser;
    impl mcp::oauth::signin::SignInPrompt for NoBrowser {
        fn show_authorization_url(&self, url: &str) {
            panic!("the sign-in reached the browser step: {url}");
        }
        fn prompt_for_redirect_url(&self, _: &mcp::CancelToken) -> Option<String> {
            None
        }
    }

    let result = mcp::oauth::signin::sign_in(
        "http://mcp.invalid/mcp",
        &credentials.for_server("remote", "http://mcp.invalid/mcp"),
        &settings,
        None,
        &NoBrowser,
    );
    assert!(result.is_err());

    let seen = proxy.drain();
    let expected_discovery =
        "GET http://mcp.invalid/.well-known/oauth-protected-resource/mcp HTTP/1.1";
    assert!(
        seen.iter().any(|line| line == expected_discovery),
        "{seen:?}"
    );
    assert!(
        seen.iter().all(|line| line.contains("http://mcp.invalid/")),
        "{seen:?}"
    );
}

/// The token refresh a connection does on its own (an expired access token with a refresh token)
/// discovers the authorization server through the proxy, then the request goes out with the old
/// token, as TypeScript does.
#[test]
fn token_refresh_uses_injected_proxy() {
    let proxy = FakeProxy::start();
    let tmp = tempdir();
    let agent = tmp.path().join("agent");
    let credentials = Arc::new(CredentialStore::new(&agent, None));
    credentials
        .for_server("remote", "http://mcp.invalid/mcp")
        .save(&json_obj([
            (
                "tokens",
                json_obj([
                    ("access_token", JsonValue::from("old-access")),
                    ("refresh_token", JsonValue::from("fixture-refresh")),
                    ("token_type", JsonValue::from("Bearer")),
                ]),
            ),
            ("tokensExpireAt", JsonValue::from(1)),
            (
                "clientInformation",
                json_obj([("client_id", JsonValue::from("fixture-client"))]),
            ),
        ]))
        .unwrap();

    let env = ConnectionEnv {
        credentials: Some(credentials),
        ..conn_env(tmp.path(), Some(proxy_env(&[("HTTP_PROXY", proxy.url())])))
    };
    let connection = Connection::new(server_entry("http://mcp.invalid/mcp", None), env);
    connection.get_client().unwrap();
    connection.close();

    let lines = proxy
        .until("POST http://mcp.invalid/mcp HTTP/1.1")
        .unwrap_or_else(|lines| panic!("no initialize through the proxy: {lines:?}"));
    assert_eq!(
        lines.first().map(String::as_str),
        Some("GET http://mcp.invalid/.well-known/oauth-protected-resource/mcp HTTP/1.1"),
        "{lines:?}"
    );
}

/// A client built from an injected environment without proxy variables connects directly whatever
/// this process's own environment names: this test runs itself again as a child whose environment
/// points at a proxy.
#[test]
fn injected_env_ignores_process_env() {
    if let Ok(port) = std::env::var("MCP_PROXY_CHILD_SERVER") {
        let transport = HttpTransport::new(HttpOptions {
            url: format!("http://127.0.0.1:{port}/mcp"),
            proxy: Some(ProxyEnv::default()),
            ..HttpOptions::default()
        });
        connect(transport).unwrap();
        return;
    }

    let server = FakeProxy::start();
    let proxy = FakeProxy::start();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "injected_env_ignores_process_env",
            "--test-threads=1",
        ])
        .env("MCP_PROXY_CHILD_SERVER", server.port.to_string())
        .env("HTTP_PROXY", proxy.url())
        .env("http_proxy", proxy.url())
        .env("ALL_PROXY", proxy.url())
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(server.next().as_deref(), Some("POST /mcp HTTP/1.1"));
    assert_eq!(
        proxy.drain(),
        Vec::<String>::new(),
        "the process environment's proxy was used"
    );
}

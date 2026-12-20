//! Services' credentials (`service_key`): names no model provider uses, env
//! before `auth.json`, origin binding, https unless local, and URL helpers.

use config::auth::{
    D1_KEY, KeyOrigin, NEO4J_PASSWORD, SUBQ_KEY, TYPESAFE_KEY, display_url, key_origin,
    save_service_key, secure_url, service_key, url_origin,
};
use ultron_json::{JsonMap, JsonValue};

use crate::common::TempDir;

fn fake(label: &str) -> String {
    ["fake-", label, "-key"].concat()
}

fn api_key_entry(key: &str, origin: Option<&str>) -> JsonValue {
    let mut entry = JsonMap::new();
    entry.insert("type".into(), JsonValue::from("api_key"));
    entry.insert("key".into(), JsonValue::from(key));
    if let Some(origin) = origin {
        entry.insert("origin".into(), JsonValue::from(origin));
    }
    JsonValue::Object(entry)
}

#[test]
fn service_keys_use_namespaced_entries() {
    for key in [SUBQ_KEY, TYPESAFE_KEY, D1_KEY, NEO4J_PASSWORD] {
        assert!(key.entry.contains(':'), "{key:?}");
    }
    assert_eq!(
        [SUBQ_KEY.env, TYPESAFE_KEY.env, D1_KEY.env, NEO4J_PASSWORD.env],
        [
            "SUBQUADRATIC_API_KEY",
            "TYPESAFE_API_KEY",
            "ULTRON_D1_KEY",
            "NEO4J_PASSWORD"
        ]
    );
    assert_eq!(SUBQ_KEY.env_aliases, &["SUBQ_API_KEY"]);
    assert!(TYPESAFE_KEY.env_aliases.is_empty());
    assert!(D1_KEY.env_aliases.is_empty());
    assert!(NEO4J_PASSWORD.env_aliases.is_empty());
}

#[test]
fn subq_key_env_aliases_and_origin() {
    let dir = TempDir::new("subq-key");
    let auth = dir.path().join("auth.json");
    let none = |_: &str| None;
    let api = "https://api.subq.ai/v1/systemone";

    assert_eq!(service_key(&SUBQ_KEY, &none, &auth, api), Ok(None));
    assert_eq!(key_origin(&SUBQ_KEY, &none, &auth), KeyOrigin::Unset);

    let primary_val = fake("subq-primary");
    let alias_val = fake("subq-alias");

    let primary_only = |name: &str| (name == "SUBQUADRATIC_API_KEY").then(|| primary_val.clone());
    assert_eq!(key_origin(&SUBQ_KEY, &primary_only, &auth), KeyOrigin::Env);
    assert_eq!(
        service_key(&SUBQ_KEY, &primary_only, &auth, api),
        Ok(Some(primary_val.clone()))
    );

    let alias_only = |name: &str| (name == "SUBQ_API_KEY").then(|| alias_val.clone());
    assert_eq!(key_origin(&SUBQ_KEY, &alias_only, &auth), KeyOrigin::Env);
    assert_eq!(
        service_key(&SUBQ_KEY, &alias_only, &auth, api),
        Ok(Some(alias_val.clone()))
    );

    let both = |name: &str| match name {
        "SUBQUADRATIC_API_KEY" => Some(primary_val.clone()),
        "SUBQ_API_KEY" => Some(alias_val.clone()),
        _ => None,
    };
    assert_eq!(service_key(&SUBQ_KEY, &both, &auth, api), Ok(Some(primary_val)));

    let blank_primary = |name: &str| match name {
        "SUBQUADRATIC_API_KEY" => Some("   ".into()),
        "SUBQ_API_KEY" => Some(alias_val.clone()),
        _ => None,
    };
    assert_eq!(
        service_key(&SUBQ_KEY, &blank_primary, &auth, api),
        Ok(Some(alias_val.clone()))
    );

    assert!(service_key(&SUBQ_KEY, &alias_only, &auth, "http://api.subq.ai/v1/systemone").is_err());
    assert_eq!(
        service_key(&SUBQ_KEY, &alias_only, &auth, "http://127.0.0.1:8080/v1/systemone"),
        Ok(Some(alias_val.clone()))
    );

    let stored_val = fake("subq-stored");
    save_service_key(&auth, &SUBQ_KEY, &format!(" {stored_val} "), api).unwrap();
    let stored = ultron_json::parse(&std::fs::read_to_string(&auth).unwrap()).unwrap();
    let mut expected = JsonMap::new();
    expected.insert(
        "judge:subq".into(),
        api_key_entry(&stored_val, Some("https://api.subq.ai")),
    );
    assert_eq!(stored, JsonValue::Object(expected));
    assert_eq!(
        key_origin(&SUBQ_KEY, &none, &auth),
        KeyOrigin::Stored("https://api.subq.ai".into())
    );
    assert_eq!(service_key(&SUBQ_KEY, &none, &auth, api), Ok(Some(stored_val)));
    assert!(service_key(&SUBQ_KEY, &none, &auth, "https://other.example/v1/systemone").is_err());
    assert_eq!(service_key(&SUBQ_KEY, &alias_only, &auth, api), Ok(Some(alias_val)));
}

#[test]
fn stored_service_key_bound_to_origin() {
    let dir = TempDir::new("d1-key");
    let auth = dir.path().join("auth.json");
    let none = |_: &str| None;
    let server = "https://mini.tail.example:18091";
    assert_eq!(service_key(&D1_KEY, &none, &auth, server), Ok(None));
    assert_eq!(key_origin(&D1_KEY, &none, &auth), KeyOrigin::Unset);
    let d1_val = fake("d1");
    save_service_key(&auth, &D1_KEY, &format!(" {d1_val} "), &format!("{server}/")).unwrap();
    let stored = ultron_json::parse(&std::fs::read_to_string(&auth).unwrap()).unwrap();
    let mut expected = JsonMap::new();
    expected.insert("judge:d1".into(), api_key_entry(&d1_val, Some(server)));
    assert_eq!(stored, JsonValue::Object(expected));
    assert_eq!(service_key(&D1_KEY, &none, &auth, server), Ok(Some(d1_val)));
    assert_eq!(key_origin(&D1_KEY, &none, &auth), KeyOrigin::Stored(server.to_string()));
    assert_eq!(
        service_key(&D1_KEY, &none, &auth, "https://elsewhere.example"),
        Err(format!(
            "the judge:d1 credential in auth.json was saved for {server}, \
             not https://elsewhere.example (save it again for this server \
             with `ultron setup`, or set ULTRON_D1_KEY)"
        ))
    );

    let env_key = fake("env");
    let env = |name: &str| (name == "ULTRON_D1_KEY").then(|| env_key.clone());
    assert_eq!(
        service_key(&D1_KEY, &env, &auth, "https://any.example"),
        Ok(Some(fake("env")))
    );
    assert_eq!(key_origin(&D1_KEY, &env, &auth), KeyOrigin::Env);
    assert_eq!(
        service_key(&D1_KEY, &env, &auth, "http://any.example"),
        Err("http://any.example is not https: a credential goes over plain http only to this machine"
            .into())
    );

    let mut raw = JsonMap::new();
    raw.insert("judge:d1".into(), api_key_entry(&fake("old"), None));
    let mut oauth = JsonMap::new();
    oauth.insert("type".into(), JsonValue::from("oauth"));
    raw.insert("judge:typesafe".into(), JsonValue::Object(oauth));
    std::fs::write(&auth, JsonValue::Object(raw).to_string()).unwrap();
    assert!(service_key(&D1_KEY, &none, &auth, server).is_err());
    assert_eq!(service_key(&TYPESAFE_KEY, &none, &auth, server), Ok(None));
    assert_eq!(service_key(&NEO4J_PASSWORD, &none, &auth, server), Ok(None));
}

#[test]
fn service_urls_require_https_or_local() {
    for local in [
        "http://127.0.0.1:7474",
        "http://localhost:18091/x",
        "http://[::1]:3789",
        "https://neo4j.example",
    ] {
        assert_eq!(secure_url(local), Ok(()), "{local}");
    }
    for remote in [
        "http://neo4j.example",
        "http://10.0.0.2:7474",
        "ftp://h",
        "neo4j.example",
    ] {
        assert!(secure_url(remote).is_err(), "{remote}");
    }
    assert_eq!(
        display_url("https://neo4j:hunter2@Neo4j.example:7473/db?x=1"),
        "https://Neo4j.example:7473/db?x=1"
    );
    assert_eq!(display_url("https://neo4j.example"), "https://neo4j.example");
    assert_eq!(
        url_origin("HTTPS://user:pw@Mini.Tail.Example:18091/decide"),
        Some("https://mini.tail.example:18091".into())
    );
    assert_eq!(url_origin("mini"), None);
}

#[test]
fn service_url_and_memory_backend_names() {
    use config::settings::service_url;
    assert_eq!(service_url(None, None, "http://d"), Some("http://d".into()));
    assert_eq!(
        service_url(Some(" "), Some(" http://s "), "http://d"),
        Some("http://s".into())
    );
    assert_eq!(
        service_url(Some("http://e"), Some("http://s"), "http://d"),
        Some("http://e".into())
    );
    for off in ["off", "NONE", "0", "False"] {
        assert_eq!(service_url(Some(off), Some("http://s"), "http://d"), None, "{off}");
    }
    assert_eq!(config::keys::memory_backend_name(" Memorantado "), Some("memorantado"));
    assert_eq!(config::keys::memory_backend_name("detect"), None);
    let global = ultron_json::parse(r#"{"memory":{"backend":"HINDSIGHT"}}"#).unwrap();
    assert_eq!(
        config::keys::memory_backend(global.as_object().unwrap()),
        Some("hindsight")
    );
}

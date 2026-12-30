//! Integration tests for PR-30: versioned per-principal preferences, v1 -> v2 migration,
//! strict principal isolation, two-tab optimistic revision conflict + retry, KeyChord
//! normalization (Mac/Win), reserved key rejection, layered keybindings.json resolution,
//! conflict diagnostics, reset-to-default, restricted controls, and authenticated HTTP routes.

use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::identity::{InviteScope, PersonRole, wall_now_ms};
use roam_server::lease::PeerAuthPolicy;
use roam_server::preferences::{
    COMMANDS_BINDINGS_PATH, COMMANDS_KEYBINDINGS_JSON_PATH, COMMANDS_RESET_PATH, CURRENT_SCHEMA_VERSION, CommandScope,
    KeyPlatform, KeybindingChange, KeybindingsLayerMap, PREFERENCES_MIGRATE_PATH, PREFERENCES_PATH, PreferenceError,
    PreferenceWrite, PreferencesStore, default_command_catalog, is_reserved_chord, normalize_chord,
    resolve_chord_for_platform,
};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn pref_tmp_base() -> PathBuf {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return path;
            }
        }
    }
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(&path).expect("mkdir target tmp");
    path
}

fn make_pref_boot_config() -> (TempDir, ServerBootConfig) {
    let td = TempDir::new_in(pref_tmp_base()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let data = td.path().join("d");
    let state = td.path().join("s");
    let rt = td.path().join("r");
    for dir in [&data, &state, &rt] {
        fs::create_dir(dir).expect("mkdir");
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir: data,
            state_dir: state,
            runtime_dir: Some(rt),
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        version: "1.0.2-test".to_owned(),
        build: Some("test-pr30".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    (td, cfg)
}

async fn pref_http(port: u16, method: &str, path: &str, bearer: Option<&str>, body: Option<&str>) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let body_bytes = body.map_or(&[][..], str::as_bytes);
    let mut raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body_bytes.len()
    );
    if let Some(tok) = bearer {
        raw.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if body.is_some() {
        raw.push_str("Content-Type: application/json\r\n");
    }
    raw.push_str("\r\n");
    stream.write_all(raw.as_bytes()).await.expect("write headers");
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).await.expect("write body");
    }
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8_lossy(&buf);
    let (head, resp_body) = text.split_once("\r\n\r\n").expect("valid http response");
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("status code");
    let parsed: Value = serde_json::from_str(resp_body.trim()).unwrap_or(Value::Null);
    (status, parsed)
}

#[test]
fn chord_normalization_platforms_and_reserved_keys() {
    assert_eq!(normalize_chord("Shift + Mod + K").unwrap(), "mod+shift+k");
    assert_eq!(normalize_chord("cmd+esc").unwrap(), "meta+escape");
    assert_eq!(normalize_chord("Option+Return").unwrap(), "alt+enter");
    assert_eq!(
        resolve_chord_for_platform("mod+shift+p", KeyPlatform::Mac).unwrap(),
        "shift+meta+p"
    );
    assert_eq!(
        resolve_chord_for_platform("mod+shift+p", KeyPlatform::WindowsLinux).unwrap(),
        "ctrl+shift+p"
    );
    assert!(is_reserved_chord("mod+w"));
    assert!(is_reserved_chord("ctrl+t"));
    assert!(is_reserved_chord("alt+f4"));
    assert!(is_reserved_chord("f12"));
    assert!(!is_reserved_chord("mod+k"));
    assert!(!is_reserved_chord("alt+j"));
}

#[test]
fn preferences_v1_to_v2_migration_and_isolation() {
    let store = PreferencesStore::open_in_memory().expect("open store");
    store
        .set(PreferenceWrite {
            person_id: "alice",
            namespace: "pi.chrome",
            key: "theme",
            schema_version: 1,
            value: json!("dark"),
            expected_revision: Some(0),
            now_ms: 100,
        })
        .expect("v1 theme");
    store
        .set(PreferenceWrite {
            person_id: "alice",
            namespace: "pi.commands",
            key: "keys",
            schema_version: 1,
            value: json!({ "pi.commands.quick-action": "Alt+Shift+J" }),
            expected_revision: Some(0),
            now_ms: 100,
        })
        .expect("v1 keys");
    store
        .set(PreferenceWrite {
            person_id: "alice",
            namespace: "pi.chrome",
            key: "corrupt",
            schema_version: 1,
            value: Value::Null,
            expected_revision: Some(0),
            now_ms: 100,
        })
        .expect("v1 null");
    store
        .set(PreferenceWrite {
            person_id: "bob",
            namespace: "pi.chrome",
            key: "theme",
            schema_version: 1,
            value: json!("light"),
            expected_revision: Some(0),
            now_ms: 100,
        })
        .expect("bob v1 theme");

    let report = store.migrate_v1_to_v2("alice", 200).expect("migrate alice");
    assert_eq!(report.migrated, 2);
    assert_eq!(report.reset_to_default, 1);
    assert_eq!(report.already_current, 0);

    let theme = store.get("alice", "pi.chrome", "theme").unwrap().unwrap();
    assert_eq!(theme.schema_version, CURRENT_SCHEMA_VERSION);
    assert_eq!(theme.value, json!({ "mode": "dark", "highContrast": false }));

    let keys = store.get("alice", "pi.commands", "keys").unwrap().unwrap();
    assert_eq!(keys.schema_version, CURRENT_SCHEMA_VERSION);
    assert_eq!(
        keys.value,
        json!({ "pi.commands.quick-action": { "add": ["alt+shift+j"], "remove": [] } })
    );
    assert!(store.get("alice", "pi.chrome", "corrupt").unwrap().is_none());

    let second = store.migrate_v1_to_v2("alice", 300).expect("migrate again");
    assert_eq!(second.migrated, 0);
    assert_eq!(second.already_current, 2);

    let bob_theme = store.get("bob", "pi.chrome", "theme").unwrap().unwrap();
    assert_eq!(bob_theme.schema_version, 1);
    assert_eq!(bob_theme.value, json!("light"));
}

#[test]
fn two_tab_optimistic_revision_conflict_and_layer_precedence() {
    let store = PreferencesStore::open_in_memory().expect("open store");
    let rec1 = store
        .set(PreferenceWrite {
            person_id: "alice",
            namespace: "pi.chrome",
            key: "density",
            schema_version: 2,
            value: json!("compact"),
            expected_revision: Some(0),
            now_ms: 100,
        })
        .expect("tab1 write");
    assert_eq!(rec1.revision, 1);

    let err = store
        .set(PreferenceWrite {
            person_id: "alice",
            namespace: "pi.chrome",
            key: "density",
            schema_version: 2,
            value: json!("comfortable"),
            expected_revision: Some(0),
            now_ms: 110,
        })
        .expect_err("stale revision must conflict");
    match err {
        PreferenceError::RevisionConflict {
            expected,
            current,
            record,
        } => {
            assert_eq!(expected, 0);
            assert_eq!(current, 1);
            assert_eq!(record.expect("latest record").value, json!("compact"));
        }
        other => panic!("unexpected error: {other}"),
    }

    let rec2 = store
        .set(PreferenceWrite {
            person_id: "alice",
            namespace: "pi.chrome",
            key: "density",
            schema_version: 2,
            value: json!("comfortable"),
            expected_revision: Some(1),
            now_ms: 120,
        })
        .expect("tab2 retry");
    assert_eq!(rec2.revision, 2);

    let mut personal = KeybindingsLayerMap::new();
    personal.insert(
        "pi.commands.quick-action".to_owned(),
        KeybindingChange {
            add: vec!["alt+j".to_owned()],
            remove: vec!["alt+p".to_owned()],
        },
    );
    store
        .set_personal_keybindings("alice", PersonRole::Owner, &personal, Some(0), 200)
        .expect("personal bindings");

    let jsonc = r#"{
        // JSONC override takes precedence over personal layer
        "pi.commands.quick-action": { "add": ["alt+h"], "remove": ["alt+j"] }
    }"#;
    store
        .set_keybindings_json_layer("alice", PersonRole::Owner, jsonc, Some(0), 210)
        .expect("jsonc layer");

    let catalog = default_command_catalog();
    let (resolved, _, _, _, _, _) = store.resolve_for_person("alice", &catalog).expect("resolve");
    let qa = resolved
        .bindings
        .iter()
        .find(|b| b.command_id == "pi.commands.quick-action")
        .expect("quick-action");
    assert_eq!(qa.chords, vec!["alt+h"]);
    assert_eq!(resolved.conflicts.len(), 1);
    assert_eq!(resolved.conflicts[0].chord, "alt+h");
    assert_eq!(resolved.conflicts[0].scope, CommandScope::Global);
    assert_eq!(resolved.conflicts[0].winner, "pi.commands.quick-action");

    let mut restricted = KeybindingsLayerMap::new();
    restricted.insert(
        "pi.admin.revoke-all".to_owned(),
        KeybindingChange {
            add: vec!["alt+shift+x".to_owned()],
            remove: vec![],
        },
    );
    assert!(matches!(
        store.set_personal_keybindings("bob", PersonRole::Member, &restricted, Some(0), 220),
        Err(PreferenceError::Forbidden(_))
    ));
    assert!(
        store
            .set_personal_keybindings("alice", PersonRole::Owner, &restricted, Some(1), 230)
            .is_ok()
    );

    store
        .reset_keybindings("alice", Some("pi.commands.quick-action"), 240)
        .expect("reset");
    let (after_reset, _, _, _, _, _) = store
        .resolve_for_person("alice", &catalog)
        .expect("resolve after reset");
    let qa_reset = after_reset
        .bindings
        .iter()
        .find(|b| b.command_id == "pi.commands.quick-action")
        .expect("quick-action");
    assert_eq!(qa_reset.chords, vec!["alt+p"]);
    assert!(after_reset.conflicts.is_empty());
}

#[tokio::test]
async fn http_preferences_and_commands_enforce_auth_isolation_and_conflicts() {
    let (_td, cfg) = make_pref_boot_config();
    let server = BootedServer::boot(cfg).await.expect("boot server");
    let port = server.port();
    let now = wall_now_ms();

    let (status, _) = pref_http(port, "GET", PREFERENCES_PATH, None, None).await;
    assert_eq!(status, 401);
    let (status, _) = pref_http(port, "GET", COMMANDS_BINDINGS_PATH, None, None).await;
    assert_eq!(status, 401);

    let (_, owner_token, _) = server.identity().mint_owner_link(now).expect("owner link");
    let alice = server
        .identity()
        .redeem_owner_link(&owner_token, "Alice", now)
        .expect("redeem alice");
    let invite = server
        .identity()
        .mint_invite(&alice.session, InviteScope::Member, 1, Some(60_000), now)
        .expect("mint invite");
    let bob = server
        .identity()
        .redeem_invite(&invite.token, Some("Bob"), "browser", now, None)
        .expect("redeem bob");

    let (st, put_resp) = pref_http(
        port,
        "PUT",
        PREFERENCES_PATH,
        Some(&alice.token),
        Some(
            &json!({ "namespace": "pi.chrome", "key": "theme", "value": { "mode": "dark" }, "expectedRevision": 0 })
                .to_string(),
        ),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(put_resp["record"]["revision"], 1);

    let (st, conflict) = pref_http(
        port,
        "PUT",
        PREFERENCES_PATH,
        Some(&alice.token),
        Some(
            &json!({ "namespace": "pi.chrome", "key": "theme", "value": { "mode": "light" }, "expectedRevision": 0 })
                .to_string(),
        ),
    )
    .await;
    assert_eq!(st, 409);
    assert_eq!(conflict["error"], "revision_conflict");
    assert_eq!(conflict["current"], 1);

    let (st, bind_resp) = pref_http(
        port,
        "PUT",
        COMMANDS_BINDINGS_PATH,
        Some(&alice.token),
        Some(
            &json!({
                "changes": { "pi.commands.quick-action": { "add": ["alt+j"], "remove": ["alt+p"] } },
                "expectedRevision": 0
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(bind_resp["personalRevision"], 1);

    let (st, _) = pref_http(
        port,
        "PUT",
        COMMANDS_BINDINGS_PATH,
        Some(&alice.token),
        Some(
            &json!({
                "changes": { "pi.commands.quick-action": { "add": ["mod+w"], "remove": [] } },
                "expectedRevision": 1
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(st, 400);

    let (st, bob_prefs) = pref_http(port, "GET", PREFERENCES_PATH, Some(&bob.token), None).await;
    assert_eq!(st, 200);
    assert_eq!(bob_prefs["preferences"].as_array().unwrap().len(), 0);

    let (st, bob_bindings) = pref_http(port, "GET", COMMANDS_BINDINGS_PATH, Some(&bob.token), None).await;
    assert_eq!(st, 200);
    let bob_qa = bob_bindings["resolved"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["commandId"] == "pi.commands.quick-action")
        .unwrap();
    assert_eq!(bob_qa["chords"], json!(["alt+p"]));

    let (st, _) = pref_http(
        port,
        "PUT",
        COMMANDS_KEYBINDINGS_JSON_PATH,
        Some(&bob.token),
        Some(
            &json!({ "raw": "{\"pi.admin.revoke-all\":{\"add\":[\"alt+shift+x\"],\"remove\":[]}}", "expectedRevision": 0 })
                .to_string(),
        ),
    )
    .await;
    assert_eq!(st, 403);

    let (st, mig) = pref_http(port, "POST", PREFERENCES_MIGRATE_PATH, Some(&alice.token), None).await;
    assert_eq!(st, 200);
    assert!(mig["report"]["alreadyCurrent"].as_u64().unwrap() >= 2);

    let (st, reset) = pref_http(
        port,
        "POST",
        COMMANDS_RESET_PATH,
        Some(&alice.token),
        Some(&json!({ "commandId": "pi.commands.quick-action" }).to_string()),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(reset["reset"], true);

    server
        .identity()
        .revoke_sign_in(&alice.session.sign_in_id, now, None)
        .expect("revoke");
    let (st, _) = pref_http(port, "GET", PREFERENCES_PATH, Some(&alice.token), None).await;
    assert_eq!(st, 401);

    server.shutdown().await;
}

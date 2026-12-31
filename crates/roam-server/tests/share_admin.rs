use roam_core::PluginId;
use roam_core::plugin::FacetError;
use roam_plugins::builtin_server_facets;
use roam_plugins::runtime::{InMemoryChordTx, ServerRuntimeHost};
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::identity::{PersonRole, wall_now_ms};
use roam_server::lease::PeerAuthPolicy;
use roam_server::things_admin::model::{AddObjectInput, SettingOverrideInput};
use roam_server::things_admin::{
    ELEVATION_GRANT_PATH, OBJECTS_ARCHIVE_PATH, OBJECTS_DETAIL_PATH, OBJECTS_MOVE_PATH, OBJECTS_PATH,
    OBJECTS_REORDER_PATH, OFFERS_TOGGLE_PATH, SHARE_GRANTS_PATH, SHARE_GROUPS_MEMBERS_PATH, SHARE_GROUPS_PATH,
    SHARE_INVITES_PATH, SHARE_OVERRIDE_PATH, SHARE_PRIVATE_PATH, SHARE_REQUESTS_PATH, SHARE_REVOKE_PATH,
    SHARE_STATE_PATH, SNAPSHOT_PATH,
};
use roam_server::{GrantTarget, IdentityStore, ShareRole, ThingsAdminError, ThingsAdminStore};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn share_tmp_base() -> PathBuf {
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

fn make_share_boot_config() -> (TempDir, ServerBootConfig) {
    let td = TempDir::new_in(share_tmp_base()).expect("tempdir");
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
        build: Some("test-pr38".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    (td, cfg)
}

async fn http_call(port: u16, method: &str, path: &str, bearer: Option<&str>, body: Option<&Value>) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let payload = body.map_or_default(|b| serde_json::to_vec(b).expect("encode json"));
    let mut raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    if !payload.is_empty() {
        raw.push_str("Content-Type: application/json\r\n");
    }
    if let Some(tok) = bearer {
        raw.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    raw.push_str("\r\n");
    stream.write_all(raw.as_bytes()).await.expect("write head");
    if !payload.is_empty() {
        stream.write_all(&payload).await.expect("write body");
    }
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8_lossy(&buf);
    let (head, body_str) = text.split_once("\r\n\r\n").expect("http split");
    let status: u16 = head
        .lines()
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("parse status");
    let json_val = serde_json::from_str(body_str).unwrap_or(Value::Null);
    (status, json_val)
}

async fn boot_test_server() -> (TempDir, BootedServer, String, String, String) {
    let (td, cfg) = make_share_boot_config();
    let server = BootedServer::boot(cfg).await.expect("boot server");
    let now = wall_now_ms();
    let owner = server.identity().ensure_owner("Owner", now).expect("owner");
    let owner_tok = server
        .identity()
        .issue_sign_in(&owner.person_id, "owner-browser", "browser", None, now)
        .expect("owner sign in")
        .token;
    let alice = server
        .identity()
        .create_person("Alice", PersonRole::Member, now)
        .expect("alice");
    let alice_tok = server
        .identity()
        .issue_sign_in(&alice.person_id, "alice-browser", "browser", None, now)
        .expect("alice sign in")
        .token;
    (td, server, owner_tok, alice_tok, alice.person_id)
}

#[test]
fn share_atomic_chrome_things_activation_unit_rejects_half_activation() {
    let all_facets: Vec<Arc<dyn roam_plugins::runtime::BuiltInServerRuntimeFacet>> =
        builtin_server_facets().into_iter().map(Arc::from).collect();
    let mut full_host = ServerRuntimeHost::new();
    let mut tx = InMemoryChordTx::new();
    full_host.activate(all_facets.clone(), &mut tx).unwrap();
    assert!(full_host.resolve("pi.chrome", "shell").is_ok());
    assert!(full_host.resolve("pi.things", "admin").is_ok());

    for omitted in ["pi.chrome", "pi.things"] {
        let omitted_id: PluginId = omitted.parse().unwrap();
        let subset: Vec<_> = all_facets
            .iter()
            .filter(|f| f.manifest().name != omitted_id)
            .cloned()
            .collect();
        let mut host = ServerRuntimeHost::new();
        let err = host.activate(subset, &mut tx).unwrap_err();
        assert!(
            matches!(err, FacetError::MissingPeer { .. }),
            "omitting {omitted} must fail atomic activation"
        );
    }
}

#[tokio::test]
async fn share_http_access_elevation_private_cutoff_revoke_and_p4_mirror() {
    let (_td, server, owner_tok, alice_tok, alice_id) = boot_test_server().await;
    let port = server.port();

    let (unauth, _) = http_call(port, "GET", SNAPSHOT_PATH, None, None).await;
    assert_eq!(unauth, 401);

    let (s, alice_snap) = http_call(port, "GET", SNAPSHOT_PATH, Some(&alice_tok), None).await;
    assert_eq!(s, 200);
    assert_eq!(alice_snap["objects"].as_array().unwrap().len(), 0);

    let (denied, denied_body) = http_call(
        port,
        "GET",
        &format!("{OBJECTS_DETAIL_PATH}?id=child-roadmap"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(denied, 403);
    assert!(!denied_body.to_string().contains("CONFIDENTIAL-ROADMAP-SECRET-42"));

    let (s, grp) = http_call(
        port,
        "POST",
        SHARE_GROUPS_PATH,
        Some(&owner_tok),
        Some(&json!({ "name": "Designers" })),
    )
    .await;
    assert_eq!(s, 200);
    let grp_id = grp["id"].as_str().unwrap().to_owned();

    let (dup, _) = http_call(
        port,
        "POST",
        SHARE_GROUPS_PATH,
        Some(&owner_tok),
        Some(&json!({ "name": "designers" })),
    )
    .await;
    assert_eq!(dup, 409);

    let (s, _) = http_call(
        port,
        "POST",
        SHARE_GROUPS_MEMBERS_PATH,
        Some(&owner_tok),
        Some(&json!({ "groupId": grp_id, "personId": alice_id, "add": true })),
    )
    .await;
    assert_eq!(s, 200);

    let (s, _) = http_call(
        port,
        "POST",
        SHARE_GRANTS_PATH,
        Some(&owner_tok),
        Some(&json!({ "objectId": "root-workspace", "targetKind": "group", "targetId": grp_id, "role": "viewer" })),
    )
    .await;
    assert_eq!(s, 200);

    let (s, child) = http_call(
        port,
        "GET",
        &format!("{OBJECTS_DETAIL_PATH}?id=child-roadmap"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(child["object"]["effectiveRole"], "viewer");
    assert_eq!(child["object"]["visibleActions"], json!(["read"]));
    assert_eq!(child["privateNote"], "CONFIDENTIAL-ROADMAP-SECRET-42");

    let (s, p4_share) = http_call(
        port,
        "GET",
        "/_ultron-roam/share/state?objectId=child-roadmap",
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(p4_share["effectiveRole"], "viewer");
    assert_eq!(p4_share["grants"], json!([]));

    let (no_elev, _) = http_call(
        port,
        "POST",
        SHARE_PRIVATE_PATH,
        Some(&owner_tok),
        Some(&json!({ "objectId": "child-roadmap", "isPrivate": true })),
    )
    .await;
    assert_eq!(no_elev, 403);

    let (s, _) = http_call(
        port,
        "POST",
        ELEVATION_GRANT_PATH,
        Some(&owner_tok),
        Some(&json!({ "ttlMs": 60000 })),
    )
    .await;
    assert_eq!(s, 200);

    let (s, _) = http_call(
        port,
        "POST",
        SHARE_PRIVATE_PATH,
        Some(&owner_tok),
        Some(&json!({ "objectId": "child-roadmap", "isPrivate": true })),
    )
    .await;
    assert_eq!(s, 200);

    let (cutoff, cutoff_body) = http_call(
        port,
        "GET",
        &format!("{OBJECTS_DETAIL_PATH}?id=child-roadmap"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(cutoff, 403);
    assert!(!cutoff_body.to_string().contains("CONFIDENTIAL-ROADMAP-SECRET-42"));

    let (s, eff) = http_call(
        port,
        "POST",
        SHARE_OVERRIDE_PATH,
        Some(&owner_tok),
        Some(
            &json!({ "objectId": "child-roadmap", "key": "theme", "value": "dark", "disabled": true, "locked": false }),
        ),
    )
    .await;
    assert_eq!(s, 200);
    let theme = eff["effectiveSettings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"] == "theme")
        .unwrap();
    assert_eq!(theme["overridden"], true);
    assert_eq!(theme["disabled"], true);

    let (s, _) = http_call(
        port,
        "POST",
        SHARE_REVOKE_PATH,
        Some(&owner_tok),
        Some(&json!({ "objectId": "root-workspace", "targetKind": "group", "targetId": grp_id })),
    )
    .await;
    assert_eq!(s, 200);

    let (revoked, _) = http_call(
        port,
        "GET",
        &format!("{SHARE_STATE_PATH}?objectId=root-workspace"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(revoked, 403);

    server.shutdown().await;
}

#[tokio::test]
async fn share_dialogs_duplicate_name_archive_confirm_offers_invites_and_requests() {
    let (_td, server, owner_tok, alice_tok, _alice_id) = boot_test_server().await;
    let port = server.port();

    let (s, created) = http_call(
        port,
        "POST",
        OBJECTS_PATH,
        Some(&owner_tok),
        Some(&json!({ "name": "Design System", "kind": "folder", "parentId": "root-workspace" })),
    )
    .await;
    assert_eq!(s, 200);
    let obj_id = created["object"]["id"].as_str().unwrap().to_owned();

    let (dup, _) = http_call(
        port,
        "POST",
        OBJECTS_PATH,
        Some(&owner_tok),
        Some(&json!({ "name": "design system", "kind": "folder", "parentId": "root-workspace" })),
    )
    .await;
    assert_eq!(dup, 409);

    let (cycle, _) = http_call(
        port,
        "POST",
        OBJECTS_MOVE_PATH,
        Some(&owner_tok),
        Some(&json!({ "id": "root-workspace", "newParentId": obj_id })),
    )
    .await;
    assert_eq!(cycle, 400);

    let (reord, _) = http_call(
        port,
        "POST",
        OBJECTS_REORDER_PATH,
        Some(&owner_tok),
        Some(&json!({ "parentId": "root-workspace", "orderedIds": [obj_id, "child-roadmap"] })),
    )
    .await;
    assert_eq!(reord, 200);

    let (unconf, _) = http_call(
        port,
        "POST",
        OBJECTS_ARCHIVE_PATH,
        Some(&owner_tok),
        Some(&json!({ "id": obj_id, "confirmed": false })),
    )
    .await;
    assert_eq!(unconf, 400);

    let (no_elev, _) = http_call(
        port,
        "POST",
        OBJECTS_ARCHIVE_PATH,
        Some(&owner_tok),
        Some(&json!({ "id": obj_id, "confirmed": true })),
    )
    .await;
    assert_eq!(no_elev, 403);

    let _ = http_call(
        port,
        "POST",
        ELEVATION_GRANT_PATH,
        Some(&owner_tok),
        Some(&json!({ "ttlMs": 60000 })),
    )
    .await;
    let (arch_ok, _) = http_call(
        port,
        "POST",
        OBJECTS_ARCHIVE_PATH,
        Some(&owner_tok),
        Some(&json!({ "id": obj_id, "confirmed": true })),
    )
    .await;
    assert_eq!(arch_ok, 200);

    let (opt_on, _) = http_call(
        port,
        "POST",
        OFFERS_TOGGLE_PATH,
        Some(&owner_tok),
        Some(&json!({ "id": "pi.canvas", "enabled": true })),
    )
    .await;
    assert_eq!(opt_on, 200);

    let (unavail, _) = http_call(
        port,
        "POST",
        OFFERS_TOGGLE_PATH,
        Some(&owner_tok),
        Some(&json!({ "id": "pi.unavailable-preview", "enabled": true })),
    )
    .await;
    assert_eq!(unavail, 400);

    let (atomic_block, _) = http_call(
        port,
        "POST",
        OFFERS_TOGGLE_PATH,
        Some(&owner_tok),
        Some(&json!({ "id": "pi.chrome", "enabled": false })),
    )
    .await;
    assert_eq!(atomic_block, 403);

    let (req_status, req_val) = http_call(
        port,
        "POST",
        SHARE_REQUESTS_PATH,
        Some(&alice_tok),
        Some(&json!({ "action": "request", "objectId": "root-workspace", "role": "editor", "note": "Need edit" })),
    )
    .await;
    assert_eq!(req_status, 200);
    let req_id = req_val["id"].as_str().unwrap().to_owned();

    let (app_status, _) = http_call(
        port,
        "POST",
        SHARE_REQUESTS_PATH,
        Some(&owner_tok),
        Some(&json!({ "action": "approve", "requestId": req_id })),
    )
    .await;
    assert_eq!(app_status, 200);

    let (inv_status, inv_val) = http_call(
        port,
        "POST",
        SHARE_INVITES_PATH,
        Some(&owner_tok),
        Some(&json!({ "objectId": "root-workspace", "role": "viewer" })),
    )
    .await;
    assert_eq!(inv_status, 200);
    assert!(inv_val["url"].as_str().unwrap().contains("/_ultron-roam/redeem#token="));

    server.shutdown().await;
}

#[test]
fn share_elevation_expiry_and_stale_dialog_commit_are_rejected() {
    let identity = IdentityStore::open_in_memory().unwrap();
    let owner = identity.ensure_owner("Owner", 1000).unwrap();
    let owner_sess = identity
        .issue_sign_in(&owner.person_id, "owner", "browser", None, 1000)
        .unwrap()
        .session;
    let store = ThingsAdminStore::new();

    store.grant_elevation(&owner_sess, Some(1000), 1000).unwrap();
    let expired_err = store
        .set_private(&owner_sess, "child-roadmap", true, None, 2500)
        .unwrap_err();
    assert!(matches!(expired_err, ThingsAdminError::ElevationRequired(_)));

    let open_ver = store.snapshot(&owner_sess, false, 2500).unwrap().access_version;
    store
        .grant_role(
            &owner_sess,
            "root-workspace",
            GrantTarget::Person { id: "alice".to_owned() },
            ShareRole::Viewer,
            Some(open_ver),
            2600,
        )
        .unwrap();
    let stale = store
        .add_object(
            &owner_sess,
            AddObjectInput {
                name: "Stale Item",
                kind: "document",
                parent_id: Some("root-workspace"),
                is_private: false,
                private_note: None,
                expected_access_version: Some(open_ver),
                now_ms: 2700,
            },
        )
        .unwrap_err();
    assert!(matches!(stale, ThingsAdminError::StaleDialogCommit { .. }));

    store.grant_elevation(&owner_sess, Some(5000), 3000).unwrap();
    store
        .set_setting_override(
            &owner_sess,
            SettingOverrideInput {
                object_id: "root-workspace",
                key: "compliance",
                value: "strict",
                disabled: false,
                locked: true,
                expected_access_version: None,
                now_ms: 3100,
            },
        )
        .unwrap();
    let locked_err = store
        .set_setting_override(
            &owner_sess,
            SettingOverrideInput {
                object_id: "child-roadmap",
                key: "compliance",
                value: "relaxed",
                disabled: false,
                locked: false,
                expected_access_version: None,
                now_ms: 9000,
            },
        )
        .unwrap_err();
    assert!(matches!(locked_err, ThingsAdminError::ElevationRequired(_)));
}

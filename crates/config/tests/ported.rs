//! Ported from `packages/coding-agent/test` (`settings-manager`,
//! `settings-manager-bug`, `trust-manager`, `auth-storage`).

use std::fs;
use std::path::PathBuf;

use config::auth::AuthStorage;
use config::settings::{Scope, SettingsManager};
use config::trust::ProjectTrustStore;
use ultron_json::{JsonMap, JsonValue};

use crate::common::TempDir;

fn dirs() -> (TempDir, PathBuf, PathBuf) {
    let dir = TempDir::new("ported");
    let agent = dir.path().join("agent");
    let project = dir.path().join("project");
    fs::create_dir_all(&agent).expect("agent");
    fs::create_dir_all(project.join(".pi")).expect("project");
    (dir, agent, project)
}

fn read_json(path: &std::path::Path) -> JsonValue {
    ultron_json::parse(&fs::read_to_string(path).expect("read")).expect("json")
}

#[test]
fn stale_worker_keeps_other_keys() {
    let (_tmp, agent, project) = dirs();
    let path = agent.join("settings.json");
    fs::write(&path, r#"{"autoreview":{"model":"p/m"}}"#).expect("seed");
    let mut picker = SettingsManager::create(&project, &agent, true);
    let mut stale = SettingsManager::create(&project, &agent, true);
    let accounts = ultron_json::parse(r#"["github.com/me"]"#).unwrap();
    picker.patch_global_object(
        "autoreview",
        &[("enabled", Some(true.into())), ("accounts", Some(accounts))],
    );
    stale.patch_global_object("autoreview", &[("ack", Some(false.into()))]);
    let expected = ultron_json::parse(
        r#"{"model":"p/m","enabled":true,"accounts":["github.com/me"],"ack":false}"#,
    )
    .unwrap();
    assert_eq!(read_json(&path).get("autoreview"), Some(&expected));
    picker.patch_global_object("autoreview", &[("accounts", None)]);
    let after = ultron_json::parse(r#"{"model":"p/m","enabled":true,"ack":false}"#).unwrap();
    assert_eq!(read_json(&path).get("autoreview"), Some(&after));
}

#[test]
fn invalid_file_keeps_prev_settings() {
    let (_tmp, agent, project) = dirs();
    let path = agent.join("settings.json");
    fs::write(&path, r#"{"theme":"dark"}"#).expect("seed");
    let mut manager = SettingsManager::create(&project, &agent, true);
    fs::write(&path, "{ invalid json").expect("corrupt");
    manager.reload();
    assert_eq!(manager.theme().as_deref(), Some("dark"));
    let errors = manager.drain_errors();
    assert_eq!(
        errors
            .iter()
            .map(|err| (err.scope, err.path.clone()))
            .collect::<Vec<_>>(),
        vec![(Scope::Global, path)]
    );
}

#[test]
fn external_project_changes_survive() {
    let (_tmp, agent, project) = dirs();
    let path = project.join(".pi").join("settings.json");
    fs::write(&path, r#"{"extensions":["./a"]}"#).expect("seed");
    let mut manager = SettingsManager::create(&project, &agent, true);
    fs::write(&path, r#"{"extensions":["./a"],"prompts":["./p"]}"#).expect("external");
    let pkgs = ultron_json::parse(r#"["npm:x"]"#).unwrap();
    manager.set_project("packages", Some(pkgs)).expect("trusted");
    let expected =
        ultron_json::parse(r#"{"extensions":["./a"],"prompts":["./p"],"packages":["npm:x"]}"#)
            .unwrap();
    assert_eq!(read_json(&path), expected);
}

#[test]
fn untrusted_project_refuses_writes() {
    let (_tmp, agent, project) = dirs();
    fs::write(project.join(".pi/settings.json"), r#"{"theme":"project"}"#).expect("seed");
    let mut manager = SettingsManager::create(&project, &agent, false);
    assert_eq!(manager.project_settings(), &JsonMap::new());
    assert_eq!(
        manager.set_project("theme", Some("x".into())),
        Err("Project is not trusted; refusing to write project settings".to_string())
    );
    manager.set_project_trusted(true);
    assert_eq!(manager.theme().as_deref(), Some("project"));
}

#[test]
fn trust_decisions_inherit_parents() {
    let tmp = TempDir::new("trust-inherit");
    let store = ProjectTrustStore::new(&tmp.path().join("agent"));
    let parent = tmp.path().join("trusted-parent");
    let child = parent.join("project");
    fs::create_dir_all(&child).expect("mkdir");
    assert_eq!(store.get(&child), Ok(None));
    store.set(&parent, Some(true)).expect("set");
    assert_eq!(store.get(&child), Ok(Some(true)));
    store.set(&child, Some(false)).expect("set");
    assert_eq!(store.get(&child), Ok(Some(false)));
    store.set(&child, None).expect("set");
    assert_eq!(store.get(&child), Ok(Some(true)));
}

#[test]
fn auth_modify_preserves_external_edits() {
    let tmp = TempDir::new("auth-ext");
    let path = tmp.path().join("auth.json");
    let mut storage = AuthStorage::create(&path);
    fs::write(&path, r#"{"external":{"type":"api_key","key":"ext"}}"#).expect("external");
    let credential = ultron_json::parse(r#"{"type":"api_key","key":"stored"}"#).unwrap();
    assert_eq!(
        storage.modify("anthropic", |_| Some(credential.clone())),
        Ok(Some(credential.clone()))
    );
    let expected = ultron_json::parse(
        r#"{"external":{"type":"api_key","key":"ext"},"anthropic":{"type":"api_key","key":"stored"}}"#,
    )
    .unwrap();
    assert_eq!(read_json(&path), expected);
    fs::write(&path, "{ malformed").expect("corrupt");
    let next = ultron_json::parse(r#"{"type":"api_key","key":"new"}"#).unwrap();
    assert!(storage.modify("anthropic", |_| Some(next)).is_err());
    assert_eq!(fs::read_to_string(&path).expect("read"), "{ malformed");
}

#[test]
fn settings_lock_blocks_and_recovers() {
    let (_tmp, agent, project) = dirs();
    let path = agent.join("settings.json");
    fs::write(&path, r#"{"theme":"dark"}"#).expect("seed");
    let lock = agent.join("settings.json.lock");
    let mut manager = SettingsManager::create(&project, &agent, true);
    fs::create_dir(&lock).expect("held lock");
    manager.set_global("theme", Some("light".into()));
    assert_eq!(manager.drain_errors().len(), 1);
    assert_eq!(read_json(&path), ultron_json::parse(r#"{"theme":"dark"}"#).unwrap());

    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    fs::File::open(&lock)
        .expect("open lock")
        .set_modified(old)
        .expect("age lock");

    manager.set_global("theme", Some("light".into()));
    assert_eq!(manager.drain_errors(), vec![]);
    assert_eq!(read_json(&path), ultron_json::parse(r#"{"theme":"light"}"#).unwrap());
    assert!(!lock.exists());
}

#[test]
fn settings_write_reads_under_lock() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, agent, project) = dirs();
    let path = agent.join("settings.json");
    fs::write(&path, r#"{"theme":"dark"}"#).expect("seed");
    let mut manager = SettingsManager::create(&project, &agent, true);
    fs::create_dir(agent.join("settings.json.lock")).expect("held lock");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("unreadable");
    manager.set_global("theme", Some("light".into()));
    let errors = manager.drain_errors();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("readable");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].message, "Lock file is already being held");
    assert_eq!(read_json(&path), ultron_json::parse(r#"{"theme":"dark"}"#).unwrap());
}

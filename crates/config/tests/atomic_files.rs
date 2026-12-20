//! Config and credential files are replaced atomically, never truncated in
//! place, and an unreadable trust store fails closed in a worker.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

use ultron_json::JsonValue;

use crate::common::TempDir;

fn assert_replaced(path: &Path, write: impl FnOnce()) {
    let dir = path.parent().unwrap();
    let old = dir.join("old-inode");
    fs::hard_link(path, &old).unwrap();
    let before = fs::read_to_string(&old).unwrap();
    write();
    assert_eq!(
        fs::read_to_string(&old).unwrap(),
        before,
        "{} was rewritten in place",
        path.display()
    );
    assert_ne!(fs::metadata(path).unwrap().ino(), fs::metadata(&old).unwrap().ino());
    fs::remove_file(&old).unwrap();
    let leftovers: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
}

use config::paths::{AgentPaths, create_private_if_missing, write_private};

fn file_mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn seed_file(dir: &TempDir, name: &str, content: &str) -> std::path::PathBuf {
    let path = dir.path().join(name);
    fs::write(&path, content).unwrap();
    path
}

#[test]
fn write_private_replaces_with_0600() {
    let dir = TempDir::new("write-priv");
    let path = seed_file(&dir, "auth.json", r#"{"a":1}"#);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

    assert_replaced(&path, || write_private(&path, r#"{"b":2}"#).expect("atomic write"));

    let written = fs::read_to_string(&path).unwrap();
    assert_eq!((written.as_str(), file_mode(&path)), (r#"{"b":2}"#, 0o600));
}

#[test]
fn write_private_follows_symlink() {
    let dir = TempDir::new("write-sym");
    let real = seed_file(&dir, "real.json", "{}");
    let link = dir.path().join("auth.json");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    write_private(&link, r#"{"x":true}"#).unwrap();
    assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(&real).unwrap(), r#"{"x":true}"#);
}

#[test]
fn failed_write_private_keeps_old_file() {
    let dir = TempDir::new("write-fail");
    let path = seed_file(&dir, "settings.json", r#"{"keep":1}"#);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
    let result = write_private(&path, r#"{"new":2}"#);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"keep":1}"#);
}

#[test]
fn create_private_never_replaces_file() {
    let dir = TempDir::new("create-priv");
    let path = dir.path().join("mcp-auth.json");

    create_private_if_missing(&path, "{}").unwrap();
    let initial = (fs::read_to_string(&path).unwrap(), file_mode(&path));
    assert_eq!(initial, ("{}".into(), 0o600));

    let existing = r#"{"server":{}}"#;
    fs::write(&path, existing).unwrap();
    create_private_if_missing(&path, "{}").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), existing);
}

#[test]
fn auth_trust_settings_replace_files() {
    let dir = TempDir::new("replace-all");
    let agent = dir.path().join("agent");
    let project = dir.path().join("project");
    fs::create_dir_all(&agent).unwrap();
    fs::create_dir_all(&project).unwrap();
    let paths = AgentPaths::new(agent.clone());

    let auth_path = paths.auth();
    fs::write(&auth_path, r#"{"other":{"type":"api_key","key":"k"}}"#).unwrap();
    let mut auth = config::auth::AuthStorage::create(&auth_path);
    let cred = ultron_json::parse(r#"{"type":"api_key","key":"x"}"#).unwrap();
    assert_replaced(&auth_path, || {
        auth.modify("p", |_| Some(cred.clone())).unwrap();
    });

    let trust_path = paths.trust();
    fs::write(&trust_path, "{}\n").unwrap();
    let store = config::trust::ProjectTrustStore::new(&agent);
    assert_replaced(&trust_path, || store.set(&project, Some(true)).unwrap());
    assert_eq!(store.get(&project).unwrap(), Some(true));

    let settings_path = paths.settings();
    fs::write(&settings_path, "{}").unwrap();
    let mut settings = config::settings::SettingsManager::create(&project, &agent, false);
    assert_replaced(&settings_path, || {
        settings.set_global("theme", Some(JsonValue::from("dark")));
    });
    assert!(settings.drain_errors().is_empty());
}

fn distrusted_project(root: &Path) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let cwd = root.join("work");
    let agent = root.join("agent");
    let home = root.join("home");
    fs::create_dir_all(cwd.join(".pi")).unwrap();
    fs::write(cwd.join(".pi/settings.json"), "{}").unwrap();
    fs::create_dir_all(&agent).unwrap();
    fs::create_dir_all(&home).unwrap();
    config::trust::ProjectTrustStore::new(&agent)
        .set(&cwd, Some(false))
        .unwrap();
    assert!(!config::trust::worker_project_trusted(&cwd, &agent, &home));
    (cwd, agent, home)
}

#[test]
fn worker_trust_fails_closed_on_torn() {
    let dir = TempDir::new("trust-torn");
    let (cwd, agent, home) = distrusted_project(dir.path());
    let trust = config::paths::AgentPaths::new(agent.clone()).trust();
    let text = fs::read_to_string(&trust).unwrap();
    fs::write(&trust, &text[..text.len() / 2]).unwrap();
    assert!(!config::trust::worker_project_trusted(&cwd, &agent, &home));
}

#[test]
fn worker_trust_fails_closed_on_lock() {
    let dir = TempDir::new("trust-lock");
    let (cwd, agent, home) = distrusted_project(dir.path());
    let trust = config::paths::AgentPaths::new(agent.clone()).trust();
    let mut lock = trust.into_os_string();
    lock.push(".lock");
    fs::create_dir(&lock).unwrap();
    assert!(!config::trust::worker_project_trusted(&cwd, &agent, &home));
}

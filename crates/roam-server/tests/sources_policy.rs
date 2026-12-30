use flate2::Compression;
use flate2::write::GzEncoder;
use roam_core::source::{
    CandidatePlugin, DevicePluginPolicy, PluginDiscoveryEntry, SelectionVerdict, SourceKey, SourceKind, SourceState,
    SwitchRefusal, check_npm_lock_mismatch, evaluate_selection, redact_auth_in_url,
};
use roam_server::sources::{SourceManager, SourceManagerError};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, RwLock};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn write_plugin_dir(dir: &Path, name: &str, version: &str, api_version: u32, requires: &[&str]) {
    fs::create_dir_all(dir).expect("create plugin dir");
    let manifest = json!({
        "apiVersion": api_version,
        "name": name,
        "version": version,
        "title": name,
        "description": "test plugin",
        "requires": requires,
    });
    fs::write(dir.join("plugin.json"), manifest.to_string()).expect("write manifest");
    fs::write(
        dir.join("plugin.mjs"),
        "export function register(api) { return api; }\n",
    )
    .expect("write entry");
    fs::write(
        dir.join("package.json"),
        json!({
            "name": name,
            "version": version,
            "scripts": { "postinstall": "exit 99" }
        })
        .to_string(),
    )
    .expect("write package.json");
}

fn build_ustar_tgz(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (name, data) in files {
        let mut header = [0u8; 512];
        let name_bytes = name.as_bytes();
        header[..name_bytes.len()].copy_from_slice(name_bytes);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_oct = format!("{:011o}\0", data.len());
        header[124..136].copy_from_slice(size_oct.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
        let chk = format!("{sum:06o}\0 ");
        header[148..156].copy_from_slice(chk.as_bytes());

        tar.extend_from_slice(&header);
        tar.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            tar.extend(std::iter::repeat_n(0u8, 512 - rem));
        }
    }
    tar.extend(std::iter::repeat_n(0u8, 1024));

    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&tar).expect("gzip write");
    enc.finish().expect("gzip finish")
}

struct RegistryState {
    latest: String,
    tarballs: BTreeMap<String, Vec<u8>>,
    fail_downloads: bool,
}

async fn spawn_local_npm_registry(state: Arc<RwLock<RegistryState>>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind local registry");
    let addr = listener.local_addr().expect("local addr");
    let base = format!("http://{addr}");
    let base_clone = base.clone();

    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let st = Arc::clone(&state);
            let reg_url = base_clone.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");

                let (status, content_type, body) = {
                    let guard = st.read().expect("read registry");
                    if guard.fail_downloads {
                        ("503 Service Unavailable", "text/plain", b"registry down".to_vec())
                    } else if let Some(ver) = path.strip_prefix("/tarballs/").and_then(|s| s.strip_suffix(".tgz")) {
                        match guard.tarballs.get(ver) {
                            Some(bytes) => ("200 OK", "application/octet-stream", bytes.clone()),
                            None => ("404 Not Found", "text/plain", b"missing tarball".to_vec()),
                        }
                    } else {
                        let mut versions = serde_json::Map::new();
                        for ver in guard.tarballs.keys() {
                            versions.insert(
                                ver.clone(),
                                json!({
                                    "version": ver,
                                    "dist": { "tarball": format!("{reg_url}/tarballs/{ver}.tgz") }
                                }),
                            );
                        }
                        let meta = json!({
                            "name": "acme-roam-plugin",
                            "dist-tags": { "latest": guard.latest },
                            "versions": versions,
                        });
                        ("200 OK", "application/json", meta.to_string().into_bytes())
                    }
                };

                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            });
        }
    });

    (base, handle)
}

#[tokio::test]
async fn folder_multi_plugin_preview_purity_and_remove_preserves_checkout() {
    let tmp = make_temp_dir();
    let data_dir = tmp.path().join("data");
    let repo_dir = tmp.path().join("user-multi-plugin");
    write_plugin_dir(&repo_dir.join("plugins/alpha"), "acme.alpha", "1.0.0", 1, &[]);
    write_plugin_dir(&repo_dir.join("plugins/beta"), "acme.beta", "1.0.0", 1, &["acme.alpha"]);

    let mgr = SourceManager::new(&data_dir, DevicePluginPolicy::default_with_base());
    let spec = repo_dir.to_string_lossy().into_owned();

    // Preview must be 100% pure: no ledger.json, no copies/.
    let preview = mgr.preview_install(&spec, tmp.path()).await.expect("preview");
    assert!(preview.ok);
    assert_eq!(preview.plugins.len(), 2);
    assert!(
        !mgr.store().ledger_path().exists(),
        "preview must not create ledger.json"
    );
    assert!(
        !mgr.store().copies_dir().exists(),
        "preview must not commit immutable copies"
    );

    let installed = mgr.install(&spec, tmp.path()).await.expect("install");
    assert!(installed.ok);
    assert_eq!(installed.selection.active_order, vec!["acme.alpha", "acme.beta"]);
    assert!(
        installed
            .record
            .active_copy_path
            .as_ref()
            .expect("active copy")
            .is_dir()
    );

    // Remove must NEVER delete the user's original folder checkout.
    let removed = mgr.remove(&spec, tmp.path()).await.expect("remove");
    assert!(removed.preserved_user_checkout);
    assert!(repo_dir.join("plugins/alpha/plugin.json").is_file());
    assert!(mgr.list_sources_offline().expect("sources").sources.is_empty());
}

#[tokio::test]
async fn local_npm_registry_ignore_scripts_update_and_stale_copy_preservation() {
    let tmp = make_temp_dir();
    let data_dir = tmp.path().join("data");

    let tgz_v1 = build_ustar_tgz(&[
        (
            "package/plugin.json",
            br#"{"apiVersion":1,"name":"acme.npm-widget","version":"1.0.0","title":"V1"}"#,
        ),
        (
            "package/package.json",
            br#"{"name":"acme-roam-plugin","version":"1.0.0","scripts":{"postinstall":"exit 1"}}"#,
        ),
        ("package/plugin.mjs", b"export function register(api) { return api; }\n"),
    ]);
    let tgz_v2 = build_ustar_tgz(&[
        (
            "package/plugin.json",
            br#"{"apiVersion":1,"name":"acme.npm-widget","version":"1.1.0","title":"V2"}"#,
        ),
        (
            "package/package.json",
            br#"{"name":"acme-roam-plugin","version":"1.1.0"}"#,
        ),
        ("package/plugin.mjs", b"export function register(api) { return api; }\n"),
    ]);

    let mut tarballs = BTreeMap::new();
    tarballs.insert("1.0.0".to_owned(), tgz_v1);
    let reg_state = Arc::new(RwLock::new(RegistryState {
        latest: "1.0.0".to_owned(),
        tarballs,
        fail_downloads: false,
    }));
    let (reg_url, server_handle) = spawn_local_npm_registry(Arc::clone(&reg_state)).await;

    let mgr = SourceManager::new(&data_dir, DevicePluginPolicy::default_with_base())
        .with_default_registry(Some(reg_url.clone()));
    let installed = mgr
        .install("npm:acme-roam-plugin", tmp.path())
        .await
        .expect("install v1");
    assert!(installed.scripts_ignored && installed.record.resolved_version.as_deref() == Some("1.0.0"));
    let v1_copy = installed.record.last_valid_copy_path.clone().expect("v1 valid copy");

    // Advance registry to 1.1.0 and verify check_updates detects it without applying.
    {
        let mut g = reg_state.write().expect("write reg");
        g.latest = "1.1.0".to_owned();
        g.tarballs.insert("1.1.0".to_owned(), tgz_v2);
    }
    let checks = mgr.check_updates(None, tmp.path()).await.expect("check updates");
    assert_eq!(checks.len(), 1);
    assert!(checks[0].update_available);
    assert_eq!(checks[0].latest_version.as_deref(), Some("1.1.0"));

    // Simulate failed download during update -> last_valid_copy_path MUST be preserved!
    reg_state.write().expect("write reg").fail_downloads = true;
    let failed_update = mgr.update(None, tmp.path()).await.expect("update returns report");
    assert!(!failed_update.ok);
    assert_eq!(failed_update.failed.len(), 1);
    assert!(failed_update.failed[0].last_valid_preserved);

    let sources = mgr.list_sources_offline().expect("sources");
    assert_eq!(sources.sources[0].last_valid_copy_path.as_ref(), Some(&v1_copy));
    assert!(matches!(sources.sources[0].state, SourceState::Failed { .. }));

    // Recover registry and retry -> updates cleanly to 1.1.0.
    reg_state.write().expect("write reg").fail_downloads = false;
    let retried = mgr.retry("npm:acme-roam-plugin", tmp.path()).await.expect("retry");
    assert_eq!(retried.record.resolved_version.as_deref(), Some("1.1.0"));
    assert!(matches!(retried.record.state, SourceState::Active));

    server_handle.abort();
}

#[tokio::test]
async fn git_fixture_pinned_ref_auth_redaction_and_path_escape_refusal() {
    let tmp = make_temp_dir();
    let data_dir = tmp.path().join("data");
    let git_repo = tmp.path().join("git-plugin");
    write_plugin_dir(&git_repo, "acme.git-plugin", "0.2.0", 1, &[]);

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(&git_repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "initial"]);

    let rev = String::from_utf8(
        Command::new("git")
            .current_dir(&git_repo)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("rev-parse")
            .stdout,
    )
    .expect("utf8")
    .trim()
    .to_owned();

    let mgr = SourceManager::new(&data_dir, DevicePluginPolicy::default_with_base());
    let spec = format!("git:file://{}#{rev}", git_repo.display());
    let installed = mgr.install(&spec, tmp.path()).await.expect("git install");
    assert_eq!(installed.record.resolved_version.as_deref(), Some(rev.as_str()));

    // Auth redaction in URLs and keys.
    let secret_url = "https://alice:hunter2@git.example.com/org/repo.git?token=ghp_supersecret#main";
    let redacted = redact_auth_in_url(secret_url);
    assert!(!redacted.contains("hunter2"));
    assert!(!redacted.contains("ghp_supersecret"));
    assert!(redacted.contains("[REDACTED]@git.example.com"));
    assert!(redacted.contains("token=[REDACTED]"));

    // Symlink path escape in folder source must be refused.
    let outside_secret = tmp.path().join("outside-secret.txt");
    fs::write(&outside_secret, "secret").expect("write outside");
    let escape_dir = tmp.path().join("escape-plugin");
    write_plugin_dir(&escape_dir, "acme.escape", "1.0.0", 1, &[]);
    std::os::unix::fs::symlink(&outside_secret, escape_dir.join("leak.txt")).expect("symlink");

    let err = mgr
        .install(&escape_dir.to_string_lossy(), tmp.path())
        .await
        .expect_err("path escape must fail");
    assert_eq!(err.code(), "path_escape");

    // Tarball path escape (`../evil.txt`) must also be refused.
    let evil_tgz = build_ustar_tgz(&[("package/../evil.txt", b"boom")]);
    let evil_tgz_path = tmp.path().join("evil.tgz");
    fs::write(&evil_tgz_path, evil_tgz).expect("write evil tgz");
    let tgz_err = mgr
        .install(&format!("npm:{}", evil_tgz_path.display()), tmp.path())
        .await
        .expect_err("tarball path escape must fail");
    assert_eq!(tgz_err.code(), "path_escape");
}

#[tokio::test]
async fn selection_verdicts_device_policy_switches_concurrency_and_npm_lock() {
    let mut policy = DevicePluginPolicy::default_with_base();
    policy.allow_sources = vec!["npm:@acme/*".to_owned(), "folder:*".to_owned()];
    policy.denied_plugins.insert("acme.denied".to_owned());
    policy.always_on.insert("acme.core".to_owned());

    let mk = |src: &str, order: u64, name: &str, api: u32, reqs: &[&str]| CandidatePlugin {
        source_key: SourceKey::from_raw(src),
        source_kind: SourceKind::Folder {
            path: std::path::PathBuf::from(src),
        },
        source_order: order,
        builtin: false,
        entry: PluginDiscoveryEntry {
            name: name.to_owned(),
            version: "1.0.0".to_owned(),
            api_version: api,
            title: name.to_owned(),
            description: String::new(),
            relative_path: String::new(),
            requires: reqs.iter().map(|s| (*s).to_owned()).collect(),
            optional_requires: Vec::new(),
            always_on: false,
            base_required: false,
            default_enabled: true,
            permissions: Vec::new(),
        },
        pre_error: None,
    };

    let candidates = vec![
        mk("folder:/s1", 1, "acme.core", 1, &[]),
        mk("folder:/s1", 1, "acme.core", 1, &[]),              // DuplicateName
        mk("folder:/s2", 2, "acme.core", 1, &[]),              // Shadowed
        mk("folder:/s1", 1, "pi.hijack", 1, &[]),              // ReservedName
        mk("folder:/s1", 1, "acme.old", 99, &[]),              // IncompatibleApi
        mk("folder:/s1", 1, "acme.denied", 1, &[]),            // PolicyRefused
        mk("folder:/s1", 1, "acme.orphan", 1, &["no.dep"]),    // MissingDependency
        mk("folder:/s1", 1, "acme.cyc-a", 1, &["acme.cyc-b"]), // Cycle
        mk("folder:/s1", 1, "acme.cyc-b", 1, &["acme.cyc-a"]), // Cycle
    ];

    let report = evaluate_selection(&candidates, &policy, &BTreeMap::new(), 1);
    assert_eq!(report.active_order, vec!["acme.core"]);
    assert!(
        report
            .plugins
            .iter()
            .any(|p| matches!(p.verdict, SelectionVerdict::DuplicateName))
    );
    assert!(
        report
            .plugins
            .iter()
            .any(|p| matches!(p.verdict, SelectionVerdict::Shadowed { .. }))
    );
    assert!(
        report
            .plugins
            .iter()
            .any(|p| matches!(p.verdict, SelectionVerdict::ReservedName))
    );
    assert!(
        report
            .plugins
            .iter()
            .any(|p| matches!(p.verdict, SelectionVerdict::IncompatibleApi { .. }))
    );
    assert!(
        report
            .plugins
            .iter()
            .any(|p| matches!(p.verdict, SelectionVerdict::PolicyRefused { .. }))
    );
    assert!(
        report
            .plugins
            .iter()
            .any(|p| matches!(p.verdict, SelectionVerdict::MissingDependency { .. }))
    );
    assert!(
        report
            .plugins
            .iter()
            .any(|p| matches!(p.verdict, SelectionVerdict::Cycle { .. }))
    );

    // Switch enforcement: cannot disable always_on, cannot `--only` another plugin if always_on exists.
    let mut known = BTreeMap::new();
    known.insert("acme.core".to_owned(), candidates[0].entry.clone());
    known.insert("acme.extra".to_owned(), mk("folder:/s3", 3, "acme.extra", 1, &[]).entry);

    let err_off = policy
        .apply_switch(&known, &BTreeMap::new(), "acme.core", false, false)
        .expect_err("cannot disable always_on");
    assert!(matches!(err_off, SwitchRefusal::RequiredPluginCannotBeDisabled { .. }));

    let err_only = policy
        .apply_switch(&known, &BTreeMap::new(), "acme.extra", true, true)
        .expect_err("--only must refuse when required plugin exists");
    assert!(matches!(err_only, SwitchRefusal::OnlyWouldDisableRequired { .. }));

    // Device policy refusal on SourceManager::install when folder sources are forbidden.
    let tmp = make_temp_dir();
    let p_dir = tmp.path().join("p1");
    write_plugin_dir(&p_dir, "acme.one", "1.0.0", 1, &[]);
    let mut strict = DevicePluginPolicy::default_with_base();
    strict.allow_folder_sources = false;
    let strict_mgr = SourceManager::new(&tmp.path().join("strict"), strict);
    let err = strict_mgr
        .install(&p_dir.to_string_lossy(), tmp.path())
        .await
        .expect_err("folder forbidden");
    assert!(matches!(err, SourceManagerError::PolicyRefused(_)));

    // Concurrent updates on same SourceKey serialize cleanly without corrupting ledger.
    let conc_mgr = SourceManager::new(&tmp.path().join("conc"), DevicePluginPolicy::default_with_base());
    let spec = p_dir.to_string_lossy().into_owned();
    let (r1, r2, r3) = tokio::join!(
        conc_mgr.install(&spec, tmp.path()),
        conc_mgr.install(&spec, tmp.path()),
        conc_mgr.install(&spec, tmp.path()),
    );
    assert!(r1.is_ok() && r2.is_ok() && r3.is_ok());
    assert_eq!(conc_mgr.list_sources_offline().expect("list").sources.len(), 1);

    let lock_dir = tmp.path().join("npm-lock-test");
    fs::create_dir_all(lock_dir.join("node_modules")).expect("mkdir");
    fs::write(
        lock_dir.join("package-lock.json"),
        json!({
            "lockfileVersion": 3,
            "packages": {
                "": {},
                "node_modules/chalk": { "version": "5.3.0" }
            }
        })
        .to_string(),
    )
    .expect("write lock");
    let missing = check_npm_lock_mismatch(&lock_dir);
    assert!(!missing.ok);
    fs::write(
        lock_dir.join("node_modules/.package-lock.json"),
        json!({
            "lockfileVersion": 3,
            "packages": {
                "node_modules/chalk": { "version": "5.2.0" }
            }
        })
        .to_string(),
    )
    .expect("write installed lock");
    let mismatch = check_npm_lock_mismatch(&lock_dir);
    assert!(!mismatch.ok);
    assert!(mismatch.problems[0].contains("chalk"));
    fs::write(
        lock_dir.join("node_modules/.package-lock.json"),
        json!({
            "lockfileVersion": 3,
            "packages": {
                "node_modules/chalk": { "version": "5.3.0" }
            }
        })
        .to_string(),
    )
    .expect("write matching lock");
    assert!(check_npm_lock_mismatch(&lock_dir).ok);

    // Silence unused import warning for BTreeSet if not directly referenced.
    let _set: BTreeSet<String> = BTreeSet::new();
}

fn make_temp_dir() -> TempDir {
    let base = std::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| std::path::PathBuf::from("/var/tmp"), std::path::PathBuf::from);
    TempDir::new_in(base).expect("tempdir")
}

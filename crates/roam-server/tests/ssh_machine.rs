use roam_core::access::Audience;
use roam_core::id::{MachineId, SecretId};
use roam_core::machine::ProtectedPaths;
use roam_core::ports::machine::{Machine, MachineAccess, MachineConnector, MachineStatus};
use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, ReactorConfig};
use roam_server::SignInLinks;
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::http::router::HttpRouter;
use roam_server::identity::{IdentityStore, wall_now_ms};
use roam_server::lease::PeerAuthPolicy;
use roam_server::machine::protocol::{LeaseGrant, MachineLeaseId, MachineRequest, MachineResponse};
use roam_server::machine::ssh::{
    BootstrapStage, DisposableSshTransport, SSH_ALIASES_PATH, SSH_APPROVE_PATH, SSH_CONNECT_PATH, SSH_DISCONNECT_PATH,
    SSH_HOSTS_PATH, SSH_PROBE_PATH, SSH_RECONNECT_PATH, SSH_STAT_PATH, SshError, SshHost, SshHostState, SshKeyRef,
    SshMachineManager, build_ssh_command_args, parse_ssh_config_aliases, register_ssh_routes, validate_jump_host,
};
use roam_server::origin::policy::{HostPolicy, SharedHostPolicy};
use roam_server::prompt_sources::types::{PromptSwitches, TrustLabel};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn agent_work_grant(id: &str) -> LeaseGrant {
    LeaseGrant {
        lease_id: MachineLeaseId(id.to_owned()),
        audience: Audience::Agents,
        ticks: vec!["work".to_owned()],
    }
}

fn agent_no_work_grant(id: &str) -> LeaseGrant {
    LeaseGrant {
        lease_id: MachineLeaseId(id.to_owned()),
        audience: Audience::Agents,
        ticks: vec!["read".to_owned()],
    }
}

fn people_read_grant(id: &str) -> LeaseGrant {
    LeaseGrant {
        lease_id: MachineLeaseId(id.to_owned()),
        audience: Audience::People,
        ticks: vec!["read".to_owned()],
    }
}

struct DisposableFixture {
    _temp: TempDir,
    remote_root: std::path::PathBuf,
    remote_home: std::path::PathBuf,
    protected_data: std::path::PathBuf,
    transport: Arc<DisposableSshTransport>,
}

fn make_disposable_fixture(fingerprint: &str) -> DisposableFixture {
    let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let remote_root = temp.path().join("remote-workspace");
    let remote_home = temp.path().join("remote-home");
    let protected_data = remote_root.join(".roam-data");
    let protected_state = remote_root.join(".roam-state");
    fs::create_dir_all(&remote_root).expect("remote_root");
    fs::create_dir_all(&remote_home).expect("remote_home");
    fs::create_dir_all(&protected_data).expect("protected_data");
    fs::create_dir_all(&protected_state).expect("protected_state");
    fs::write(protected_data.join("vault.db"), "top-secret").expect("secret file");
    let protected = ProtectedPaths::new(protected_data.clone(), protected_state);
    let transport = Arc::new(DisposableSshTransport::new(
        remote_root.clone(),
        remote_home.clone(),
        protected,
        fingerprint,
    ));
    DisposableFixture {
        _temp: temp,
        remote_root,
        remote_home,
        protected_data,
        transport,
    }
}

fn sample_host(id: &str, user: &str, host: &str, port: u16) -> SshHost {
    SshHost::new(MachineId::try_from(id).expect("machine id"), user, host, port)
}

fn register_and_approve(
    mgr: &SshMachineManager,
    host: SshHost,
    transport: Arc<DisposableSshTransport>,
    fingerprint: &str,
    ts: u64,
) -> MachineId {
    let id = host.id.clone();
    mgr.register_host(host, transport).expect("register");
    mgr.approve_host_key(&id, fingerprint, "owner-1", ts).expect("approve");
    id
}

#[test]
fn ssh_config_aliases_and_jump_host_parsing() {
    let cfg = r"
# Owner SSH config
Host *
    User default-user
    Port 2222

Host build-box prod-eu # inline comment
    HostName 10.20.30.40
    User deploy
    Port 2200
    IdentityFile ~/.ssh/id_ed25519
    ProxyJump bastion.internal,jump2.internal

Host *.wild !negated -bad
    HostName ignored.example

Host minimal-box
    HostName 192.168.1.9
";
    let aliases = parse_ssh_config_aliases(cfg);
    let names: Vec<&str> = aliases.iter().map(|a| a.alias.as_str()).collect();
    assert_eq!(names, vec!["build-box", "prod-eu", "minimal-box"]);
    assert_eq!(aliases[0].host_name.as_deref(), Some("10.20.30.40"));
    assert_eq!(aliases[0].user.as_deref(), Some("deploy"));
    assert_eq!(aliases[0].port, Some(2200));
    assert_eq!(
        aliases[0].proxy_jump.as_deref(),
        Some("bastion.internal,jump2.internal")
    );
    assert_eq!(aliases[2].user.as_deref(), Some("default-user"));
    assert_eq!(aliases[2].port, Some(2222));

    let hops = validate_jump_host("bastion.internal, jump2.internal").expect("valid jump");
    assert_eq!(hops, vec!["bastion.internal", "jump2.internal"]);
    assert!(validate_jump_host("-oProxyCommand=evil").is_err());
    assert!(validate_jump_host("bastion;rm -rf /").is_err());
    assert!(validate_jump_host("").is_err());

    let mut host = sample_host("ssh-build", "deploy", "10.20.30.40", 2200);
    host.jump_host = Some("bastion.internal,jump2.internal".to_owned());
    let args = build_ssh_command_args(&host).expect("args");
    assert!(args.contains(&"StrictHostKeyChecking=yes".to_owned()));
    assert!(args.contains(&"-J".to_owned()));
    assert!(args.contains(&"bastion.internal,jump2.internal".to_owned()));
    assert_eq!(args.last().map(String::as_str), Some("deploy@10.20.30.40"));
}

#[tokio::test]
async fn ssh_host_key_approval_and_changed_key_blocking() {
    let fx = make_disposable_fixture("SHA256:initial-host-key-fp");
    let mgr = SshMachineManager::new();
    let host_id = MachineId::try_from("ssh-pin-test").expect("id");
    let host = sample_host("ssh-pin-test", "dev", "10.0.0.5", 22);
    mgr.register_host(host, fx.transport.clone()).expect("register");

    let err = mgr.connect(&host_id).await.expect_err("unapproved connect must fail");
    assert!(matches!(err, SshError::UnapprovedHostKey { .. }));

    let probe = mgr.probe_host(&host_id).expect("probe");
    assert_eq!(probe.state, SshHostState::Unapproved);
    assert!(!probe.key_trusted);
    assert!(!probe.key_mismatch);
    assert_eq!(probe.presented_fingerprint, "SHA256:initial-host-key-fp");

    mgr.approve_host_key(&host_id, "SHA256:initial-host-key-fp", "owner-1", 1000)
        .expect("approve");
    let boot = mgr.connect(&host_id).await.expect("connect");
    assert_eq!(boot.state, SshHostState::Connected);
    assert_eq!(boot.reconnect_epoch, 1);

    fx.transport.rotate_host_key("SHA256:rotated-evil-key-fp");
    let grant = agent_work_grant("lease-1");
    let err = mgr
        .execute_machine_op(
            &host_id,
            Some(boot.reconnect_epoch),
            &grant,
            MachineRequest::Stat {
                lease_id: grant.lease_id.clone(),
                path: ".".to_owned(),
            },
        )
        .await
        .expect_err("changed host key must block all work");
    assert!(matches!(err, SshError::HostKeyMismatch { .. }));
    assert_eq!(mgr.get_host(&host_id).expect("host").state, SshHostState::KeyMismatch);

    let reconnect_err = mgr
        .reconnect(&host_id)
        .await
        .expect_err("reconnect blocked on mismatch");
    assert!(matches!(reconnect_err, SshError::HostKeyMismatch { .. }));

    mgr.approve_host_key(&host_id, "SHA256:rotated-evil-key-fp", "owner-1", 2000)
        .expect("explicit re-approval");
    fx.transport.restore_transport();
    let boot2 = mgr
        .reconnect(&host_id)
        .await
        .expect("reconnect after explicit approval");
    assert_eq!(boot2.state, SshHostState::Connected);
    assert_eq!(boot2.reconnect_epoch, 2);
}

#[tokio::test]
async fn ssh_encrypted_key_denied_user_missing_binary_and_incompatible_version() {
    let fx = make_disposable_fixture("SHA256:errors-fp");
    let mgr = SshMachineManager::new();
    let host_id = MachineId::try_from("ssh-err-host").expect("id");

    let mut host = sample_host("ssh-err-host", "blocked-user", "10.0.0.8", 22);
    host.key_ref = Some(SshKeyRef::encrypted(
        SecretId::try_from("sec_ssh_key_1").expect("sec"),
        "SHA256:user-key-fp",
        "ssh-ed25519",
        None,
    ));
    register_and_approve(&mgr, host, fx.transport.clone(), "SHA256:errors-fp", 1000);
    let err = mgr
        .connect(&host_id)
        .await
        .expect_err("encrypted key without passphrase");
    assert!(matches!(err, SshError::EncryptedKeyNeedsPassphrase { .. }));

    let mut host2 = sample_host("ssh-err-host", "blocked-user", "10.0.0.8", 22);
    host2.key_ref = Some(SshKeyRef::encrypted(
        SecretId::try_from("sec_ssh_key_1").expect("sec"),
        "SHA256:user-key-fp",
        "ssh-ed25519",
        Some(SecretId::try_from("sec_ssh_pass_1").expect("pass")),
    ));
    register_and_approve(&mgr, host2, fx.transport.clone(), "SHA256:errors-fp", 1001);
    fx.transport.deny_user("blocked-user");
    assert!(matches!(mgr.connect(&host_id).await, Err(SshError::AuthDenied { .. })));

    let host3 = sample_host("ssh-err-host", "allowed-user", "10.0.0.8", 22);
    register_and_approve(&mgr, host3, fx.transport.clone(), "SHA256:errors-fp", 1002);

    fx.transport.set_binary_available(false);
    let err = mgr.connect(&host_id).await.expect_err("missing remote binary");
    assert!(matches!(err, SshError::MissingRemoteBinary { .. }));

    fx.transport.set_binary_available(true);
    fx.transport.set_daemon_version("0.2.0", 99);
    let err = mgr.connect(&host_id).await.expect_err("incompatible daemon version");
    assert!(matches!(err, SshError::IncompatibleDaemonVersion { .. }));

    fx.transport.set_daemon_version("1.0.0", 1);
    let boot = mgr.connect(&host_id).await.expect("connect succeeds when fixed");
    assert_eq!(boot.daemon_version, "1.0.0");
}

#[tokio::test]
async fn ssh_interrupted_bootstrap_cleanup_and_jump_routing() {
    let fx = make_disposable_fixture("SHA256:bootstrap-fp");
    let mgr = SshMachineManager::new();
    let host_id = MachineId::try_from("ssh-jump-host").expect("id");

    let mut host = sample_host("ssh-jump-host", "ops", "10.1.2.3", 2222);
    host.jump_host = Some("bastion-a,bastion-b".to_owned());
    mgr.register_host(host, fx.transport.clone()).expect("register");
    mgr.approve_host_key(&host_id, "SHA256:bootstrap-fp", "owner-1", 1000)
        .expect("approve");

    fx.transport.set_fail_bootstrap_at(Some(BootstrapStage::StageDaemon));
    let err = mgr.connect(&host_id).await.expect_err("interrupted bootstrap");
    assert!(matches!(
        err,
        SshError::BootstrapInterrupted {
            stage: BootstrapStage::StageDaemon,
            cleaned_up: true,
            ..
        }
    ));
    assert!(!fx.transport.staging_dirty(), "staging must be cleaned up on abort");
    assert_eq!(fx.transport.staging_cleanups(), 1);
    assert_eq!(mgr.get_host(&host_id).expect("host").state, SshHostState::Disconnected);

    fx.transport.set_fail_bootstrap_at(None);
    let boot = mgr.connect(&host_id).await.expect("clean recovery connect");
    assert_eq!(boot.state, SshHostState::Connected);
    assert_eq!(fx.transport.recorded_jump_hops(), vec!["bastion-a", "bastion-b"]);
}

#[tokio::test]
async fn ssh_reconnect_epoch_fencing_work_rules_and_protected_paths() {
    let fx = make_disposable_fixture("SHA256:rules-fp");
    fs::write(fx.remote_root.join("hello.txt"), "hello remote").expect("seed file");
    let mgr = SshMachineManager::new();
    let host_id = MachineId::try_from("ssh-rules-host").expect("id");
    mgr.register_host(
        sample_host("ssh-rules-host", "dev", "10.2.3.4", 22),
        fx.transport.clone(),
    )
    .expect("register");
    mgr.approve_host_key(&host_id, "SHA256:rules-fp", "owner-1", 1000)
        .expect("approve");

    let boot1 = mgr.connect(&host_id).await.expect("connect 1");
    assert_eq!(boot1.reconnect_epoch, 1);

    let no_work = agent_no_work_grant("lease-no-work");
    let err = mgr
        .execute_machine_op(
            &host_id,
            Some(1),
            &no_work,
            MachineRequest::Stat {
                lease_id: no_work.lease_id.clone(),
                path: "hello.txt".to_owned(),
            },
        )
        .await
        .expect_err("agent without work tick must be denied");
    assert!(matches!(err, SshError::WorkRuleDenied { .. }));

    let people_read = people_read_grant("lease-people-read");
    let stat_resp = mgr
        .execute_machine_op(
            &host_id,
            Some(1),
            &people_read,
            MachineRequest::Stat {
                lease_id: people_read.lease_id.clone(),
                path: "hello.txt".to_owned(),
            },
        )
        .await
        .expect("people with read tick can stat");
    assert!(matches!(stat_resp, MachineResponse::Stat { .. }));

    let write_err = mgr
        .execute_machine_op(
            &host_id,
            Some(1),
            &people_read,
            MachineRequest::WriteFile {
                lease_id: people_read.lease_id.clone(),
                path: "hello.txt".to_owned(),
                content: "nope".to_owned(),
            },
        )
        .await
        .expect_err("people with read only cannot write");
    assert!(matches!(write_err, SshError::WorkRuleDenied { .. }));

    let work = agent_work_grant("lease-work");
    let prot_err = mgr
        .execute_machine_op(
            &host_id,
            Some(1),
            &work,
            MachineRequest::ReadFile {
                lease_id: work.lease_id.clone(),
                path: fx.protected_data.join("vault.db").to_string_lossy().into_owned(),
                max_bytes: None,
            },
        )
        .await
        .expect_err("protected path must be blocked");
    assert!(matches!(prot_err, SshError::ProtectedPath { .. }));

    mgr.disconnect(&host_id, "planned bounce").expect("disconnect");
    fx.transport.restore_transport();
    let boot2 = mgr.reconnect(&host_id).await.expect("reconnect");
    assert_eq!(boot2.reconnect_epoch, 2);

    let stale_err = mgr
        .execute_machine_op(
            &host_id,
            Some(1),
            &work,
            MachineRequest::Stat {
                lease_id: work.lease_id.clone(),
                path: "hello.txt".to_owned(),
            },
        )
        .await
        .expect_err("stale epoch 1 must be fenced after reconnect epoch 2");
    assert!(matches!(
        stale_err,
        SshError::StaleReconnectEpoch {
            request_epoch: 1,
            current_epoch: 2,
            ..
        }
    ));

    let handle = mgr.machine_handle(&host_id, work.clone()).expect("handle");
    assert_eq!(handle.status(), MachineStatus::Online);
    assert!(handle.check_access(MachineAccess::Use).is_ok());
    let machine_host = handle.host().await.expect("machine host");
    assert_eq!(machine_host.home, fx.remote_home);
    assert_eq!(
        mgr.status(&host_id).await.expect("connector status"),
        MachineStatus::Online
    );
}

#[tokio::test]
async fn ssh_remote_home_and_prompt_source_discovery() {
    let fx = make_disposable_fixture("SHA256:prompt-fp");
    let remote_pi_dir = fx.remote_home.join(".config/pi");
    let remote_project = fx.remote_root.join("svc");
    fs::create_dir_all(&remote_pi_dir).expect("remote pi dir");
    fs::create_dir_all(&remote_project).expect("remote project");
    fs::write(remote_pi_dir.join("AGENTS.md"), "Remote machine-global rules").expect("remote home agents");
    fs::write(remote_project.join("AGENTS.md"), "Remote project rules").expect("remote project agents");

    let mgr = SshMachineManager::new();
    let host_id = MachineId::try_from("ssh-prompt-host").expect("id");
    mgr.register_host(
        sample_host("ssh-prompt-host", "dev", "10.3.4.5", 22),
        fx.transport.clone(),
    )
    .expect("register");
    mgr.approve_host_key(&host_id, "SHA256:prompt-fp", "owner-1", 1000)
        .expect("approve");
    let boot = mgr.connect(&host_id).await.expect("connect");

    let local_server_home = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("server home");
    let grant = agent_work_grant("lease-prompt");
    let discovery = mgr
        .discover_remote_prompt_sources(
            &host_id,
            Some(boot.reconnect_epoch),
            &grant,
            local_server_home.path(),
            "svc",
            &PromptSwitches::default(),
        )
        .expect("discover remote prompt sources");
    assert_eq!(discovery.remote_home, fx.remote_home);
    assert!(
        discovery
            .agents_files
            .iter()
            .any(|f| f.content.contains("Remote machine-global rules") && f.trust == TrustLabel::MachineGlobal)
    );
    assert!(
        discovery
            .agents_files
            .iter()
            .any(|f| f.content.contains("Remote project rules") && f.trust == TrustLabel::ProjectTrusted)
    );

    mgr.disconnect(&host_id, "network down").expect("disconnect");
    let disc_err = mgr
        .discover_remote_prompt_sources(
            &host_id,
            Some(boot.reconnect_epoch),
            &grant,
            local_server_home.path(),
            "svc",
            &PromptSwitches::default(),
        )
        .expect_err("disconnected discovery must fail closed");
    assert!(matches!(disc_err, SshError::Disconnected { .. }));
}

#[tokio::test]
async fn ssh_live_disposable_fixture_e2e_no_local_fallback() {
    let local_dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("local dir");
    let local_file = local_dir.path().join("app.txt");
    fs::write(&local_file, "LOCAL-DEVICE-ORIGINAL\n").expect("write local");
    let local_digest_before = sha256_hex(&fs::read(&local_file).expect("read local"));

    let fx = make_disposable_fixture("SHA256:e2e-disposable-fp-v1");
    let remote_file = fx.remote_root.join("app.txt");
    fs::write(&remote_file, "REMOTE-HOST-INITIAL\n").expect("write remote");

    let mgr = SshMachineManager::new();
    let aliases = mgr.parse_owner_aliases("Host prod-box\n  HostName 127.0.0.1\n  User deploy\n  Port 2222\n");
    let chosen = &aliases[0];
    let host_id = MachineId::try_from("ssh-prod-box").expect("id");
    let mut host = SshHost::new(
        host_id.clone(),
        chosen.user.as_deref().unwrap_or("deploy"),
        chosen.host_name.as_deref().unwrap_or("127.0.0.1"),
        chosen.port.unwrap_or(22),
    );
    host.alias = Some(chosen.alias.clone());
    mgr.register_host(host, fx.transport.clone()).expect("register");

    let probe = mgr.probe_host(&host_id).expect("probe");
    mgr.approve_host_key(&host_id, &probe.presented_fingerprint, "owner-e2e", 5000)
        .expect("approve");
    let boot1 = mgr.connect(&host_id).await.expect("connect");

    let grant = agent_work_grant("lease-e2e");
    mgr.edit_remote_file(
        &host_id,
        Some(boot1.reconnect_epoch),
        &grant,
        "app.txt",
        "REMOTE-HOST-INITIAL",
        "REMOTE-HOST-EDITED",
    )
    .await
    .expect("edit remote file");

    fx.transport.drop_transport();
    for req in [
        MachineRequest::Stat {
            lease_id: grant.lease_id.clone(),
            path: "app.txt".to_owned(),
        },
        MachineRequest::ReadFile {
            lease_id: grant.lease_id.clone(),
            path: "app.txt".to_owned(),
            max_bytes: None,
        },
        MachineRequest::WriteFile {
            lease_id: grant.lease_id.clone(),
            path: "app.txt".to_owned(),
            content: "SHOULD-NOT-FALLBACK".to_owned(),
        },
    ] {
        let err = mgr
            .execute_machine_op(&host_id, Some(boot1.reconnect_epoch), &grant, req)
            .await
            .expect_err("disconnected op must fail closed");
        assert!(matches!(err, SshError::Disconnected { .. }));
    }

    fx.transport.restore_transport();
    let boot2 = mgr.reconnect(&host_id).await.expect("reconnect");
    assert_eq!(boot2.reconnect_epoch, 2);

    let read_resp = mgr
        .execute_machine_op(
            &host_id,
            Some(boot2.reconnect_epoch),
            &grant,
            MachineRequest::ReadFile {
                lease_id: grant.lease_id.clone(),
                path: "app.txt".to_owned(),
                max_bytes: None,
            },
        )
        .await
        .expect("read after reconnect");
    let remote_content = match read_resp {
        MachineResponse::ReadFile { content, .. } => content,
        other => panic!("unexpected response: {other:?}"),
    };
    let expected_remote_digest = sha256_hex(b"REMOTE-HOST-EDITED\n");
    assert_eq!(sha256_hex(remote_content.as_bytes()), expected_remote_digest);
    assert_eq!(
        sha256_hex(&fs::read(&remote_file).expect("read remote disk")),
        expected_remote_digest
    );
    let local_digest_after = sha256_hex(&fs::read(&local_file).expect("read local after"));
    assert_eq!(local_digest_before, local_digest_after);
    assert_ne!(local_digest_after, expected_remote_digest);

    fx.transport.rotate_host_key("SHA256:e2e-disposable-fp-v2");
    let blocked = mgr
        .edit_remote_file(
            &host_id,
            Some(boot2.reconnect_epoch),
            &grant,
            "app.txt",
            "REMOTE-HOST-EDITED",
            "BLOCKED",
        )
        .await
        .expect_err("rotated key must block work");
    assert!(matches!(blocked, SshError::HostKeyMismatch { .. }));

    mgr.approve_host_key(&host_id, "SHA256:e2e-disposable-fp-v2", "owner-e2e", 6000)
        .expect("explicit re-approval");
    fx.transport.restore_transport();
    let boot3 = mgr.reconnect(&host_id).await.expect("reconnect after re-approval");
    assert_eq!(boot3.reconnect_epoch, 3);
    mgr.edit_remote_file(
        &host_id,
        Some(boot3.reconnect_epoch),
        &grant,
        "app.txt",
        "REMOTE-HOST-EDITED",
        "REMOTE-HOST-AFTER-REAPPROVAL",
    )
    .await
    .expect("edit succeeds after explicit re-approval");
}

async fn send_http_json(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: Option<&Value>,
) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.expect("connect router");
    let payload = body.map_or_default(|v| serde_json::to_vec(v).expect("json"));
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close\r\nContent-Length: {}\r\n",
        addr.port(),
        payload.len()
    );
    if let Some(tok) = bearer {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if !payload.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write headers");
    if !payload.is_empty() {
        stream.write_all(&payload).await.expect("write body");
    }
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8_lossy(&buf);
    let (head, body_str) = text.split_once("\r\n\r\n").expect("http response split");
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .expect("status code");
    let json_body: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
    (status, json_body)
}

#[tokio::test]
async fn ssh_http_routes_authenticated_and_p4_mirrored() {
    let identity = Arc::new(IdentityStore::open_in_memory().expect("identity"));
    let owner = identity.owner().expect("owner");
    let now = wall_now_ms();
    let sign_in = identity
        .issue_sign_in(&owner.person_id, "owner-cli", "test", None, now)
        .expect("sign in");
    let token = sign_in.token;

    let fx = make_disposable_fixture("SHA256:http-route-fp");
    fs::write(fx.remote_root.join("readme.md"), "# remote").expect("seed");
    let mgr = Arc::new(SshMachineManager::new());
    mgr.register_host(sample_host("ssh-http-1", "dev", "10.9.8.7", 22), fx.transport.clone())
        .expect("register");

    let router = Arc::new(HttpRouter::new_with_identity(
        SharedHostPolicy::new(HostPolicy::new(), Arc::new(SignInLinks::new())),
        ChordReactor::new(ReactorConfig::standard()),
        WsConfig::chord(),
        Arc::clone(&identity),
    ));
    register_ssh_routes(&router, Arc::clone(&identity), Arc::clone(&mgr)).expect("register ssh routes");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let server_router = Arc::clone(&router);
    let server_task = tokio::spawn(async move {
        while let Ok((stream, peer)) = listener.accept().await {
            let r = Arc::clone(&server_router);
            tokio::spawn(async move {
                r.handle_connection(stream, peer, addr).await;
            });
        }
    });

    let (status, _) = send_http_json(addr, "GET", SSH_HOSTS_PATH, None, None).await;
    assert_eq!(status, 401);
    let p4_hosts = SSH_HOSTS_PATH.to_owned();
    let (status, _) = send_http_json(addr, "GET", &p4_hosts, None, None).await;
    assert_eq!(status, 401);

    let (status, body) = send_http_json(
        addr,
        "POST",
        SSH_ALIASES_PATH,
        Some(&token),
        Some(&json!({ "configText": "Host devbox\n  HostName 10.9.8.7\n  User dev\n" })),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["aliases"][0]["alias"], "devbox");

    let (status, probe) = send_http_json(
        addr,
        "POST",
        SSH_PROBE_PATH,
        Some(&token),
        Some(&json!({ "hostId": "ssh-http-1" })),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(probe["probe"]["presentedFingerprint"], "SHA256:http-route-fp");

    let (status, _) = send_http_json(
        addr,
        "POST",
        SSH_APPROVE_PATH,
        Some(&token),
        Some(&json!({ "hostId": "ssh-http-1", "fingerprint": "SHA256:http-route-fp" })),
    )
    .await;
    assert_eq!(status, 200);

    let (status, boot) = send_http_json(
        addr,
        "POST",
        SSH_CONNECT_PATH,
        Some(&token),
        Some(&json!({ "hostId": "ssh-http-1" })),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(boot["bootstrap"]["reconnectEpoch"], 1);

    let p4_stat = SSH_STAT_PATH.to_owned();
    let (status, stat_body) = send_http_json(
        addr,
        "POST",
        &p4_stat,
        Some(&token),
        Some(&json!({ "hostId": "ssh-http-1", "path": "readme.md", "expectedEpoch": 1 })),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(stat_body["entry"]["is_file"], true);

    let (status, _) = send_http_json(
        addr,
        "POST",
        SSH_DISCONNECT_PATH,
        Some(&token),
        Some(&json!({ "hostId": "ssh-http-1", "reason": "maintenance" })),
    )
    .await;
    assert_eq!(status, 200);

    let (status, disc_stat) = send_http_json(
        addr,
        "POST",
        SSH_STAT_PATH,
        Some(&token),
        Some(&json!({ "hostId": "ssh-http-1", "path": "readme.md" })),
    )
    .await;
    assert_eq!(status, 503);
    assert_eq!(disc_stat["error"], "ssh_disconnected");

    fx.transport.restore_transport();
    let (status, re_boot) = send_http_json(
        addr,
        "POST",
        SSH_RECONNECT_PATH,
        Some(&token),
        Some(&json!({ "hostId": "ssh-http-1" })),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(re_boot["bootstrap"]["reconnectEpoch"], 2);

    server_task.abort();
}

#[tokio::test]
async fn ssh_warm_remote_stat_controlled_40ms_rtt_perf_benchmark() {
    let fx = make_disposable_fixture("SHA256:perf-40ms-fp");
    fs::write(fx.remote_root.join("probe.txt"), "warm stat target").expect("seed");
    fx.transport.set_rtt(Duration::from_millis(40));

    let mgr = SshMachineManager::new();
    let host_id = MachineId::try_from("ssh-perf-host").expect("id");
    mgr.register_host(
        sample_host("ssh-perf-host", "dev", "10.0.0.40", 22),
        fx.transport.clone(),
    )
    .expect("register");
    mgr.approve_host_key(&host_id, "SHA256:perf-40ms-fp", "bench", 1000)
        .expect("approve");
    let boot = mgr.connect(&host_id).await.expect("connect");
    let grant = agent_work_grant("lease-perf");

    for _ in 0..3 {
        mgr.execute_machine_op(
            &host_id,
            Some(boot.reconnect_epoch),
            &grant,
            MachineRequest::Stat {
                lease_id: grant.lease_id.clone(),
                path: "probe.txt".to_owned(),
            },
        )
        .await
        .expect("warmup stat");
    }

    let mut samples_ms: Vec<f64> = Vec::with_capacity(25);
    for _ in 0..25 {
        let t0 = Instant::now();
        let resp = mgr
            .execute_machine_op(
                &host_id,
                Some(boot.reconnect_epoch),
                &grant,
                MachineRequest::Stat {
                    lease_id: grant.lease_id.clone(),
                    path: "probe.txt".to_owned(),
                },
            )
            .await
            .expect("measured stat");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(matches!(resp, MachineResponse::Stat { .. }));
        samples_ms.push(elapsed_ms);
    }

    samples_ms.sort_by(f64::total_cmp);
    let p50 = samples_ms[samples_ms.len() / 2];
    let p95_idx = ((samples_ms.len() as f64) * 0.95).ceil() as usize - 1;
    let p95 = samples_ms[p95_idx.min(samples_ms.len() - 1)];
    println!(
        "[perf] warm remote stat over 40ms controlled RTT (n={}): p50={p50:.2} ms, p95={p95:.2} ms (cap <= 200.0 ms)",
        samples_ms.len()
    );
    assert!(
        p50 >= 35.0,
        "p50={p50:.2} ms unexpectedly below 40ms controlled RTT shim"
    );
    assert!(p95 <= 200.0, "p95={p95:.2} ms exceeded 200.0 ms cap");
    let _ = Path::new("probe.txt");
}

fn short_tmp_base() -> PathBuf {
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

#[tokio::test]
async fn ssh_routes_wired_into_booted_server() {
    let td = TempDir::new_in(short_tmp_base()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let data_dir = td.path().join("data");
    let state_dir = td.path().join("state");
    let runtime_dir = td.path().join("rt");
    for d in [&data_dir, &state_dir, &runtime_dir] {
        fs::create_dir_all(d).expect("mkdir");
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir,
            state_dir,
            runtime_dir: Some(runtime_dir),
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        version: "1.0.2-test".to_owned(),
        build: Some("ssh-boot-it".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    let server = BootedServer::boot(cfg).await.expect("boot roam-server");
    let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));

    assert!(server.ssh_machines().list_hosts().is_empty());

    let (unauth_primary, _) = send_http_json(addr, "GET", SSH_HOSTS_PATH, None, None).await;
    assert_eq!(
        unauth_primary, 401,
        "unauthenticated GET {SSH_HOSTS_PATH} must return 401"
    );
    let (unauth_compat, _) = send_http_json(addr, "GET", "/_ultron-roam/ssh/hosts", None, None).await;
    assert_eq!(
        unauth_compat, 401,
        "unauthenticated GET /_ultron-roam/ssh/hosts must return 401"
    );

    let now = wall_now_ms();
    let owner = server.identity().ensure_owner("Owner", now).expect("owner");
    let issued = server
        .identity()
        .issue_sign_in(&owner.person_id, "ssh-boot-test", "test", None, now)
        .expect("issue sign in");
    let token = issued.token;

    let (ok_primary, body_primary) = send_http_json(addr, "GET", SSH_HOSTS_PATH, Some(&token), None).await;
    assert_eq!(ok_primary, 200, "authenticated GET {SSH_HOSTS_PATH} must return 200");
    assert_eq!(body_primary["hosts"], json!([]));

    let (ok_compat, body_compat) = send_http_json(addr, "GET", "/_ultron-roam/ssh/hosts", Some(&token), None).await;
    assert_eq!(
        ok_compat, 200,
        "authenticated GET /_ultron-roam/ssh/hosts must return 200"
    );
    assert_eq!(body_compat["hosts"], json!([]));

    server.shutdown().await;
}

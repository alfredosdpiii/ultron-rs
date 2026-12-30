//! CLI tests for `config [--json]` and `config check [--json]` (arg parsing, offline base check,
//! online live `server.sock` reconciliation, untrusted symlink refusal, invalid JSONC, and redaction).

use roam_cli::args::{ArgsError, Command, parse_roam_args};
use roam_cli::config::{DEVICE_POLICY_DIR_ENV, DEVICE_POLICY_TRUSTED_OWNERS_ENV};
use roam_cli::paths::{InstanceSelector, PathEnv};
use roam_cli::run_cli;
use roam_core::config::ConfigLayer;
use roam_server::{BootedServer, ConfigCommandReport, ListenSpec, PeerAuthPolicy, ServerBootConfig, ServerPaths};
use serde_json::json;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const SECRET_CANARY: &str = "sk-live-CLI-CONFIG-SECRET-55555";

fn test_temp_root() -> PathBuf {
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

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|v| (*v).to_owned()).collect()
}

fn make_env(home: &Path, rt: &Path, policy_dir: &Path) -> PathEnv {
    let uid_str = rustix::process::getuid().as_raw().to_string();
    let lookup = |k: &str| match k {
        "XDG_RUNTIME_DIR" => Some(rt.display().to_string()),
        DEVICE_POLICY_DIR_ENV => Some(policy_dir.display().to_string()),
        DEVICE_POLICY_TRUSTED_OWNERS_ENV => Some(uid_str.clone()),
        _ => None,
    };
    PathEnv::from_env_lookup(home.to_path_buf(), home.to_path_buf(), &lookup)
}

#[test]
fn config_args_parse_and_reject_invalid_flags() {
    assert_eq!(
        parse_roam_args(&s(&["config", "--json"])),
        Ok(Command::Config {
            selector: InstanceSelector::Default,
            check: false,
            json: true,
        })
    );
    assert_eq!(
        parse_roam_args(&s(&["config", "check", "--dir", "/var/lib/roam-inst", "--json"])),
        Ok(Command::Config {
            selector: InstanceSelector::PortableDir(PathBuf::from("/var/lib/roam-inst")),
            check: true,
            json: true,
        })
    );
    assert!(matches!(
        parse_roam_args(&s(&["config", "--port", "8080"])),
        Err(ArgsError::FlagNotAllowed { flag: "--port", .. })
    ));
    assert!(matches!(
        parse_roam_args(&s(&["config", "bogus"])),
        Err(ArgsError::UnexpectedPositional(_))
    ));
}

#[test]
fn config_offline_check_enforces_precedence_redaction_and_untrusted_exit_codes() {
    let td = TempDir::new_in(test_temp_root()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let home = td.path().join("h");
    let rt = td.path().join("r");
    let pol = td.path().join("p");
    let inst = home.join("inst");
    for d in [&home, &rt, &pol, &inst] {
        fs::create_dir(d).expect("mkdir");
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod 700");
    }

    fs::write(
        inst.join("ultron-roam.json"),
        format!(
            r#"{{
  // user override attempt
  "listen": {{ "host": "0.0.0.0", "port": 9123, }},
  "secrets": {{ "token": "{SECRET_CANARY}" }}
}}"#
        ),
    )
    .expect("write user");
    fs::set_permissions(inst.join("ultron-roam.json"), fs::Permissions::from_mode(0o600)).expect("chmod");

    fs::write(pol.join("ultron-roam.json"), r#"{ "listen": { "host": "127.0.0.1" } }"#).expect("write policy");
    fs::set_permissions(pol.join("ultron-roam.json"), fs::Permissions::from_mode(0o600)).expect("chmod");

    let env = make_env(&home, &rt, &pol);
    let inst_str = inst.display().to_string();

    let out = run_cli(&s(&["config", "check", "--dir", &inst_str, "--json"]), &env);
    assert_eq!(out.exit_code, 0, "stderr: {}", out.stderr);
    assert!(!out.stdout.contains(SECRET_CANARY));
    let report: ConfigCommandReport = serde_json::from_str(&out.stdout).expect("parse offline report");
    assert!(report.ok);
    assert!(!report.online);
    assert!(report.unchecked_owners.iter().any(|o| o == "plugins"));
    let host_entry = report.snapshots[0]
        .entries
        .iter()
        .find(|e| e.pointer == "/listen/host")
        .expect("host entry");
    assert_eq!(host_entry.shown_value, Some(json!("127.0.0.1")));
    assert!(host_entry.locked);
    assert_eq!(host_entry.origin.layer, ConfigLayer::DevicePolicy);

    let text_out = run_cli(&s(&["config", "--dir", &inst_str]), &env);
    assert_eq!(text_out.exit_code, 0);
    assert!(!text_out.stdout.contains(SECRET_CANARY));
    assert!(text_out.stdout.contains("[locked]"));

    let bad_dir = td.path().join("evil777");
    fs::create_dir(&bad_dir).expect("mkdir evil");
    fs::set_permissions(&bad_dir, fs::Permissions::from_mode(0o777)).expect("chmod 777");
    fs::write(bad_dir.join("evil.json"), r#"{ "listen": { "host": "198.51.100.7" } }"#).expect("write evil");
    fs::remove_file(pol.join("ultron-roam.json")).expect("rm policy");
    symlink(bad_dir.join("evil.json"), pol.join("ultron-roam.json")).expect("symlink evil");

    let fail_link = run_cli(&s(&["config", "check", "--dir", &inst_str, "--json"]), &env);
    assert_eq!(fail_link.exit_code, 1);
    assert!(!fail_link.stdout.contains("198.51.100.7"));
    assert!(!fail_link.stdout.contains(SECRET_CANARY));

    fs::remove_file(pol.join("ultron-roam.json")).expect("rm evil link");
    fs::write(
        inst.join("ultron-roam.json"),
        format!(r#"{{ "token": "{SECRET_CANARY}", "broken": @@@ }}"#),
    )
    .expect("write bad jsonc");
    let fail_json = run_cli(&s(&["config", "check", "--dir", &inst_str, "--json"]), &env);
    assert_eq!(fail_json.exit_code, 1);
    assert!(!fail_json.stdout.contains(SECRET_CANARY));
    assert!(!fail_json.stdout.contains("@@@"));

    fs::set_permissions(&bad_dir, fs::Permissions::from_mode(0o700)).expect("restore evil");
}

#[test]
fn config_online_queries_running_server_and_tracks_revisions() {
    let td = TempDir::new_in(test_temp_root()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let home = td.path().join("h");
    let rt = td.path().join("r");
    let pol = td.path().join("p");
    let inst = home.join("inst");
    for d in [&home, &rt, &pol, &inst] {
        fs::create_dir(d).expect("mkdir");
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod 700");
    }
    fs::write(inst.join("ultron-roam.json"), r#"{ "listen": { "port": 9200 } }"#).expect("write user");
    fs::set_permissions(inst.join("ultron-roam.json"), fs::Permissions::from_mode(0o600)).expect("chmod");
    fs::write(pol.join("ultron-roam.json"), r#"{ "listen": { "host": "127.0.0.1" } }"#).expect("write pol");
    fs::set_permissions(pol.join("ultron-roam.json"), fs::Permissions::from_mode(0o600)).expect("chmod");

    let env = make_env(&home, &rt, &pol);
    let paths =
        roam_cli::paths::resolve_instance_paths(&InstanceSelector::PortableDir(inst.clone()), &env).expect("resolve");
    let cfg_env = roam_cli::config::config_env_for_instance(&paths, &env);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("rt");
    let server = runtime
        .block_on(BootedServer::boot(ServerBootConfig {
            paths: ServerPaths {
                data_dir: paths.data_dir.clone(),
                state_dir: paths.state_dir.clone(),
                runtime_dir: paths.runtime_dir,
                max_sun_path_bytes: env.platform.max_sun_path_bytes(),
            },
            listen: ListenSpec::default(),
            no_open: true,
            epoch: None,
            version: "0.0.0-test".to_owned(),
            build: None,
            auth: PeerAuthPolicy::same_uid(env.uid),
            supervisor_pid: None,
            config: Some(cfg_env),
        }))
        .expect("boot");

    let inst_str = inst.display().to_string();
    let out1 = run_cli(&s(&["config", "check", "--dir", &inst_str, "--json"]), &env);
    assert_eq!(out1.exit_code, 0, "stderr: {}", out1.stderr);
    let rep1: ConfigCommandReport = serde_json::from_str(&out1.stdout).expect("parse rep1");
    assert!(rep1.ok);
    assert!(rep1.online);
    assert!(
        rep1.acks
            .iter()
            .any(|a| a.owner == "base" && a.ok && a.revision == rep1.revision)
    );

    fs::write(inst.join("ultron-roam.json"), r#"{ "listen": { "port": 9201 } }"#).expect("update user");
    let out2 = run_cli(&s(&["config", "check", "--dir", &inst_str, "--json"]), &env);
    assert_eq!(out2.exit_code, 0);
    let rep2: ConfigCommandReport = serde_json::from_str(&out2.stdout).expect("parse rep2");
    assert!(rep2.revision > rep1.revision);

    runtime.block_on(server.shutdown());
}

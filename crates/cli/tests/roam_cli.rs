//! Parity tests verifying `ultron roam` and `roam_cli` agree byte-for-byte on JSON and error handling.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn ultron_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ultron"))
}

fn run_ultron_roam(home: &Path, rt: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(ultron_bin());
    cmd.arg("roam")
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", rt)
        .env("ULTRON_SERVER_DIR", rt.join("ultron-server"))
        .env("ULTRON_CODING_AGENT_DIR", rt.join("ultron-agent"))
        .env("ULTRON_HINDSIGHT_URL", "off")
        .env("ULTRON_LSP", "off")
        .env("ULTRON_MEMORANTADO_URL", "off")
        .env("PATH", "/usr/bin:/bin");
    cmd.output().expect("run ultron roam")
}

fn assert_parity(home: &Path, rt: &Path, path_env: &roam_cli::paths::PathEnv, args: &[&str]) -> Vec<u8> {
    let bin_out = run_ultron_roam(home, rt, args);
    assert!(
        bin_out.status.success(),
        "ultron roam {args:?} failed: {}",
        String::from_utf8_lossy(&bin_out.stderr)
    );
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let lib_out = roam_cli::run_cli(&owned, path_env);
    assert_eq!(lib_out.exit_code, 0);
    assert_eq!(String::from_utf8_lossy(&bin_out.stdout), lib_out.stdout);
    bin_out.stdout
}

#[test]
fn ultron_roam_matches_roam_cli_byte_for_byte_and_refuses_hostile_symlink() {
    let td = TempDir::new_in(jsrt::fs::temp_dir()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let home = td.path().join("home");
    let rt = td.path().join("rt");
    fs::create_dir(&home).expect("mkdir home");
    fs::create_dir(&rt).expect("mkdir rt");
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).expect("chmod home");
    fs::set_permissions(&rt, fs::Permissions::from_mode(0o700)).expect("chmod rt");

    let lookup = |k: &str| match k {
        "XDG_RUNTIME_DIR" => Some(rt.display().to_string()),
        _ => None,
    };
    let path_env = roam_cli::paths::PathEnv::from_env_lookup(home.clone(), home.clone(), &lookup);

    assert_parity(&home, &rt, &path_env, &["paths", "--json"]);
    assert_parity(&home, &rt, &path_env, &["paths", "--pi", "alpha", "--json"]);

    let long_dir = home.join("long-segment-".repeat(10));
    let long_str = long_dir.display().to_string();
    let long_bytes = assert_parity(&home, &rt, &path_env, &["paths", "--dir", &long_str, "--json"]);
    let parsed: roam_cli::paths::InstancePaths = serde_json::from_slice(&long_bytes).expect("parse long paths");
    assert!(parsed.short_socket_link.is_some());

    assert_parity(&home, &rt, &path_env, &["list", "--json"]);
    assert_eq!(fs::read_dir(&home).expect("read home").count(), 0);

    let conflict = run_ultron_roam(&home, &rt, &["paths", "--pi", "alpha", "--dir", "/x"]);
    assert_eq!(conflict.status.code(), Some(2));

    let evil = td.path().join("evil777");
    fs::create_dir(&evil).expect("mkdir evil");
    fs::set_permissions(&evil, fs::Permissions::from_mode(0o777)).expect("chmod 777");
    let cfg_parent = home.join(".config");
    fs::create_dir(&cfg_parent).expect("mkdir .config");
    symlink(&evil, cfg_parent.join("ultron-roam")).expect("symlink hostile ancestor");

    let refused = run_ultron_roam(&home, &rt, &["paths", "--json"]);
    assert!(!refused.status.success(), "hostile symlink ancestor must fail");
    let refused_list = run_ultron_roam(&home, &rt, &["list", "--json"]);
    assert!(
        !refused_list.status.success(),
        "list must refuse hostile symlink ancestor"
    );

    fs::set_permissions(&evil, fs::Permissions::from_mode(0o700)).expect("restore evil");
}

#[test]
fn ultron_roam_start_status_restart_stop_parity() {
    let td = TempDir::new_in(jsrt::fs::temp_dir()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let home = td.path().join("home");
    let rt = td.path().join("rt");
    fs::create_dir(&home).expect("mkdir home");
    fs::create_dir(&rt).expect("mkdir rt");
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).expect("chmod home");
    fs::set_permissions(&rt, fs::Permissions::from_mode(0o700)).expect("chmod rt");

    let dir = home.join("inst");
    let dir_str = dir.display().to_string();

    let started = run_ultron_roam(&home, &rt, &["start", "--dir", &dir_str, "--no-open", "--json"]);
    assert!(
        started.status.success(),
        "ultron roam start failed: {}",
        String::from_utf8_lossy(&started.stderr)
    );
    let rep1: roam_cli::start::StartReport = serde_json::from_slice(&started.stdout).expect("parse start");
    assert_eq!(rep1.epoch, 1);
    assert!(rep1.port > 0);

    let status_out = run_ultron_roam(&home, &rt, &["status", "--dir", &dir_str, "--json"]);
    assert!(status_out.status.success());
    let status: roam_cli::status::StatusReport = serde_json::from_slice(&status_out.stdout).expect("parse status");
    assert_eq!(status.pid, Some(rep1.pid));
    assert_eq!(status.port, Some(rep1.port));

    let pid_str = rep1.pid.to_string();
    let restarted = run_ultron_roam(
        &home,
        &rt,
        &[
            "restart",
            "--dir",
            &dir_str,
            "--replacing",
            &pid_str,
            "--wait",
            "2",
            "--no-open",
            "--json",
        ],
    );
    assert!(
        restarted.status.success(),
        "ultron roam restart failed: {}",
        String::from_utf8_lossy(&restarted.stderr)
    );
    let rep2: roam_cli::start::StartReport = serde_json::from_slice(&restarted.stdout).expect("parse restart");
    assert_ne!(rep2.pid, rep1.pid);
    assert_eq!(rep2.port, rep1.port);
    assert!(rep2.epoch > rep1.epoch);

    let stopped = run_ultron_roam(&home, &rt, &["stop", "--dir", &dir_str, "--wait", "2", "--json"]);
    assert!(
        stopped.status.success(),
        "ultron roam stop failed: {}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    let post = run_ultron_roam(&home, &rt, &["status", "--dir", &dir_str, "--json"]);
    assert_eq!(post.status.code(), Some(1));
}

#[test]
fn ultron_roam_config_parity_and_redaction() {
    let td = TempDir::new_in(jsrt::fs::temp_dir()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let home = td.path().join("home");
    let rt = td.path().join("rt");
    let pol = td.path().join("pol");
    let inst = home.join("inst");
    for d in [&home, &rt, &pol, &inst] {
        fs::create_dir(d).expect("mkdir");
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod 700");
    }

    let secret = "sk-live-PARITY-CANARY-77777";
    fs::write(
        inst.join("ultron-roam.json"),
        format!(r#"{{ "listen": {{ "host": "0.0.0.0", "port": 9444 }}, "secrets": {{ "k": "{secret}" }} }}"#),
    )
    .expect("write user");
    fs::set_permissions(inst.join("ultron-roam.json"), fs::Permissions::from_mode(0o600)).expect("chmod");
    fs::write(pol.join("ultron-roam.json"), r#"{ "listen": { "host": "127.0.0.1" } }"#).expect("write policy");
    fs::set_permissions(pol.join("ultron-roam.json"), fs::Permissions::from_mode(0o600)).expect("chmod");

    let uid_str = rustix::process::getuid().as_raw().to_string();
    let inst_str = inst.display().to_string();
    let run_with_pol = |args: &[&str]| {
        Command::new(ultron_bin())
            .arg("roam")
            .args(args)
            .current_dir(&home)
            .env_clear()
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &rt)
            .env("ULTRON_SERVER_DIR", rt.join("ultron-server"))
            .env("ULTRON_CODING_AGENT_DIR", rt.join("ultron-agent"))
            .env("ULTRON_HINDSIGHT_URL", "off")
            .env("ULTRON_LSP", "off")
            .env("ULTRON_MEMORANTADO_URL", "off")
            .env("ULTRON_ROAM_DEVICE_POLICY_DIR", &pol)
            .env("ULTRON_ROAM_DEVICE_POLICY_TRUSTED_OWNERS", &uid_str)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .expect("run ultron roam")
    };

    let lookup = |k: &str| match k {
        "XDG_RUNTIME_DIR" => Some(rt.display().to_string()),
        "ULTRON_ROAM_DEVICE_POLICY_DIR" => Some(pol.display().to_string()),
        "ULTRON_ROAM_DEVICE_POLICY_TRUSTED_OWNERS" => Some(uid_str.clone()),
        _ => None,
    };
    let path_env = roam_cli::paths::PathEnv::from_env_lookup(home.clone(), home.clone(), &lookup);

    let offline_bin = run_with_pol(&["config", "check", "--dir", &inst_str, "--json"]);
    assert!(offline_bin.status.success());
    let offline_lib = roam_cli::run_cli(
        &[
            "config".to_owned(),
            "check".to_owned(),
            "--dir".to_owned(),
            inst_str.clone(),
            "--json".to_owned(),
        ],
        &path_env,
    );
    assert_eq!(offline_lib.exit_code, 0);
    assert_eq!(String::from_utf8_lossy(&offline_bin.stdout), offline_lib.stdout);
    assert!(!offline_lib.stdout.contains(secret));

    let started = run_with_pol(&["start", "--dir", &inst_str, "--no-open", "--json"]);
    assert!(started.status.success());
    let online_bin = run_with_pol(&["config", "check", "--dir", &inst_str, "--json"]);
    assert!(online_bin.status.success());
    let online_stdout = String::from_utf8_lossy(&online_bin.stdout);
    assert!(!online_stdout.contains(secret));
    let report: roam_cli::config::ConfigCommandReport = serde_json::from_str(&online_stdout).expect("parse online");
    assert!(report.ok);
    assert!(report.online);

    let stopped = run_with_pol(&["stop", "--dir", &inst_str, "--wait", "2", "--json"]);
    assert!(stopped.status.success());
}

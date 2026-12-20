//! Verifies the sandbox launcher runs from the session environment, never this process's.
//! Pure checks on computed commands; nothing is spawned and Docker is never run.

use crate::common::TempDir;
use sandbox::launcher::{
    Launcher, Layout, Mechanism, PathLayout, Policy, RealLayout, SANDBOX_PATH, launch_env,
    resolve_program,
};
use sandbox::settings::{Mode, Settings};
use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect()
}

fn fake_bin(tag: &str, names: &[&str]) -> (TempDir, PathBuf) {
    let dir = TempDir::new(tag);
    let bin = dir.path().canonicalize().unwrap().join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in names {
        let path = bin.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    (dir, bin)
}

fn policy(project: &Path, host_env: &[(String, String)]) -> Policy {
    Policy::new(&Settings::default(), project, project, &[], None, host_env)
}

fn command_env(command: &proc_shim::command::Command) -> Vec<(String, Option<String>)> {
    command
        .get_envs()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.map(|val| val.to_string_lossy().into_owned()),
            )
        })
        .collect()
}

#[test]
fn launch_env_extracts_path_and_docker() {
    let session = env(&[
        ("HOME", "/h"),
        ("PATH", "/session/bin"),
        ("DOCKER_HOST", "unix:///d.sock"),
        ("X", "1"),
    ]);
    assert_eq!(
        launch_env(&session),
        env(&[("PATH", "/session/bin"), ("DOCKER_HOST", "unix:///d.sock")])
    );

    assert_eq!(
        launch_env(&env(&[("HOME", "/h")])),
        env(&[("PATH", SANDBOX_PATH)])
    );
    assert_eq!(SANDBOX_PATH, "/usr/local/bin:/usr/bin:/bin");

    let dir = TempDir::new("launch-env");
    let built = policy(
        dir.path(),
        &env(&[
            ("PATH", "/session/bin"),
            ("DOCKER_HOST", "tcp://127.0.0.1:1"),
        ]),
    );
    assert_eq!(
        built.launch,
        env(&[
            ("PATH", "/session/bin"),
            ("DOCKER_HOST", "tcp://127.0.0.1:1"),
        ])
    );
    assert_eq!(policy(dir.path(), &[]).launch, env(&[("PATH", SANDBOX_PATH)]));
}

#[test]
fn launcher_uses_session_path_and_env() {
    let (_dir, bin) = fake_bin("bwrap-bin", &["bwrap"]);
    let project = TempDir::new("bwrap-proj");
    let path = format!("{}:/nowhere", bin.display());
    let session = env(&[
        ("PATH", &path),
        ("DOCKER_HOST", "unix:///fake.sock"),
        ("SECRET", "s"),
    ]);
    let launcher = Launcher::new(Mode::Required, policy(project.path(), &session))
        .with_mechanism(Some(Mechanism::Bwrap));

    let command = launcher.command(&["true".into()], project.path()).unwrap();
    assert_eq!(command.get_program(), bin.join("bwrap").as_os_str());
    assert_eq!(command.get_args().next(), Some(OsStr::new("--unshare-all")));
    assert_eq!(
        command_env(&command),
        vec![
            (
                "DOCKER_HOST".to_string(),
                Some("unix:///fake.sock".to_string()),
            ),
            ("PATH".to_string(), Some(path)),
        ]
    );

    let persistent = launcher
        .command_persistent(&["true".into()], project.path())
        .unwrap();
    assert_eq!(persistent.get_program(), OsStr::new("sh"));
    assert_eq!(command_env(&persistent), command_env(&command));
}

#[test]
fn launcher_ignores_process_path() {
    let (_dir, bin) = fake_bin("other-bin", &["other"]);
    let project = TempDir::new("other-proj");
    let session = env(&[("PATH", &bin.display().to_string())]);
    let launcher = Launcher::new(Mode::Required, policy(project.path(), &session))
        .with_mechanism(Some(Mechanism::Bwrap));

    let command = launcher.command(&["true".into()], project.path()).unwrap();
    assert_eq!(command.get_program(), OsStr::new("bwrap"));
    assert_eq!(
        command_env(&command),
        vec![("PATH".to_string(), Some(bin.display().to_string()))]
    );
    assert_eq!(
        resolve_program("/abs/bwrap", &bin.display().to_string()),
        PathBuf::from("/abs/bwrap")
    );
}

#[test]
fn setpriv_requires_session_path() {
    let project = TempDir::new("setpriv-proj");
    let (_with, with_bin) = fake_bin("with-setpriv", &["setpriv"]);
    let (_without, without_bin) = fake_bin("without-setpriv", &["other"]);
    let argv = |bin: &Path| {
        let pol = policy(project.path(), &env(&[("PATH", &bin.display().to_string())]));
        pol.wrap(Mechanism::Unshare, &pol.layout(), &["true".into()], project.path())
    };

    assert_eq!(argv(&with_bin)[..4], ["setpriv", "--pdeathsig", "KILL", "--"]);
    assert_eq!(argv(&without_bin)[0], "unshare");

    let layout = PathLayout {
        path: with_bin.display().to_string(),
    };
    assert!(layout.which("setpriv"));
    assert!(!layout.which("other"));
    assert!(!RealLayout.which("setpriv-w17e-not-installed"));
}

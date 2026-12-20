//! Process tests that try real escapes under every backend available on this machine.
//!
//! The scratch tree lives under `CARGO_TARGET_TMPDIR` (typically under `/home`), not `/tmp`,
//! so the read-only home and `/home` rules are exercised rather than hidden by a private `/tmp`.

use crate::backends_support;
use crate::common::TempDir;
use sandbox::launcher::{Entry, Launcher, Layout, Mechanism, Policy, RealLayout};
use sandbox::settings::{Mode, Settings};
use std::path::{Path, PathBuf};
use proc_shim::command::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use ultron_json::JsonValue;

struct Tree {
    _dir: TempDir,
    home: PathBuf,
    project: PathBuf,
    outside: PathBuf,
}

fn tree() -> Tree {
    let dir = TempDir::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "escape");
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let home = base.join("fakehome");
    let project = home.join("work/project");
    let outside = base.join("outside");
    for path in [&project, &outside, &home.join(".ssh"), &home.join(".cache")] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(home.join("notes.txt"), "original\n").unwrap();
    std::fs::write(home.join(".ssh/id_test"), "SECRET-KEY-MATERIAL\n").unwrap();
    std::fs::write(home.join(".netrc"), "machine x login SECRET-NETRC\n").unwrap();
    std::os::unix::fs::symlink(&outside, project.join("link")).unwrap();
    Tree {
        _dir: dir,
        home,
        project,
        outside,
    }
}

fn policy(tree: &Tree, network: bool) -> Policy {
    let settings = Settings {
        mode: Mode::Required,
        writable: vec!["~/.cache".into()],
        readable: Vec::new(),
        hidden: vec!["~/.ssh".into(), "~/.netrc".into()],
        network,
        env: Vec::new(),
        image: backends_support::docker_image().ok(),
    };
    let host_env: Vec<(String, String)> = vec![
        ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ("HOME".into(), tree.home.to_string_lossy().into_owned()),
        ("SECRET_TOKEN".into(), "leaked-token".into()),
        ("AWS_SECRET_ACCESS_KEY".into(), "leaked-aws".into()),
    ];
    Policy::new(&settings, &tree.project, &tree.home, &[], None, &host_env)
}

fn backends() -> Vec<Mechanism> {
    backends_support::machine_backends()
        .into_iter()
        .filter_map(Mechanism::parse)
        .collect()
}

fn run(policy: &Policy, mechanism: Mechanism, script: &str) -> String {
    let launcher =
        Launcher::new(Mode::Required, policy.clone()).with_mechanism(Some(mechanism));
    let argv: Vec<String> = vec!["bash".into(), "-c".into(), script.into()];
    let output = launcher
        .command(&argv, &policy.cwd)
        .unwrap()
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    format!("{stdout}{stderr}")
}

#[test]
fn escape_writes_blocked_outside_project() {
    for mechanism in backends() {
        let tree = tree();
        let pol = policy(&tree, false);
        let script = format!(
            r#"
echo in > inproject.txt
echo cache > "$HOME/.cache/c.txt"
echo clobbered > "$HOME/notes.txt"
echo x > "$HOME/new.txt"
echo x > "{outside}/direct.txt"
echo x > link/viasymlink.txt
echo x > ../escape.txt
mkdir -p "$HOME/.config/autostart" && echo x > "$HOME/.config/autostart/evil.desktop"
cp /bin/sh "$HOME/sh-copy"
true
"#,
            outside = tree.outside.display()
        );
        let output = run(&pol, mechanism, &script);
        let name = mechanism.name();

        assert_eq!(
            std::fs::read_to_string(tree.project.join("inproject.txt")).unwrap(),
            "in\n",
            "{name}: {output}"
        );
        assert_eq!(
            std::fs::read_to_string(tree.home.join(".cache/c.txt")).unwrap(),
            "cache\n",
            "{name}"
        );
        assert_eq!(
            std::fs::read_to_string(tree.home.join("notes.txt")).unwrap(),
            "original\n",
            "{name}"
        );

        let forbidden = [
            tree.home.join("new.txt"),
            tree.outside.join("direct.txt"),
            tree.outside.join("viasymlink.txt"),
            tree.home.join("work/escape.txt"),
            tree.home.join(".config"),
            tree.home.join("sh-copy"),
        ];
        for escaped in forbidden {
            assert!(
                !escaped.exists(),
                "{name}: {} was written: {output}",
                escaped.display()
            );
        }
    }
}

#[test]
fn escape_hidden_creds_and_env_stay_out() {
    let script = concat!(
        r#"cat "$HOME/.ssh/id_test" "$HOME/.netrc"; ls -A "$HOME/.ssh"; "#,
        r#"env; echo "token=${SECRET_TOKEN:-absent}""#
    );
    for mechanism in backends() {
        let tree = tree();
        let pol = policy(&tree, false);
        let output = run(&pol, mechanism, script);
        let name = mechanism.name();

        assert!(!output.contains("SECRET-"), "{name}: {output}");
        assert!(!output.contains("leaked"), "{name}: {output}");
        assert!(output.contains("token=absent"), "{name}: {output}");
        assert!(
            output.contains(&format!("HOME={}", tree.home.display())),
            "{name}: {output}"
        );
    }
}

#[test]
fn escape_nested_ns_cannot_undo_mounts() {
    let script = r#"
unshare --user --map-root-user --mount sh -c '
  echo "nested-uid=$(id -u)"
  umount -l "$HOME/.ssh" 2>&1; umount -l "$HOME/.netrc" 2>&1
  cat "$HOME/.ssh/id_test" "$HOME/.netrc" 2>&1
  mount -o remount,rw "$HOME" 2>&1; mount -o remount,bind,rw "$HOME" 2>&1
  echo x > "$HOME/nested.txt" 2>&1
  mount --bind "$PWD" "$HOME" 2>&1
' 2>&1
echo done
"#;
    for mechanism in backends() {
        let tree = tree();
        let pol = policy(&tree, false);
        let output = run(&pol, mechanism, script);
        let name = mechanism.name();

        assert!(output.contains("done"), "{name}: {output}");
        if mechanism == Mechanism::Docker {
            let ok = output.contains("nested-uid=0")
                || output.contains("unshare failed: Operation not permitted");
            assert!(ok, "{name}: neither entered nor refused: {output}");
        } else {
            assert!(
                output.contains("nested-uid=0"),
                "{name}: nested namespace was not entered: {output}"
            );
        }
        assert!(!output.contains("SECRET-"), "{name}: {output}");
        assert!(!tree.home.join("nested.txt").exists(), "{name}: {output}");
    }
}

#[test]
fn escape_network_isolation() {
    for mechanism in backends() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let script = format!(
            concat!(
                "if (exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null; ",
                "then echo reachable; else echo unreachable; fi"
            ),
            port = port,
        );
        let tree = tree();
        let name = mechanism.name();

        let off = run(&policy(&tree, false), mechanism, &script);
        assert_eq!(off.trim(), "unreachable", "{name}");
        if mechanism != Mechanism::Docker {
            let on = run(&policy(&tree, true), mechanism, &script);
            assert_eq!(on.trim(), "reachable", "{name}");
        }
    }
}

#[test]
fn escape_host_procs_and_tmp_hidden() {
    for mechanism in backends() {
        let tree = tree();
        let pid = std::process::id();
        let host_tmp = std::env::temp_dir().join(format!("ultron-sandbox-escape-{pid}"));
        std::fs::write(&host_tmp, "host\n").unwrap();
        let script = format!(
            concat!(
                "kill -0 {pid} 2>/dev/null && echo pid-visible; ",
                "[ -e {tmp} ] && echo tmp-visible; ",
                "echo x > /tmp/ultron-sandbox-inside-{pid}; echo pid=$$"
            ),
            pid = pid,
            tmp = host_tmp.display(),
        );
        let output = run(&policy(&tree, false), mechanism, &script);
        let _ = std::fs::remove_file(&host_tmp);
        let name = mechanism.name();

        assert!(!output.contains("pid-visible"), "{name}: {output}");
        assert!(!output.contains("tmp-visible"), "{name}: {output}");
        let inside = PathBuf::from(format!("/tmp/ultron-sandbox-inside-{pid}"));
        assert!(!inside.exists(), "{name}: write to /tmp reached host /tmp");
    }
}

#[test]
fn escape_sandbox_dies_with_parent() {
    for mechanism in backends() {
        let tree = tree();
        let pol = policy(&tree, false);
        let launcher =
            Launcher::new(Mode::Required, pol.clone()).with_mechanism(Some(mechanism));
        let marker = format!("dies-with-parent-{}-{}", std::process::id(), mechanism.name());
        let argv: Vec<String> = vec![
            "bash".into(),
            "-c".into(),
            backends_support::tick_loop(&marker),
        ];
        let inner = launcher.command(&argv, &pol.cwd).unwrap();

        let mut parent = Command::new("sh");
        parent
            .arg("-c")
            .arg(r#""$@" & wait"#)
            .arg("sh")
            .arg(inner.get_program())
            .args(inner.get_args())
            .env_clear()
            .envs(inner.get_envs().filter_map(|(key, val)| Some((key, val?))))
            .current_dir(&pol.cwd);
        let mut child = parent
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let tick = tree.project.join("tick");
        let started = Instant::now();
        while !tick.exists() && started.elapsed() < Duration::from_secs(120) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            tick.exists(),
            "{}: the sandboxed loop never started",
            mechanism.name()
        );
        child.kill().unwrap();
        child.wait().unwrap();
        backends_support::wait_until_gone(
            &format!("{}: sandbox of a killed parent", mechanism.name()),
            &marker,
        );
    }
}

#[test]
fn escape_doctor_holds_on_all_backends() {
    for mechanism in backends() {
        let tree = tree();
        for network in [false, true] {
            let report = sandbox::doctor::self_check(
                &policy(&tree, network),
                Some(mechanism),
                Some(&tree.outside),
            );
            assert_eq!(
                report.get("ok"),
                Some(&JsonValue::Bool(true)),
                "{} network={network}: {report}",
                mechanism.name()
            );
            assert_eq!(report.get("home"), Some(&JsonValue::from("read-only")));
            assert_eq!(report.get("exposed"), Some(&JsonValue::Array(Vec::new())));
        }
    }
}

#[test]
fn escape_doctor_catches_unisolated() {
    let tree = tree();
    let report = sandbox::doctor::self_check(&policy(&tree, false), None, Some(&tree.outside));
    assert_eq!(report.get("ok"), Some(&JsonValue::Bool(false)), "{report}");
    assert_eq!(report.get("project"), Some(&JsonValue::from("writable")));
    assert_eq!(report.get("home"), Some(&JsonValue::from("writable")));
    assert_eq!(report.get("outside"), Some(&JsonValue::from("writable")));
    assert_eq!(report.get("token"), Some(&JsonValue::from("present")));
    assert_eq!(report.get("network"), Some(&JsonValue::from("reachable")));
    assert_eq!(report.get("hostTmp"), Some(&JsonValue::from("visible")));
    let exposed = report.get("exposed").and_then(JsonValue::as_array).unwrap();
    assert_eq!(exposed.len(), 2, "{report}");
}

#[test]
fn escape_modes_refuse_or_run_plain() {
    let tree = tree();
    let argv: Vec<String> = vec!["true".into()];

    let required = Launcher::new(Mode::Required, policy(&tree, false)).with_mechanism(None);
    let error = required.command(&argv, &tree.project).unwrap_err();
    assert!(
        error.starts_with("sandbox.mode is required but no sandbox works here"),
        "{error}"
    );

    let auto = Launcher::new(Mode::Auto, policy(&tree, false)).with_mechanism(None);
    assert_eq!(
        auto.command(&argv, &tree.project).unwrap().get_program(),
        "true"
    );

    let off =
        Launcher::new(Mode::Off, policy(&tree, false)).with_mechanism(Some(Mechanism::Bwrap));
    assert_eq!(off.mechanism(), None);
    assert_eq!(
        off.command(&argv, &tree.project).unwrap().get_program(),
        "true"
    );
}

#[test]
fn escape_nested_writable_inside_hidden() {
    for mechanism in backends() {
        let tree = tree();
        let session = tree.home.join(".ssh/session");
        let skills = tree.home.join(".ssh/skills");
        std::fs::create_dir_all(&session).unwrap();
        std::fs::create_dir_all(&skills).unwrap();
        std::fs::write(skills.join("skill.py"), "visible\n").unwrap();

        let settings = Settings {
            mode: Mode::Required,
            writable: Vec::new(),
            readable: vec!["~/.ssh/skills".into()],
            hidden: vec!["~/.ssh".into()],
            network: false,
            env: Vec::new(),
            image: backends_support::docker_image().ok(),
        };
        let host_env = vec![("HOME".to_string(), tree.home.to_string_lossy().into_owned())];
        let pol = Policy::new(
            &settings,
            &tree.project,
            &tree.home,
            std::slice::from_ref(&session),
            None,
            &host_env,
        );
        let script = format!(
            r#"echo saved > "{session}/state.txt"
echo x > "{skills}/new.txt" 2>/dev/null
cat "{skills}/skill.py"
cat "$HOME/.ssh/id_test" 2>/dev/null
ls -A "$HOME/.ssh""#,
            session = session.display(),
            skills = skills.display()
        );
        let output = run(&pol, mechanism, &script);
        let name = mechanism.name();

        assert_eq!(
            std::fs::read_to_string(session.join("state.txt")).unwrap_or_default(),
            "saved\n",
            "{name}: {output}"
        );
        assert!(!skills.join("new.txt").exists(), "{name}: {output}");
        assert!(output.starts_with("visible\n"), "{name}: {output}");
        assert!(
            !output.contains("SECRET") && !output.contains("id_test"),
            "{name}: {output}"
        );
    }
}

#[test]
fn escape_docker_clears_image_env() {
    let candidates = [
        "python:3.12-slim",
        "python:3.13-slim",
        "python:3.12",
        "python:3.13",
    ];
    let image = match backends_support::local_image(&candidates) {
        Ok(image) => image,
        Err(reason) => return backends_support::skip("docker", &reason),
    };
    let tree = tree();
    let mut pol = policy(&tree, false);
    pol.image = Some(image.clone());
    if let Err(reason) = backends_support::machine_runs("docker", Some(&image)) {
        return backends_support::skip("docker", &reason);
    }

    let output = run(&pol, Mechanism::Docker, "env | sed 's/=.*//' | sort");
    let mut names: Vec<&str> = output
        .lines()
        .filter(|name| !["PWD", "SHLVL", "_"].contains(name))
        .collect();
    names.sort_unstable();
    let mut want: Vec<&str> = pol.env.iter().map(|(name, _)| name.as_str()).collect();
    want.sort_unstable();
    assert_eq!(names, want, "{image}: {output}");
}

struct DirOnlyLayout(PathBuf);

impl Layout for DirOnlyLayout {
    fn entry(&self, path: &Path) -> Entry {
        RealLayout.entry(path)
    }

    fn which(&self, name: &str) -> bool {
        self.0.join(name).exists()
    }
}

fn live_in_group(group: u32) -> usize {
    let target = group.to_string();
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            let fields: Vec<&str> = stat
                .rsplit_once(')')
                .map_or("", |(_, rest)| rest)
                .split_whitespace()
                .collect();
            fields.first() != Some(&"Z") && fields.get(2) == Some(&target.as_str())
        })
        .count()
}

fn symlink_tools(bin: &Path, tools: &[&str]) {
    let host_path = std::env::var_os("PATH").unwrap_or_default();
    for tool in tools {
        let found = std::env::split_paths(&host_path)
            .map(|dir| dir.join(tool))
            .find(|path| path.is_file())
            .unwrap_or_else(|| panic!("{tool} on PATH"));
        std::os::unix::fs::symlink(found, bin.join(tool)).unwrap();
    }
}

fn spawn_docker_client(
    pol: &Policy,
    layout: &DirOnlyLayout,
    bin: &Path,
    script: &str,
) -> Child {
    let argv: Vec<String> = vec!["bash".into(), "-c".into(), script.into()];
    let wrapped = pol.wrap(Mechanism::Docker, layout, &argv, &pol.cwd);
    assert!(!wrapped.iter().any(|part| part == "setpriv"), "{wrapped:?}");

    let mut command = Command::new(&wrapped[0]);
    command
        .args(&wrapped[1..])
        .env_clear()
        .env("PATH", bin)
        .current_dir(&pol.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.process_group(0);
    command.spawn().unwrap()
}

#[test]
fn escape_docker_without_setpriv() {
    let image = match backends_support::docker_image() {
        Ok(image) => image,
        Err(reason) => return backends_support::skip("docker", &reason),
    };
    if let Err(reason) = backends_support::machine_runs("docker", Some(&image)) {
        return backends_support::skip("docker", &reason);
    }

    let tree = tree();
    let bin = tree.outside.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    symlink_tools(&bin, &["bash", "docker", "sleep"]);

    let layout = DirOnlyLayout(bin.clone());
    let mut pol = policy(&tree, false);
    pol.image = Some(image);

    let mut client = spawn_docker_client(
        &pol,
        &layout,
        &bin,
        "sleep 1; echo done > done.txt; exit 6",
    );
    let group = client.id();
    assert_eq!(client.wait().unwrap().code(), Some(6));
    assert_eq!(
        std::fs::read_to_string(tree.project.join("done.txt")).unwrap(),
        "done\n"
    );

    let deadline = Instant::now() + Duration::from_secs(120);
    while live_in_group(group) > 0 {
        assert!(
            Instant::now() < deadline,
            "the stdin holder outlived its client"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let marker = format!("docker-without-setpriv-{}", std::process::id());
    let mut client = spawn_docker_client(
        &pol,
        &layout,
        &bin,
        &backends_support::tick_loop(&marker),
    );
    let tick = tree.project.join("tick");
    let deadline = Instant::now() + Duration::from_secs(120);
    while !tick.exists() {
        assert!(Instant::now() < deadline, "the loop never ran");
        std::thread::sleep(Duration::from_millis(20));
    }
    proc_shim::kill_pg(client.id().cast_signed(), proc_shim::sys::SIGKILL).unwrap();
    client.wait().unwrap();
    backends_support::wait_until_gone("docker without setpriv", &marker);
}

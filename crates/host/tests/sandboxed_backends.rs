//! Host shell commands under every sandbox backend that works on this machine.

use crate::backends_support;
use crate::common::{TempDir, field, json_obj};
use host::{AllowAll, Host};
use kernel::{HostHandler, Signal};
use sandbox::launcher::Mechanism;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use ultron_json::JsonValue;

const HANG: Duration = Duration::from_secs(120);

struct Tree {
    _dir: TempDir,
    home: PathBuf,
    project: PathBuf,
}

fn tree() -> Tree {
    let tmp_root = option_env!("CARGO_TARGET_TMPDIR")
        .map(Path::new)
        .unwrap_or_else(|| Path::new("/tmp"));
    let dir = TempDir::in_dir(tmp_root, "host-backends");
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let home = base.join("home");
    let project = home.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(home.join(".ssh/id_test"), "SECRET-KEY\n").unwrap();
    std::fs::write(home.join("notes.txt"), "original\n").unwrap();
    Tree {
        _dir: dir,
        home,
        project,
    }
}

fn settings(network: bool) -> JsonValue {
    json_obj([(
        "sandbox",
        json_obj([
            ("mode", JsonValue::from("required")),
            ("network", JsonValue::from(network)),
            (
                "image",
                backends_support::docker_image()
                    .ok()
                    .map_or(JsonValue::Null, JsonValue::from),
            ),
        ]),
    )])
}

fn build_host(tree: &Tree, mechanism: Mechanism, network: bool) -> Host {
    let host = Host::new(
        &tree.project,
        tree.project.join(".jobs"),
        &tree.project,
        Box::new(AllowAll),
    )
    .sandboxed_with_mechanism(&settings(network), &tree.home, None, Some(mechanism));
    assert_eq!(host.launcher().unwrap().mechanism(), Some(mechanism));
    host
}

fn backends() -> Vec<Mechanism> {
    backends_support::machine_backends()
        .into_iter()
        .filter_map(Mechanism::parse)
        .collect()
}

fn call(host: &Host, kind: &str, payload: JsonValue) -> JsonValue {
    let JsonValue::Object(payload) = payload else {
        unreachable!()
    };
    host.handle(kind, payload, &Signal::new())
        .unwrap_or_else(|error| panic!("{kind}: {error}"))
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + HANG;
    while !condition() {
        assert!(Instant::now() < deadline, "hang guard: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn allowed(name: &str) -> bool {
    sandbox::settings::DEFAULT_ENV.contains(&name)
        || name.starts_with("LC_")
        || ["TMPDIR", "PWD", "OLDPWD", "SHLVL", "_", "HOSTNAME"].contains(&name)
}

#[test]
fn backends_bash_keeps_policy() {
    for mechanism in backends() {
        let name = mechanism.name();
        let tree = tree();
        let host_tmp =
            std::env::temp_dir().join(format!("ultron-host-backends-{}-{name}", std::process::id()));
        std::fs::write(&host_tmp, "host\n").unwrap();
        let inside_tmp = format!("/tmp/ultron-host-backends-inside-{}-{name}", std::process::id());
        let command = format!(
            r#"echo in > in.txt
echo x > {home}/notes.txt
echo x > {home}/new.txt
cat {home}/.ssh/id_test 2>/dev/null
ls -A {home}/.ssh
[ -e {host_tmp} ] && echo host-tmp-visible
echo inside > {inside_tmp} && echo tmp-writable
echo "ENV-NAMES $(env | sed 's/=.*//' | tr '\n' ' ')"
exit 3"#,
            host_tmp = host_tmp.display(),
            home = tree.home.display(),
        );
        let result = call(
            &build_host(&tree, mechanism, false),
            "bash",
            json_obj([("command", JsonValue::from(command))]),
        );
        let _ = std::fs::remove_file(&host_tmp);
        let output = field(&result, "output").as_str().unwrap();
        assert_eq!(field(&result, "exit_code").as_i64(), Some(3), "{name}: {result}");
        assert_eq!(
            std::fs::read_to_string(tree.project.join("in.txt")).unwrap_or_default(),
            "in\n",
            "{name}: {output}"
        );
        assert_eq!(
            std::fs::read_to_string(tree.home.join("notes.txt")).unwrap(),
            "original\n",
            "{name}"
        );
        assert!(!tree.home.join("new.txt").exists(), "{name}: {output}");
        assert!(
            !output.contains("SECRET") && !output.contains("id_test"),
            "{name}: {output}"
        );
        assert!(!output.contains("host-tmp-visible"), "{name}: {output}");
        assert!(
            output.contains("tmp-writable"),
            "{name}: /tmp is not usable inside: {output}"
        );
        assert!(
            !Path::new(&inside_tmp).exists(),
            "{name}: a write to /tmp reached the host's /tmp"
        );
        let names = output
            .lines()
            .find_map(|line| line.strip_prefix("ENV-NAMES "))
            .unwrap_or_else(|| panic!("{name}: {output}"));
        for variable in names.split_whitespace() {
            assert!(
                allowed(variable),
                "{name}: {variable} passed the allowlist: {names}"
            );
        }
        assert!(
            names.split_whitespace().any(|var| var == "HOME"),
            "{name}: {names}"
        );
    }
}

#[test]
fn backends_network_follows_setting() {
    for mechanism in backends() {
        let name = mechanism.name();
        let tree = tree();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let command = format!(
            concat!(
                "if (exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null; ",
                "then echo reachable; else echo unreachable; fi"
            ),
            port = port,
        );
        let off = call(
            &build_host(&tree, mechanism, false),
            "bash",
            json_obj([("command", JsonValue::from(command.as_str()))]),
        );
        assert_eq!(
            field(&off, "output").as_str().unwrap().trim(),
            "unreachable",
            "{name}: {off}"
        );
        if mechanism != Mechanism::Docker {
            let on = call(
                &build_host(&tree, mechanism, true),
                "bash",
                json_obj([("command", JsonValue::from(command.as_str()))]),
            );
            assert_eq!(
                field(&on, "output").as_str().unwrap().trim(),
                "reachable",
                "{name}: {on}"
            );
        }
    }
}

#[test]
fn backends_jobs_keep_policy() {
    for mechanism in backends() {
        let name = mechanism.name();
        let tree = tree();
        let host = build_host(&tree, mechanism, false);
        let job_cmd = concat!(
            "sleep 1; echo job > job.txt; ",
            "(echo x > ../job-out.txt) 2>/dev/null && echo escaped || echo blocked; exit 4"
        );
        let job = call(
            &host,
            "shell.run",
            json_obj([
                ("command", JsonValue::from(job_cmd)),
                ("yield_after", JsonValue::from(0)),
            ]),
        );
        let done = call(
            &host,
            "shell.result",
            json_obj([("id", field(&job, "id").clone())]),
        );
        assert_eq!(
            (
                field(&done, "status").as_str(),
                field(&done, "exit_code").as_i64(),
                field(&done, "text").as_str(),
            ),
            (Some("completed"), Some(4), Some("blocked\n")),
            "{name}: {done}"
        );
        assert_eq!(
            std::fs::read_to_string(tree.project.join("job.txt")).unwrap(),
            "job\n",
            "{name}"
        );
        assert!(!tree.home.join("job-out.txt").exists(), "{name}");
    }
}

#[test]
fn backends_stopped_commands_stop() {
    for mechanism in backends() {
        let name = mechanism.name();
        let tree = tree();
        let host = build_host(&tree, mechanism, false);
        let tick = tree.project.join("tick");
        let marker = format!("stopped-commands-{}-{name}", std::process::id());
        let looping = backends_support::tick_loop(&marker);
        let mut timed_out = JsonValue::Null;
        for timeout in [2, 8, 30, 120] {
            timed_out = call(
                &host,
                "bash",
                json_obj([
                    ("command", JsonValue::from(looping.as_str())),
                    ("timeout", JsonValue::from(timeout)),
                ]),
            );
            assert_eq!(
                field(&timed_out, "timed_out").as_bool(),
                Some(true),
                "{name}: {timed_out}"
            );
            if tick.exists() {
                break;
            }
        }
        assert!(tick.exists(), "{name}: the loop never ran: {timed_out}");
        backends_support::wait_until_gone(&format!("{name} timed-out bash"), &marker);

        std::fs::remove_file(&tick).unwrap();
        let job = call(
            &host,
            "shell.run",
            json_obj([
                ("command", JsonValue::from(looping.as_str())),
                ("yield_after", JsonValue::from(0)),
            ]),
        );
        wait_for(&format!("{name}: the job's loop"), || tick.exists());
        let cancelled = call(
            &host,
            "shell.cancel",
            json_obj([("id", field(&job, "id").clone())]),
        );
        assert_eq!(
            field(&cancelled, "status").as_str(),
            Some("cancelled"),
            "{name}: {cancelled}"
        );
        backends_support::wait_until_gone(&format!("{name} cancelled job"), &marker);
    }
}

#[test]
fn backends_worktree_vars_reach_cmd() {
    for mechanism in backends()
        .into_iter()
        .filter(|mech| *mech != Mechanism::Docker)
    {
        let name = mechanism.name();
        let tree = tree();
        let worktree = vec![
            (
                kernel::env::WORKTREE_ENV.to_string(),
                tree.project.display().to_string(),
            ),
            (
                kernel::env::PARENT_REPO_ENV.to_string(),
                "/parent/repo".to_string(),
            ),
            (
                kernel::env::WORKTREE_BRANCH_ENV.to_string(),
                "ultron/s1/child".to_string(),
            ),
        ];
        let host = build_host(&tree, mechanism, false).with_env(worktree);
        let print =
            r#"printf '%s|%s|%s' "$ULTRON_WORKTREE" "$ULTRON_PARENT_REPO" "$ULTRON_WORKTREE_BRANCH""#;
        let expected = format!("{}|/parent/repo|ultron/s1/child", tree.project.display());
        let result = call(&host, "bash", json_obj([("command", JsonValue::from(print))]));
        assert_eq!(
            field(&result, "output").as_str(),
            Some(expected.as_str()),
            "{name}: {result}"
        );
        let job = call(
            &host,
            "shell.run",
            json_obj([
                ("command", JsonValue::from(print)),
                ("yield_after", JsonValue::from(0)),
            ]),
        );
        let done = call(
            &host,
            "shell.result",
            json_obj([("id", field(&job, "id").clone())]),
        );
        assert_eq!(
            field(&done, "text").as_str(),
            Some(expected.as_str()),
            "{name}: {done}"
        );
    }
}

#[test]
fn sandboxed_argv_sets_vars() {
    let argv = vec!["bash".to_string(), "-c".into(), "echo hi".into()];
    assert_eq!(host::sandboxed_argv(argv.clone(), &[]), argv);
    let env = [
        (kernel::env::WORKTREE_ENV.to_string(), "/w t".to_string()),
        ("PWD".to_string(), "/w t".to_string()),
    ];
    assert_eq!(
        host::sandboxed_argv(argv, &env),
        [
            "env",
            "ULTRON_WORKTREE=/w t",
            "PWD=/w t",
            "bash",
            "-c",
            "echo hi"
        ]
    );
}

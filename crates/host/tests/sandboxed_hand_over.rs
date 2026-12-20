//! Sandboxed shell jobs survive their worker, as unsandboxed ones do.
#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

#[path = "../../sandbox/tests/backends_support/mod.rs"]
mod backends_support;
mod common;

use common::{TempDir, field, json_obj, parse_json};
use host::{AllowAll, Host};
use kernel::store::FileDocumentStore;
use kernel::{HostHandler, Signal};
use sandbox::launcher::Mechanism;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use ultron_json::JsonValue;

const CHILD: &str = "ULTRON_HOST_SANDBOXED_HAND_OVER_CHILD";
const CHILD_MECHANISM: &str = "ULTRON_HOST_SANDBOXED_HAND_OVER_MECHANISM";
const HANG: Duration = Duration::from_secs(120);

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + HANG;
    while !condition() {
        assert!(Instant::now() < deadline, "hang guard: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn call(host: &Host, kind: &str, payload: JsonValue) -> JsonValue {
    let JsonValue::Object(payload) = payload else {
        unreachable!()
    };
    host.handle(kind, payload, &Signal::new())
        .unwrap_or_else(|error| panic!("{kind}: {error}"))
}

fn alive(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        !stat
            .rsplit(')')
            .next()
            .unwrap_or("")
            .trim_start()
            .starts_with('Z')
    })
}

fn host_in(base: &Path, mechanism: Mechanism) -> Host {
    let (home, project) = (base.join("home"), base.join("home/project"));
    let settings = json_obj([(
        "sandbox",
        json_obj([
            ("mode", JsonValue::from("required")),
            ("network", JsonValue::from(false)),
            (
                "image",
                backends_support::docker_image()
                    .ok()
                    .map_or(JsonValue::Null, JsonValue::from),
            ),
        ]),
    )]);
    Host::new(&project, project.join(".jobs"), &project, Box::new(AllowAll))
        .sandboxed_with_mechanism(&settings, &home, None, Some(mechanism))
        .with_journal(Arc::new(FileDocumentStore::new(base.join("jobs.json"))))
        .expect("journal")
}

fn child(base: &Path) -> ! {
    let mechanism = std::env::var(CHILD_MECHANISM)
        .ok()
        .and_then(|name| Mechanism::parse(&name))
        .unwrap();
    let host = host_in(base, mechanism);
    let escape = base.join("home/escaped").display().to_string();
    let command = format!(
        concat!(
            "echo before; (echo x > {escape}) 2>/dev/null && echo escaped || echo blocked; ",
            "while [ ! -e go ]; do sleep 0.05; done; echo after"
        ),
        escape = escape,
    );
    let job = call(
        &host,
        "shell.run",
        json_obj([
            ("command", JsonValue::from(command)),
            ("yield_after", JsonValue::from(0)),
        ]),
    );
    let id = field(&job, "id").as_str().unwrap().to_string();
    let raw = base.join("home/project/.jobs").join(format!("{id}.out"));
    wait_for("the job's first lines", || {
        std::fs::read_to_string(&raw).is_ok_and(|text| text.lines().count() >= 2)
    });
    std::fs::write(
        base.join("ready.tmp"),
        json_obj([("id", JsonValue::from(id))]).to_string(),
    )
    .unwrap();
    std::fs::rename(base.join("ready.tmp"), base.join("ready.json")).unwrap();
    loop {
        std::thread::park();
    }
}

#[test]
fn sandboxed_job_survives_worker() {
    if let Some(dir) = std::env::var_os(CHILD) {
        child(&PathBuf::from(dir));
    }
    let tmp_root = option_env!("CARGO_TARGET_TMPDIR")
        .map(Path::new)
        .unwrap_or_else(|| Path::new("/tmp"));
    for mechanism in backends_support::machine_backends()
        .into_iter()
        .filter_map(Mechanism::parse)
    {
        let temp = TempDir::in_dir(tmp_root, "host-hand-over");
        let base = temp.path().canonicalize().unwrap();
        std::fs::create_dir_all(base.join("home/project")).unwrap();
        hand_over(&base, mechanism);
    }
}

fn hand_over(base: &Path, mechanism: Mechanism) {
    let name = mechanism.name();
    let mut worker = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "sandboxed_job_survives_worker",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, base)
        .env(CHILD_MECHANISM, name)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_for("the child's job", || base.join("ready.json").exists());
    worker.kill().unwrap();
    worker.wait().unwrap();

    let ready = parse_json(&std::fs::read_to_string(base.join("ready.json")).unwrap());
    let id = field(&ready, "id").as_str().unwrap().to_string();
    let journal = parse_json(&std::fs::read_to_string(base.join("jobs.json")).unwrap());
    let record = field(&journal, "jobs")
        .as_array()
        .unwrap()
        .iter()
        .find(|job| field(job, "id").as_str() == Some(id.as_str()))
        .cloned()
        .unwrap();
    let pid = field(&record, "pid").as_i64().unwrap() as i32;
    assert!(alive(pid), "{name}: the sandboxed job died with its worker");

    let host = host_in(base, mechanism);
    let got = call(
        &host,
        "shell.get",
        json_obj([("id", JsonValue::from(id.as_str()))]),
    );
    assert_eq!(
        (
            field(&got, "status").as_str(),
            field(&got, "running").as_bool(),
        ),
        (Some("running"), Some(true)),
        "{name}: {got}"
    );
    std::fs::write(base.join("home/project/go"), "").unwrap();
    let done = call(
        &host,
        "shell.result",
        json_obj([("id", JsonValue::from(id.as_str()))]),
    );
    assert_eq!(
        (
            field(&done, "status").as_str(),
            field(&done, "ok").as_bool(),
            field(&done, "exit_code").as_i64(),
            field(&done, "text").as_str(),
        ),
        (
            Some("completed"),
            Some(true),
            Some(0),
            Some("before\nblocked\nafter\n"),
        ),
        "{name}: {done}"
    );
    assert!(!base.join("home/escaped").exists(), "{name}");
    wait_for("the job's process to go", || !alive(pid));

    let marker = format!("hand-over-marker-{}-{name}", std::process::id());
    let job = call(
        &host,
        "shell.run",
        json_obj([
            (
                "command",
                JsonValue::from(format!("echo {marker}; while true; do sleep 0.05; done")),
            ),
            ("yield_after", JsonValue::from(0)),
        ]),
    );
    let id = field(&job, "id").as_str().unwrap().to_string();
    wait_for("the second job's process", || {
        !backends_support::processes_with(&marker).is_empty()
    });
    let cancelled = call(
        &host,
        "shell.cancel",
        json_obj([("id", JsonValue::from(id.as_str()))]),
    );
    assert_eq!(
        field(&cancelled, "status").as_str(),
        Some("cancelled"),
        "{name}: {cancelled}"
    );
    wait_for("every process of the cancelled sandbox to go", || {
        backends_support::processes_with(&marker).is_empty()
    });
}

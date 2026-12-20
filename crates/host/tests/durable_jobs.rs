//! Durable shell jobs across a killed worker.
#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

mod common;

use common::{field, json_arr, json_obj, parse_json, tempdir};
use host::{AllowAll, Host};
use kernel::store::FileDocumentStore;
use kernel::{HostHandler, Signal};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use ultron_json::JsonValue;

const CHILD: &str = "ULTRON_HOST_DURABLE_JOBS_CHILD";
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

fn host_in(dir: &Path) -> Host {
    Host::new(dir, dir.join(".jobs"), dir, Box::new(AllowAll))
        .with_journal(Arc::new(FileDocumentStore::new(dir.join("jobs.json"))))
        .expect("journal")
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

fn child(dir: &Path) -> ! {
    let host = host_in(dir);
    let start = |command: &str| {
        let reply = call(
            &host,
            "shell.run",
            json_obj([
                ("command", JsonValue::from(command)),
                ("yield_after", JsonValue::from(0)),
            ]),
        );
        field(&reply, "id").as_str().unwrap().to_string()
    };
    let done = start("echo kept");
    call(
        &host,
        "shell.result",
        json_obj([("id", JsonValue::from(done.as_str()))]),
    );
    let running_cmd = concat!(
        "echo before; i=0; while [ ! -e go ] && [ $i -lt 2400 ]; ",
        "do sleep 0.05; i=$((i+1)); done; echo after"
    );
    let running = start(running_cmd);
    let exited_cmd = concat!(
        "echo partial; i=0; while [ ! -e stop-exited ] && [ $i -lt 2400 ]; ",
        "do sleep 0.05; i=$((i+1)); done; exit 3"
    );
    let exited = start(exited_cmd);
    let lost =
        start("echo lost-partial; i=0; while [ $i -lt 2400 ]; do sleep 0.05; i=$((i+1)); done");
    for id in [&running, &exited, &lost] {
        let raw = dir.join(".jobs").join(format!("{id}.out"));
        wait_for("first line", || {
            std::fs::read_to_string(&raw).is_ok_and(|text| text.ends_with('\n'))
        });
    }
    let ready = json_obj([
        ("done", JsonValue::from(done)),
        ("running", JsonValue::from(running)),
        ("exited", JsonValue::from(exited)),
        ("lost", JsonValue::from(lost)),
    ]);
    std::fs::write(dir.join("ready.tmp"), ready.to_string()).unwrap();
    std::fs::rename(dir.join("ready.tmp"), dir.join("ready.json")).unwrap();
    loop {
        std::thread::park();
    }
}

fn spawn_child(test: &str, dir: &Path) -> std::process::Child {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD, dir)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

fn journal_record(dir: &Path, id: &str) -> JsonValue {
    let journal = parse_json(&std::fs::read_to_string(dir.join("jobs.json")).unwrap());
    field(&journal, "jobs")
        .as_array()
        .unwrap()
        .iter()
        .find(|job| field(job, "id").as_str() == Some(id))
        .cloned()
        .unwrap()
}

fn subset(actual: &JsonValue, expected: &JsonValue) {
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(field(actual, key), value, "{key} of {actual}");
    }
}

#[test]
fn durable_jobs_after_worker_kill() {
    if let Some(dir) = std::env::var_os(CHILD) {
        child(&PathBuf::from(dir));
    }
    let temp = tempdir();
    let dir = temp.path().canonicalize().unwrap();
    let mut worker = spawn_child("durable_jobs_after_worker_kill", &dir);
    wait_for("the child's jobs", || dir.join("ready.json").exists());
    worker.kill().unwrap();
    worker.wait().unwrap();

    let ids = parse_json(&std::fs::read_to_string(dir.join("ready.json")).unwrap());
    let id = |name: &str| field(&ids, name).as_str().unwrap().to_string();
    for name in ["running", "exited", "lost"] {
        assert_eq!(
            field(&journal_record(&dir, &id(name)), "status").as_str(),
            Some("running"),
            "{name}"
        );
    }

    std::fs::write(dir.join("stop-exited"), "").unwrap();
    let exit_file = dir.join(".jobs").join(format!("{}.exit", id("exited")));
    wait_for("the exited job's status", || {
        std::fs::read_to_string(&exit_file).is_ok_and(|text| text.ends_with('\n'))
    });
    let lost_pid = field(&journal_record(&dir, &id("lost")), "pid")
        .as_i64()
        .unwrap() as i32;
    kernel::kill_command_group(lost_pid);
    wait_for("the lost job's process to go", || !alive(lost_pid));

    let host = host_in(&dir);
    let get = |name: &str| {
        call(
            &host,
            "shell.get",
            json_obj([("id", JsonValue::from(id(name)))]),
        )
    };
    subset(
        &get("done"),
        &json_obj([
            ("status", JsonValue::from("completed")),
            ("running", JsonValue::from(false)),
            ("ok", JsonValue::from(true)),
            ("exit_code", JsonValue::from(0)),
            ("text", JsonValue::from("kept\n")),
        ]),
    );
    subset(
        &get("running"),
        &json_obj([
            ("status", JsonValue::from("running")),
            ("running", JsonValue::from(true)),
            ("exit_code", JsonValue::Null),
        ]),
    );
    subset(
        &get("exited"),
        &json_obj([
            ("status", JsonValue::from("completed")),
            ("running", JsonValue::from(false)),
            ("ok", JsonValue::from(false)),
            ("exit_code", JsonValue::from(3)),
            ("text", JsonValue::from("partial\n")),
            ("error", JsonValue::Null),
        ]),
    );
    subset(
        &get("lost"),
        &json_obj([
            ("status", JsonValue::from("lost")),
            ("running", JsonValue::from(false)),
            ("ok", JsonValue::from(false)),
            ("exit_code", JsonValue::Null),
            ("text", JsonValue::from("lost-partial\n")),
            (
                "error",
                JsonValue::from(
                    "its process ended while no Ultron worker was running; the exit status is unknown",
                ),
            ),
        ]),
    );
    assert_eq!(
        field(&journal_record(&dir, &id("exited")), "status").as_str(),
        Some("completed")
    );
    assert_eq!(
        field(&journal_record(&dir, &id("lost")), "status").as_str(),
        Some("lost")
    );
    assert_eq!(
        field(&journal_record(&dir, &id("running")), "status").as_str(),
        Some("running")
    );

    std::fs::write(dir.join("go"), "").unwrap();
    subset(
        &call(
            &host,
            "shell.result",
            json_obj([("id", JsonValue::from(id("running")))]),
        ),
        &json_obj([
            ("status", JsonValue::from("completed")),
            ("ok", JsonValue::from(true)),
            ("exit_code", JsonValue::from(0)),
            ("text", JsonValue::from("before\nafter\n")),
        ]),
    );
    assert_eq!(
        field(&journal_record(&dir, &id("running")), "status").as_str(),
        Some("completed")
    );
    let listed = call(&host, "shell.list", json_obj([]));
    let statuses: Vec<_> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|job| field(job, "status").as_str().unwrap().to_string())
        .collect();
    assert_eq!(statuses, ["lost", "completed", "completed", "completed"]);
}

#[test]
fn release_hands_jobs_to_next_owner() {
    let temp = tempdir();
    let dir = temp.path().canonicalize().unwrap();
    let first = host_in(&dir);
    let wait_cmd = concat!(
        "i=0; while [ ! -e go ] && [ $i -lt 2400 ]; ",
        "do sleep 0.05; i=$((i+1)); done; echo handed"
    );
    let started = call(
        &first,
        "shell.run",
        json_obj([
            ("command", JsonValue::from(wait_cmd)),
            ("yield_after", JsonValue::from(0)),
        ]),
    );
    let id = field(&started, "id").as_str().unwrap().to_string();
    let pid = field(&journal_record(&dir, &id), "pid").as_i64().unwrap() as i32;
    first.release_jobs();
    drop(first);
    assert!(alive(pid), "a released job keeps running");

    let second = host_in(&dir);
    let got = call(
        &second,
        "shell.get",
        json_obj([("id", JsonValue::from(id.as_str()))]),
    );
    assert_eq!(field(&got, "status").as_str(), Some("running"));
    std::fs::write(dir.join("go"), "").unwrap();
    subset(
        &call(
            &second,
            "shell.result",
            json_obj([("id", JsonValue::from(id.as_str()))]),
        ),
        &json_obj([
            ("status", JsonValue::from("completed")),
            ("exit_code", JsonValue::from(0)),
            ("text", JsonValue::from("handed\n")),
        ]),
    );

    let stopped_reply = call(
        &second,
        "shell.run",
        json_obj([
            (
                "command",
                JsonValue::from("i=0; while [ $i -lt 2400 ]; do sleep 0.05; i=$((i+1)); done"),
            ),
            ("yield_after", JsonValue::from(0)),
        ]),
    );
    let stopped = field(&stopped_reply, "id").as_str().unwrap().to_string();
    let pid = field(&journal_record(&dir, &stopped), "pid")
        .as_i64()
        .unwrap() as i32;
    drop(second);
    assert!(!alive(pid), "dropping the host stops its jobs");
    assert_eq!(
        field(&journal_record(&dir, &stopped), "status").as_str(),
        Some("cancelled")
    );
}

#[test]
fn release_wakes_waiters_and_cancels() {
    let temp = tempdir();
    let dir = temp.path().canonicalize().unwrap();
    let first = Arc::new(host_in(&dir));
    let wait_cmd = concat!(
        "i=0; while [ ! -e go ] && [ $i -lt 2400 ]; ",
        "do sleep 0.05; i=$((i+1)); done; echo handed"
    );
    let started = call(
        &first,
        "shell.run",
        json_obj([
            ("command", JsonValue::from(wait_cmd)),
            ("yield_after", JsonValue::from(0)),
        ]),
    );
    let id = field(&started, "id").as_str().unwrap().to_string();

    let returns = |what: &str, work: Box<dyn FnOnce() -> JsonValue + Send>| {
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sent.send(work());
        });
        received
            .recv_timeout(HANG)
            .unwrap_or_else(|_| panic!("hang guard: {what}"))
    };
    let (waiting, waited) = std::sync::mpsc::channel();
    let (host, job) = (first.clone(), id.clone());
    std::thread::spawn(move || {
        let _ = waiting.send(call(
            &host,
            "shell.result",
            json_obj([("id", JsonValue::from(job))]),
        ));
    });
    first.release_jobs();
    let woken = waited
        .recv_timeout(HANG)
        .expect("hang guard: the waiter wakes on release");
    assert_eq!(field(&woken, "status").as_str(), Some("running"));

    let (host, job) = (first.clone(), id.clone());
    let cancelled = returns(
        "a cancel after the release",
        Box::new(move || {
            call(
                &host,
                "shell.cancel",
                json_obj([("id", JsonValue::from(job))]),
            )
        }),
    );
    assert_eq!(field(&cancelled, "status").as_str(), Some("running"));

    let host = first.clone();
    returns(
        "stopping the jobs after the release",
        Box::new(move || {
            host.stop_jobs();
            JsonValue::Null
        }),
    );
    drop(first);

    let second = host_in(&dir);
    let got = call(
        &second,
        "shell.get",
        json_obj([("id", JsonValue::from(id.as_str()))]),
    );
    assert_eq!(field(&got, "status").as_str(), Some("running"));
    std::fs::write(dir.join("go"), "").unwrap();
    subset(
        &call(
            &second,
            "shell.result",
            json_obj([("id", JsonValue::from(id.as_str()))]),
        ),
        &json_obj([
            ("status", JsonValue::from("completed")),
            ("exit_code", JsonValue::from(0)),
            ("text", JsonValue::from("handed\n")),
        ]),
    );
}

#[test]
fn typescript_records_interrupted() {
    let temp = tempdir();
    let dir = temp.path().canonicalize().unwrap();
    let jobs = dir.join(".jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::write(jobs.join("job-0000aaaa.log"), "half\n").unwrap();
    let record = json_obj([
        ("id", JsonValue::from("job-0000aaaa")),
        ("lane", JsonValue::from("main")),
        ("rootId", JsonValue::Null),
        ("command", JsonValue::from("sleep 30")),
        ("cwd", JsonValue::from(dir.display().to_string())),
        ("timeout", JsonValue::Null),
        ("status", JsonValue::from("running")),
        ("exitCode", JsonValue::Null),
        ("startedAt", JsonValue::from(1)),
        ("endedAt", JsonValue::Null),
        (
            "outputPath",
            JsonValue::from(jobs.join("job-0000aaaa.log").display().to_string()),
        ),
        ("outputBytes", JsonValue::from(5)),
        ("retainedBytes", JsonValue::from(5)),
        ("tail", JsonValue::from("")),
    ]);
    let doc = json_obj([
        ("version", JsonValue::from(1)),
        ("jobs", json_arr([record])),
    ]);
    std::fs::write(dir.join("jobs.json"), doc.to_string()).unwrap();

    let host = host_in(&dir);
    subset(
        &call(
            &host,
            "shell.get",
            json_obj([("id", JsonValue::from("job-0000aaaa"))]),
        ),
        &json_obj([
            ("status", JsonValue::from("interrupted")),
            ("running", JsonValue::from(false)),
            ("error", JsonValue::from("worker restarted")),
            ("text", JsonValue::from("half\n")),
        ]),
    );
}

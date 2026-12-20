//! One shell-job table for every lane: worktree lane jobs join the session host's table.

use crate::common::{field, json_obj, parse_json, tempdir};
use host::{AllowAll, Host, JobEnd};
use kernel::Signal;
use kernel::store::FileDocumentStore;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultron_json::JsonValue;

const HANG: Duration = Duration::from_secs(120);
const CHILD_LANE: &str = "ultron.rlm-child.t1";

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + HANG;
    while !condition() {
        assert!(Instant::now() < deadline, "hang guard: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn call(host: &Host, lane: &str, kind: &str, payload: JsonValue) -> JsonValue {
    let JsonValue::Object(payload) = payload else {
        unreachable!()
    };
    host.handle_lane(lane, kind, payload, &Signal::new())
        .unwrap_or_else(|error| panic!("{kind}: {error}"))
}

fn worktree_env(dir: &Path) -> Vec<(String, String)> {
    vec![
        (kernel::env::WORKTREE_ENV.into(), dir.display().to_string()),
        (kernel::env::PARENT_REPO_ENV.into(), "/repo".into()),
        (kernel::env::WORKTREE_BRANCH_ENV.into(), "ultron/t1".into()),
        ("PWD".into(), dir.display().to_string()),
    ]
}

#[test]
fn worktree_commands_get_env() {
    let tmp = tempdir();
    let dir = tmp.path().canonicalize().unwrap();
    let host = Host::new(&dir, dir.join(".jobs"), &dir, Box::new(AllowAll))
        .with_env(worktree_env(&dir));
    let echo = "echo W=$ULTRON_WORKTREE R=$ULTRON_PARENT_REPO B=$ULTRON_WORKTREE_BRANCH P=$PWD";
    let expected = format!("W={0} R=/repo B=ultron/t1 P={0}\n", dir.display());

    let blocking = call(&host, CHILD_LANE, "bash", json_obj([("command", JsonValue::from(echo))]));
    assert_eq!(field(&blocking, "output").as_str(), Some(expected.as_str()));

    let job = call(
        &host,
        CHILD_LANE,
        "shell.run",
        json_obj([
            ("command", JsonValue::from(echo)),
            ("yield_after", JsonValue::from(0)),
        ]),
    );
    let done = call(
        &host,
        CHILD_LANE,
        "shell.result",
        json_obj([("id", field(&job, "id").clone())]),
    );
    assert_eq!(field(&done, "text").as_str(), Some(expected.as_str()), "{done}");

    let plain = Host::new(&dir, dir.join(".jobs2"), &dir, Box::new(AllowAll));
    let plain_out = call(
        &plain,
        "main",
        "bash",
        json_obj([("command", JsonValue::from("echo W=$ULTRON_WORKTREE"))]),
    );
    assert_eq!(field(&plain_out, "output").as_str(), Some("W=\n"));
}

#[test]
fn worktree_jobs_join_session_table() {
    let tmp = tempdir();
    let dir = tmp.path().canonicalize().unwrap();
    let worktree = dir.join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let session = Host::new(&dir, dir.join(".jobs"), &dir, Box::new(AllowAll))
        .with_journal(Arc::new(FileDocumentStore::new(dir.join("jobs.json"))))
        .unwrap();
    session.set_roots(Arc::new(|lane: &str| Some(format!("root-of:{lane}"))));
    let ends: Arc<Mutex<Vec<JobEnd>>> = Arc::default();
    let seen = ends.clone();
    session.on_job_end(Arc::new(move |end| seen.lock().unwrap().push(end)));

    let child = Host::new(&worktree, dir.join(".jobs"), &worktree, Box::new(AllowAll))
        .with_env(worktree_env(&worktree))
        .sharing_jobs(&session);
    let quick = call(
        &child,
        CHILD_LANE,
        "shell.run",
        json_obj([
            ("command", JsonValue::from("echo quick")),
            ("yield_after", JsonValue::from(0)),
        ]),
    );
    let slow = call(
        &child,
        CHILD_LANE,
        "shell.run",
        json_obj([
            (
                "command",
                JsonValue::from(
                    "i=0; while [ $i -lt 2400 ]; do sleep 0.05; i=$((i+1)); done",
                ),
            ),
            ("yield_after", JsonValue::from(0)),
        ]),
    );
    let quick_id = field(&quick, "id").as_str().unwrap().to_string();
    let slow_id = field(&slow, "id").as_str().unwrap().to_string();

    wait_for("the quick job's end", || {
        ends.lock().unwrap().iter().any(|end| end.record.id == quick_id)
    });
    let quick_end = ends
        .lock()
        .unwrap()
        .iter()
        .find(|end| end.record.id == quick_id)
        .cloned()
        .unwrap();
    assert_eq!(quick_end.record.lane, CHILD_LANE);
    assert_eq!(
        quick_end.record.root_id.as_deref(),
        Some(format!("root-of:{CHILD_LANE}").as_str())
    );

    drop(child);
    let listed = call(&session, "main", "shell.list", json_obj([]))
        .as_array()
        .unwrap()
        .clone();
    let ids: Vec<&str> = listed
        .iter()
        .filter_map(|job| field(job, "id").as_str())
        .collect();
    assert!(
        ids.contains(&quick_id.as_str()) && ids.contains(&slow_id.as_str()),
        "{listed:?}"
    );
    let slow_get = call(
        &session,
        "main",
        "shell.get",
        json_obj([("id", JsonValue::from(slow_id.as_str()))]),
    );
    assert_eq!(field(&slow_get, "status").as_str(), Some("running"));

    let journal = parse_json(&std::fs::read_to_string(dir.join("jobs.json")).unwrap());
    let records = field(&journal, "jobs")
        .as_array()
        .or_else(|| journal.as_array())
        .cloned()
        .unwrap_or_default();
    let slow_record = records
        .iter()
        .find(|rec| field(rec, "id").as_str() == Some(slow_id.as_str()))
        .unwrap_or_else(|| panic!("{journal}"));
    assert_eq!(
        field(slow_record, "cwd").as_str(),
        Some(worktree.display().to_string().as_str())
    );
    assert_eq!(field(slow_record, "lane").as_str(), Some(CHILD_LANE));

    session.cancel_root(&format!("root-of:{CHILD_LANE}"));
    wait_for("the slow job's end", || {
        ends.lock().unwrap().iter().any(|end| end.record.id == slow_id)
    });
    let slow_end = ends
        .lock()
        .unwrap()
        .iter()
        .find(|end| end.record.id == slow_id)
        .cloned()
        .unwrap();
    assert!(slow_end.root_aborted);
    assert_eq!(slow_end.event(), None);
    let slow_after = call(
        &session,
        "main",
        "shell.get",
        json_obj([("id", JsonValue::from(slow_id.as_str()))]),
    );
    assert_eq!(field(&slow_after, "status").as_str(), Some("cancelled"));
}

#[test]
fn commands_hide_parent_token() {
    let tmp = tempdir();
    let dir = tmp.path().canonicalize().unwrap();
    let env = vec![(host::PARENT_TOKEN_ENV.to_string(), "secret-token".to_string())];
    let host = Host::new(&dir, dir.join(".jobs"), &dir, Box::new(AllowAll)).with_env(env);
    let echo = "echo T=$ULTRON_PARENT_TOKEN";

    let out = call(&host, "main", "bash", json_obj([("command", JsonValue::from(echo))]));
    assert_eq!(field(&out, "output").as_str(), Some("T=\n"));

    let job = call(
        &host,
        "main",
        "shell.run",
        json_obj([
            ("command", JsonValue::from(echo)),
            ("yield_after", JsonValue::from(0)),
        ]),
    );
    let done = call(
        &host,
        "main",
        "shell.result",
        json_obj([("id", field(&job, "id").clone())]),
    );
    assert_eq!(field(&done, "text").as_str(), Some("T=\n"), "{done}");
}

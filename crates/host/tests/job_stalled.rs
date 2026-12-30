//! Stall watchdog tests for `Host`: `ULTRON_JOB_STALL_SECS` parsing, `JobStalled::event`, silent-job notice without
//! killing, per-interval throttling, output-activity reset, and awaited-job suppression.

use host::journal::{JobRecord, Status};
use host::{AllowAll, DEFAULT_JOB_STALL_SECS, Host, JobEnd, JobStalled, job_stall_from_env};
use kernel::{HostHandler, Signal};
use serde_json::{Value, json};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const HANG: Duration = Duration::from_secs(30);

fn call(host: &Host, kind: &str, payload: Value) -> Value {
    let Value::Object(payload) = payload else {
        unreachable!()
    };
    host.handle(kind, payload, &Signal::new())
        .unwrap_or_else(|e| panic!("{kind}: {e}"))
}

struct Watch<T> {
    items: Mutex<Vec<T>>,
    grew: Condvar,
}

impl<T> Default for Watch<T> {
    fn default() -> Self {
        Watch {
            items: Mutex::new(Vec::new()),
            grew: Condvar::new(),
        }
    }
}

impl<T: Clone> Watch<T> {
    fn push(&self, item: T) {
        let mut items = self.items.lock().unwrap();
        items.push(item);
        self.grew.notify_all();
    }

    fn wait_len(&self, min_len: usize, what: &str) -> Vec<T> {
        let deadline = Instant::now() + HANG;
        let mut items = self.items.lock().unwrap();
        while items.len() < min_len {
            let left = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| panic!("hang guard: {what}"));
            items = self.grew.wait_timeout(items, left).unwrap().0;
        }
        items.clone()
    }

    fn snapshot(&self) -> Vec<T> {
        self.items.lock().unwrap().clone()
    }
}

#[test]
fn host_job_stall_from_env_parses_off_positive_nonpositive_and_default() {
    let default = Some(Duration::from_secs_f64(DEFAULT_JOB_STALL_SECS));
    assert_eq!(job_stall_from_env(None), default);
    assert_eq!(job_stall_from_env(Some("")), default);
    assert_eq!(job_stall_from_env(Some("  ")), default);
    assert_eq!(job_stall_from_env(Some("not-a-number")), default);
    assert_eq!(job_stall_from_env(Some("NaN")), default);
    assert_eq!(job_stall_from_env(Some("inf")), default);

    for off in ["off", "OFF", "false", "no", "0", "0.0", "-5"] {
        assert_eq!(
            job_stall_from_env(Some(off)),
            None,
            "value {off:?} should disable stall"
        );
    }

    assert_eq!(job_stall_from_env(Some("120")), Some(Duration::from_secs(120)));
    assert_eq!(job_stall_from_env(Some("0.25")), Some(Duration::from_millis(250)));
}

#[test]
fn host_job_stalled_event_formats_unawaited_and_suppresses_awaited() {
    let record = JobRecord {
        id: "job-stall-1".into(),
        command: "sleep 30".into(),
        cwd: "/work".into(),
        status: Status::Running,
        timeout: None,
        started_at: 1_000,
        ended_at: None,
        exit_code: None,
        error: None,
        output_path: "/work/job-stall-1.log".into(),
        output_bytes: 0,
        retained_bytes: 0,
        tail: String::new(),
        lane: "main".into(),
        root_id: Some("turn:root-1".into()),
        pid: None,
        pid_start: None,
    };
    let unawaited = JobStalled {
        record: record.clone(),
        silent_secs: 12,
        elapsed_secs: 30,
        awaited: false,
    };
    let event = unawaited.event().expect("unawaited stall must produce an event");
    assert_eq!(event["kind"], "job_stalled");
    assert_eq!(event["id"], "job-stall-1");
    assert_eq!(event["status"], "running");
    assert_eq!(
        event["summary"],
        "no output for 12s (elapsed 30s); check or cancel if hung"
    );
    assert_eq!(event["fetch"], "await rlm.job(\"job-stall-1\")");
    assert_eq!(event["lane"], "main");
    assert_eq!(event["rootId"], "turn:root-1");

    let awaited = JobStalled {
        record,
        silent_secs: 12,
        elapsed_secs: 30,
        awaited: true,
    };
    assert_eq!(awaited.event(), None, "awaited job must suppress job_stalled event");
}

#[test]
fn host_job_stalled_fires_once_per_interval_without_killing_silent_job() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let host = Host::new(&dir, dir.join(".jobs"), &dir, Box::new(AllowAll));
    host.set_stall_after(Some(Duration::from_millis(120)));

    let stalls: Arc<Watch<(Instant, JobStalled)>> = Arc::default();
    let seen = stalls.clone();
    host.on_job_stalled(Arc::new(move |stalled| seen.push((Instant::now(), stalled))));

    let started = call(&host, "shell.run", json!({"command": "sleep 30", "yield_after": 0}));
    let id = started["id"].as_str().unwrap().to_string();

    let got = stalls.wait_len(2, "two throttled job_stalled callbacks");
    assert_eq!(got[0].1.record.id, id);
    assert_eq!(got[0].1.record.status, Status::Running);
    assert!(!got[0].1.awaited);
    assert!(got[0].1.event().is_some());
    let gap = got[1].0.saturating_duration_since(got[0].0);
    assert!(
        gap >= Duration::from_millis(80),
        "stall callback must throttle to once per stall_after interval, got gap {gap:?}"
    );

    let status = call(&host, "shell.get", json!({"id": id}));
    assert_eq!(status["status"], "running", "job_stalled must not kill the running job");
    call(&host, "shell.cancel", json!({"id": id}));
}

#[test]
fn host_job_stalled_resets_timer_on_output_and_marks_awaited_jobs() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let host = Host::new(&dir, dir.join(".jobs"), &dir, Box::new(AllowAll));
    host.set_stall_after(Some(Duration::from_millis(250)));

    let stalls: Arc<Watch<JobStalled>> = Arc::default();
    let seen_stalls = stalls.clone();
    host.on_job_stalled(Arc::new(move |stalled| seen_stalls.push(stalled)));

    let ends: Arc<Watch<JobEnd>> = Arc::default();
    let seen_ends = ends.clone();
    host.on_job_end(Arc::new(move |end| seen_ends.push(end)));

    let noisy = call(
        &host,
        "shell.run",
        json!({
            "command": "i=0; while [ $i -lt 8 ]; do echo tick-$i; sleep 0.05; i=$((i+1)); done",
            "yield_after": 0
        }),
    );
    let noisy_id = noisy["id"].as_str().unwrap().to_string();
    ends.wait_len(1, "noisy job completed");
    let noisy_stalls: Vec<JobStalled> = stalls
        .snapshot()
        .into_iter()
        .filter(|s| s.record.id == noisy_id)
        .collect();
    assert!(
        noisy_stalls.is_empty(),
        "active output must reset last_output_at so no job_stalled fires: {noisy_stalls:?}"
    );

    host.set_stall_after(Some(Duration::from_millis(80)));
    let awaited_job = call(&host, "shell.run", json!({"command": "sleep 0.25", "yield_after": 0}));
    let awaited_id = awaited_job["id"].as_str().unwrap().to_string();
    let _ = call(&host, "shell.result", json!({"id": awaited_id}));
    let awaited_stalls: Vec<JobStalled> = stalls
        .snapshot()
        .into_iter()
        .filter(|s| s.record.id == awaited_id)
        .collect();
    assert!(
        !awaited_stalls.is_empty(),
        "expected stall check to fire during awaited sleep"
    );
    assert!(
        awaited_stalls.iter().all(|s| s.awaited && s.event().is_none()),
        "awaited job must mark JobStalled.awaited=true and suppress event(): {awaited_stalls:?}"
    );
}

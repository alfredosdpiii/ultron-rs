//! End-to-end actor tests for async-event wake resets, compaction/turn-guard deferral, and job_stalled wakes.

use crate::p_session_support;

use p_session_support::{Actor, Setup, actor, in_order, text, tool};
use serde_json::{Value, json};
use session_core::async_events::Execution;
use session_core::core::event_lanes::{ASYNC_EVENTS_MAX_RUNS_ENV, LaneAnswer, LaneCall};
use session_core::core::{Input, Op};
use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

fn wait_for_activity_ticks(a: &Actor, ticks: usize) {
    let base = a.events("activity").len();
    a.events.wait("activity ticks elapsed", |events| {
        let count = events.iter().filter(|e| e["type"] == "activity").count();
        (count >= base + ticks).then_some(())
    });
}

fn query_execution(a: &Actor, timeout: Duration) -> Result<LaneAnswer, std::sync::mpsc::RecvTimeoutError> {
    let (reply_tx, reply_rx) = channel();
    a.tx.send(Input::EventLane(LaneCall::Execution, reply_tx)).unwrap();
    reply_rx.recv_timeout(timeout)
}

fn message_content(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn release_job_and_assert_wakes(a: &Actor, marker: &str, job_id: &str, expected_runs: usize, msg: &str) {
    std::fs::write(a.cwd.join(marker), b"go").unwrap();
    a.events.wait(&format!("runtime event containing {job_id}"), |events| {
        events
            .iter()
            .any(|e| {
                if e["type"] != "message_end" {
                    return false;
                }
                let content = message_content(&e["message"]);
                content.contains("<runtime_event ") && content.contains(job_id)
            })
            .then_some(())
    });
    a.call(Op::Describe).unwrap();
    assert!(a.events("run_start").len() >= expected_runs, "{msg}");
    a.events.wait_count("run_end", expected_runs);
}

#[test]
fn session_core_async_events_fresh_user_turn_and_schedule_fire_unstrand_in_flight_work_from_capped_root() {
    let dir = tempfile::tempdir().unwrap();
    let clock_path = dir.path().join("clock");
    let t0: i64 = 1_800_000_000_000;
    let hour: i64 = 3_600_000;
    std::fs::write(&clock_path, t0.to_string()).unwrap();

    let cell = r#"
j1 = await bash("while [ ! -f release-1 ]; do sleep 0.05; done; echo first-done", yield_after=0)
j2 = await bash("while [ ! -f release-user ]; do sleep 0.05; done; echo after-user", yield_after=0)
j3 = await bash("while [ ! -f release-sched ]; do sleep 0.05; done; echo after-sched", yield_after=0)
sid = await schedule.every("1h", "check progress", name="babysit")
print(f"IDS:{j1.job.id}:{j2.job.id}:{j3.job.id}:{sid}")
"#;
    let script = in_order(vec![
        tool("toolu_start", cell),
        text("Started jobs and schedule."),
        text("Handled first job."),
        text("Handled fresh user turn."),
        text("Handled job after user turn."),
        text("Handled scheduled turn."),
        text("Handled job after schedule turn."),
    ]);
    let a = actor(
        script,
        Setup {
            vars: vec![
                (ASYNC_EVENTS_MAX_RUNS_ENV, "1".into()),
                (
                    kernel_apis::prompt_schedule::CLOCK_FILE_ENV,
                    clock_path.display().to_string(),
                ),
            ],
            ..Setup::default()
        },
    );

    assert_eq!(a.prompt("start background work")["error"], Value::Null);
    a.events.wait_count("run_end", 1);

    let tool_out = a
        .events("tool_end")
        .into_iter()
        .find_map(|e| e["result"]["content"][0]["text"].as_str().map(str::to_string))
        .expect("tool output with job ids");
    let line = tool_out
        .lines()
        .find(|l| l.starts_with("IDS:"))
        .unwrap_or_else(|| panic!("expected IDS line in {tool_out}"));
    let parts: Vec<&str> = line.split(':').collect();
    let (job2_id, job3_id, sched_id) = (parts[2].to_string(), parts[3].to_string(), parts[4].to_string());

    std::fs::write(a.cwd.join("release-1"), b"go").unwrap();
    a.events.wait_count("run_end", 2);

    assert_eq!(a.prompt("fresh user check")["error"], Value::Null);
    a.events.wait_count("run_end", 3);

    release_job_and_assert_wakes(
        &a,
        "release-user",
        &job2_id,
        4,
        "fresh user turn must reset chainRuns so in-flight job2 wakes the root instead of stranding in nextRun",
    );

    std::fs::write(&clock_path, (t0 + hour).to_string()).unwrap();
    let fired = a
        .call(Op::ScheduleFire {
            id: sched_id,
            due: t0 + hour,
        })
        .unwrap()
        .unwrap();
    assert_eq!(fired["fired"], true, "schedule should fire: {fired}");
    a.events.wait_count("run_end", 5);

    release_job_and_assert_wakes(
        &a,
        "release-sched",
        &job3_id,
        6,
        "fired schedule turn must reset chainRuns so in-flight job3 wakes the root instead of stranding in nextRun",
    );
}

#[test]
fn session_core_async_events_waits_for_turn_guard_instead_of_cancelling_checks() {
    let script = in_order(vec![
        tool(
            "toolu_tg",
            "j = await bash('sleep 0.15; echo quick-job', yield_after=0)\nprint(j.job.id)",
        ),
        text("Done with edit."),
        text("Fixed turn-end check."),
        text("Handled quick job."),
    ]);
    let a = actor(
        script,
        Setup {
            settings: Some(json!({
                "turnEndChecks": [
                    "sh -c 'while [ ! -f check-go ]; do sleep 0.05; done; echo check-failed; exit 1'"
                ]
            })),
            ..Setup::default()
        },
    );
    assert_eq!(a.prompt("run task")["error"], Value::Null);
    a.events.wait_count("run_end", 1);

    let answer = query_execution(&a, Duration::from_secs(2))
        .expect("execution query during turn_guard_checking should answer promptly");
    assert!(
        matches!(answer, LaneAnswer::Execution(Execution::Other)),
        "Core::event_lane(Execution) must return Execution::Other while turn_guard_checking is active"
    );

    wait_for_activity_ticks(&a, 4);
    std::fs::write(a.cwd.join("check-go"), b"go").unwrap();
    a.events.wait("turn-end checks failed nudge emitted", |events| {
        events
            .iter()
            .any(|e| e["type"] == "message_end" && e["message"]["details"]["guard"] == "turn-end checks failed")
            .then_some(())
    });
}

#[test]
fn session_core_async_events_waits_for_compaction_instead_of_dropping_wake() {
    let (in_summary_tx, in_summary_rx) = channel();
    let (release_tx, release_rx) = channel();
    let in_summary_tx = Mutex::new(Some(in_summary_tx));
    let release_rx = Mutex::new(release_rx);
    let mut normal_index = 0usize;
    let normal_replies = [
        text("First answer."),
        tool(
            "toolu_cmp",
            "j = await bash('while [ ! -f job-go ]; do sleep 0.05; done; echo during-compact', yield_after=0)\nprint(j.job.id)",
        ),
        text("Second answer."),
        text("Handled job after compaction."),
    ];
    let script = Box::new(move |body: &Value, _index: usize| {
        if body["system"].to_string().contains("summarization") {
            if let Some(tx) = in_summary_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let _ = release_rx.lock().unwrap().recv_timeout(Duration::from_secs(10));
            text("## Goal\nCompacted summary.")
        } else {
            let reply = normal_replies.get(normal_index).cloned().unwrap_or_else(|| text("ok"));
            normal_index += 1;
            reply
        }
    });
    let a = actor(script, Setup::default());
    assert_eq!(a.prompt("first")["error"], Value::Null);
    assert_eq!(a.prompt("second")["error"], Value::Null);
    a.events.wait_count("run_end", 2);

    let compact_tx = a.tx.clone();
    let compact_handle =
        std::thread::spawn(move || session_core::core::call(&compact_tx, Op::Compact { instructions: None }));
    in_summary_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("compaction summary request started");

    let exec_answer = query_execution(&a, Duration::from_secs(2));
    assert!(
        matches!(exec_answer, Ok(LaneAnswer::Execution(Execution::Other))),
        "Core::event_lane(Execution) must answer Execution::Other immediately while compacting"
    );

    std::fs::write(a.cwd.join("job-go"), b"go").unwrap();
    wait_for_activity_ticks(&a, 4);
    let _ = release_tx.send(());
    compact_handle
        .join()
        .expect("compact thread")
        .expect("compaction should succeed");

    a.events.wait_count("run_end", 3);
    let wake_texts: Vec<String> = a
        .events("message_end")
        .into_iter()
        .map(|e| message_content(&e["message"]))
        .filter(|content| content.contains("<runtime_event "))
        .collect();
    assert!(
        wake_texts.iter().any(|content| content.contains("during-compact")),
        "job completed during compaction should wake the root once compaction ends: {wake_texts:?}"
    );
}

#[test]
fn session_core_async_events_hung_background_job_emits_job_stalled_wake() {
    let script = in_order(vec![
        tool(
            "toolu_hang",
            "j = await bash('sleep 30', yield_after=0)\nprint(j.job.id)",
        ),
        text("Waiting reactively."),
        text("Noticed stalled job."),
    ]);
    let a = actor(
        script,
        Setup {
            vars: vec![("ULTRON_JOB_STALL_SECS", "0.2".into())],
            ..Setup::default()
        },
    );
    assert_eq!(a.prompt("start silent job")["error"], Value::Null);
    a.events.wait_count("run_end", 1);

    let deadline = Instant::now() + Duration::from_secs(4);
    let stalled_body = a.events.wait("job_stalled runtime event or 4s deadline", |events| {
        if let Some(content) = events
            .iter()
            .filter(|e| e["type"] == "message_end")
            .map(|e| message_content(&e["message"]))
            .find(|content| content.contains("<runtime_event ") && content.contains("kind=\"job_stalled\""))
        {
            return Some(Some(content));
        }
        (Instant::now() >= deadline).then_some(None)
    });
    let body = stalled_body.expect("hung background job must emit a job_stalled runtime event");
    assert!(
        body.contains("status=\"running\"") && body.contains("no output for"),
        "job_stalled event should report running status and silence duration: {body}"
    );
    a.events.wait_count("run_end", 2);
}

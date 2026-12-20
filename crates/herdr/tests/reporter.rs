//! The herdr reporter against a fake herdr socket in a temp dir (never the real herdr): the exact
//! request lines, latest-state-wins while the socket is busy, updates that never wait for the
//! socket, a release that is bounded when herdr never answers, and env detection from the
//! injected lookup only.

use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use herdr::{
    BlockKind, CoreTerminal, IO_TIMEOUT, METADATA_INTERVAL, Metadata, Pane, Reporter, SETTLE,
    Session, State, Target, Transport, detect, detect_any, detect_core, ends_with_question,
    needs_user, osc_7501, osc_7501_clear, osc_7501_clear_task, osc_7501_task, session_note,
};
use ultron_json::{JsonValue, parse};

use crate::common::{HANG_GUARD, TempDir, fake_herdr, json_arr, json_obj, next_request, test_pane};

/// A request without its varying `id` and `seq` (both checked for their shape).
fn stable(mut request: JsonValue) -> JsonValue {
    let id = request
        .get("id")
        .and_then(JsonValue::as_str)
        .expect("request id")
        .to_string();
    let parts: Vec<&str> = id.split(':').collect();
    assert_eq!(parts.len(), 3, "{id}");
    assert_eq!(parts[0], "ultron");
    assert!(parts[1].parse::<u64>().is_ok() && parts[2].len() == 6, "{id}");

    let seq = request
        .get_mut("params")
        .and_then(JsonValue::as_object_mut)
        .expect("params object")
        .remove("seq")
        .expect("seq field");
    assert!(seq.as_u64().is_some_and(|val| val > 0), "{seq}");

    request
        .as_object_mut()
        .expect("request object")
        .remove("id");
    request
}

fn param_str<'a>(request: &'a JsonValue, key: &str) -> Option<&'a str> {
    request.get("params")?.get(key)?.as_str()
}

fn method_str(request: &JsonValue) -> Option<&str> {
    request.get("method")?.as_str()
}

#[test]
fn reporter_lifecycle_requests() {
    let dir = TempDir::new("herdr-reporter");
    let socket = dir.path().join("herdr.sock");
    let receiver = fake_herdr(&socket);
    let reporter = Reporter::start(&test_pane(&socket), "ultron");

    let resume_argv = json_arr(["ultron".into(), "--session".into(), "s-1".into()]);

    reporter.session(Session {
        id: "s-1".into(),
        path: Some("/tmp/s-1.jsonl".into()),
        resume_argv: Some(vec!["ultron".into(), "--session".into(), "s-1".into()]),
        start_source: Some("startup".into()),
    });

    let session_params = json_obj([
        ("pane_id", "w1:t1:p3".into()),
        ("source", "ultron".into()),
        ("agent", "ultron".into()),
        ("agent_session_id", "s-1".into()),
        ("agent_session_path", "/tmp/s-1.jsonl".into()),
        ("resume_argv", resume_argv.clone()),
        ("session_start_source", "startup".into()),
    ]);
    assert_eq!(
        stable(next_request(&receiver)),
        json_obj([
            ("method", "pane.report_agent_session".into()),
            ("params", session_params),
        ])
    );

    reporter.state(State::Working, None);
    let state_params = json_obj([
        ("pane_id", "w1:t1:p3".into()),
        ("source", "ultron".into()),
        ("agent", "ultron".into()),
        ("state", "working".into()),
        ("agent_session_id", "s-1".into()),
        ("agent_session_path", "/tmp/s-1.jsonl".into()),
        ("resume_argv", resume_argv),
    ]);
    assert_eq!(
        stable(next_request(&receiver)),
        json_obj([
            ("method", "pane.report_agent".into()),
            ("params", state_params),
        ])
    );

    reporter.metadata(Metadata {
        display_agent: Some("Ultron".into()),
        title: Some("Fix the parser".into()),
        tokens: [("model", "claude-sonnet-4-5"), ("bad key!", "x")]
            .map(|(key, val)| (key.to_string(), val.to_string()))
            .into(),
    });
    let tokens = json_obj([("model", "claude-sonnet-4-5".into())]);
    let metadata_params = json_obj([
        ("pane_id", "w1:t1:p3".into()),
        ("source", "ultron".into()),
        ("agent", "ultron".into()),
        ("display_agent", "Ultron".into()),
        ("title", "Fix the parser".into()),
        ("tokens", tokens),
    ]);
    assert_eq!(
        stable(next_request(&receiver)),
        json_obj([
            ("method", "pane.report_metadata".into()),
            ("params", metadata_params),
        ])
    );

    reporter.state(State::Blocked, Some("Which file?".into()));
    let blocked = stable(next_request(&receiver));
    assert_eq!(param_str(&blocked, "state"), Some("blocked"));

    drop(reporter);
    let release_params = json_obj([
        ("pane_id", "w1:t1:p3".into()),
        ("source", "ultron".into()),
        ("agent", "ultron".into()),
    ]);
    assert_eq!(
        stable(next_request(&receiver)),
        json_obj([
            ("method", "pane.release_agent".into()),
            ("params", release_params),
        ])
    );
}

/// The gate is open, sends started, lines sent.
type Gate = Mutex<(bool, usize, Vec<JsonValue>)>;

/// A transport that blocks each send until the test opens its gate; records the lines.
#[derive(Clone, Default)]
struct Gated {
    inner: Arc<(Gate, Condvar)>,
}

impl Gated {
    fn open(&self) {
        self.inner.0.lock().expect("gate lock").0 = true;
        self.inner.1.notify_all();
    }

    fn wait_started(&self, expected: usize) {
        let mut state = self.inner.0.lock().expect("gate lock");
        while state.1 < expected {
            state = self.inner.1.wait_timeout(state, HANG_GUARD).expect("wait").0;
        }
    }

    fn wait_lines(&self, expected: usize) -> Vec<JsonValue> {
        let mut state = self.inner.0.lock().expect("gate lock");
        while state.2.len() < expected {
            state = self.inner.1.wait_timeout(state, HANG_GUARD).expect("wait").0;
        }
        state.2.clone()
    }
}

impl Transport for Gated {
    fn send(&mut self, line: &str) -> Result<(), String> {
        let mut state = self.inner.0.lock().expect("gate lock");
        state.1 += 1;
        self.inner.1.notify_all();
        while !state.0 {
            state = self.inner.1.wait(state).expect("gate wait");
        }
        state.2.push(parse(line).expect("valid json"));
        self.inner.1.notify_all();
        Ok(())
    }
}

#[test]
fn updates_coalesce_without_blocking() {
    let gate = Gated::default();
    let reporter = Reporter::with_transport("p", "ultron", false, Box::new(gate.clone()));
    reporter.state(State::Working, Some("first".into()));

    // The reporter thread is now stuck in herdr; every update still returns at once.
    gate.wait_started(1);
    for idx in 0..1_000 {
        reporter.state(State::Working, Some(format!("update {idx}")));
        reporter.metadata(Metadata {
            title: Some(format!("t{idx}")),
            ..Metadata::default()
        });
    }
    reporter.state(State::Working, Some("last".into()));
    gate.open();

    let lines = gate.wait_lines(3);
    assert_eq!(param_str(&lines[0], "message"), Some("first"));
    assert_eq!(param_str(&lines[1], "message"), Some("last"));
    assert_eq!(param_str(&lines[2], "title"), Some("t999"));

    drop(reporter);
    let lines = gate.wait_lines(4);
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(method_str(&lines[3]), Some("pane.release_agent"));
}

#[test]
fn release_is_bounded_when_unanswered() {
    let dir = TempDir::new("herdr-bounded");
    let socket = dir.path().join("herdr.sock");
    // Listening, never accepting: connects queue in the backlog, replies never come.
    let _listener = UnixListener::bind(&socket).expect("bind listener");
    let (sender, receiver) = mpsc::channel();

    std::thread::spawn(move || {
        let gate = Gated::default();
        let reporter = Reporter::with_transport("p", "ultron", false, Box::new(gate.clone()));
        reporter.state(State::Working, None);
        gate.wait_started(1);

        // The transport never returns; release waits at most RELEASE_WAIT.
        reporter.release();
        reporter.state(State::Idle, None);
        drop(reporter);

        // The socket transport itself gives up after its timeouts.
        let real = Reporter::start(&test_pane(&socket), "ultron");
        real.state(State::Working, None);
        drop(real);
        let _ = sender.send(());
    });

    receiver
        .recv_timeout(HANG_GUARD)
        .expect("the releases returned");
}

/// A transport that never blocks: every line with when it was sent.
#[derive(Clone, Default)]
struct Recorded {
    inner: Arc<(Mutex<Vec<Sent>>, Condvar)>,
}

type Sent = (Instant, JsonValue);

impl Recorded {
    fn wait_lines(&self, expected: usize) -> Vec<Sent> {
        let mut lines = self.inner.0.lock().expect("recorded lock");
        while lines.len() < expected {
            lines = self.inner.1.wait_timeout(lines, HANG_GUARD).expect("wait").0;
        }
        lines.clone()
    }
}

impl Transport for Recorded {
    fn send(&mut self, line: &str) -> Result<(), String> {
        let mut lines = self.inner.0.lock().expect("recorded lock");
        lines.push((Instant::now(), parse(line).expect("valid json")));
        self.inner.1.notify_all();
        Ok(())
    }
}

#[test]
fn idle_and_blocked_wait_for_settle() {
    let sent = Recorded::default();
    let reporter = Reporter::with_transport("p", "ultron", false, Box::new(sent.clone()));

    let idle_at = Instant::now();
    reporter.state(State::Idle, None);
    let (sent_at, line) = sent.wait_lines(1)[0].clone();
    assert_eq!(param_str(&line, "state"), Some("idle"));
    assert!(sent_at - idle_at >= SETTLE, "{:?}", sent_at - idle_at);

    let blocked_at = Instant::now();
    reporter.state(State::Blocked, Some("Which file?".into()));
    let (sent_at, line) = sent.wait_lines(2)[1].clone();
    assert_eq!(param_str(&line, "state"), Some("blocked"));
    assert_eq!(param_str(&line, "message"), Some("Which file?"));
    assert!(sent_at - blocked_at >= SETTLE, "{:?}", sent_at - blocked_at);
}

#[test]
fn metadata_throttles_dedupes_and_clears() {
    let sent = Recorded::default();
    let reporter = Reporter::with_transport("p", "ultron", false, Box::new(sent.clone()));

    let before = Metadata {
        display_agent: Some("Ultron".into()),
        title: Some("Fix the parser".into()),
        tokens: [("ctx", "12%"), ("model", "m")]
            .map(|(key, val)| (key.to_string(), val.to_string()))
            .into(),
    };
    let after = Metadata {
        display_agent: Some("Ultron".into()),
        title: None,
        tokens: [("model".to_string(), "m".to_string())].into(),
    };

    let start = Instant::now();
    reporter.metadata(before);
    sent.wait_lines(1);
    reporter.metadata(after.clone());
    let (second_at, line) = sent.wait_lines(2)[1].clone();
    assert!(second_at - start >= METADATA_INTERVAL, "{:?}", second_at - start);
    assert_eq!(method_str(&line), Some("pane.report_metadata"));

    let params = line.get("params").expect("params");
    assert_eq!(params.get("display_agent"), Some(&JsonValue::from("Ultron")));
    assert_eq!(params.get("clear_title"), Some(&JsonValue::from(true)));
    assert_eq!(
        params.get("tokens"),
        Some(&json_obj([("model", "m".into()), ("ctx", JsonValue::Null)]))
    );

    // Repeating identical metadata is not sent even once the interval passes.
    reporter.metadata(after);
    let mut count = 2;
    loop {
        reporter.state(State::Idle, None);
        count += 1;
        if sent.wait_lines(count)[count - 1].0 - second_at >= METADATA_INTERVAL {
            break;
        }
    }
    reporter.state(State::Idle, None);
    let lines = sent.wait_lines(count + 1);
    assert!(
        lines[2..]
            .iter()
            .all(|(_, item)| method_str(item) == Some("pane.report_agent")),
        "{lines:?}"
    );
}

#[test]
fn release_flushes_pending_state_once() {
    let sent = Recorded::default();
    let reporter = Reporter::with_transport("p", "ultron", false, Box::new(sent.clone()));
    reporter.state(State::Working, None);
    sent.wait_lines(1);

    // An idle state is held for the settle time, but a release sends it at once.
    reporter.state(State::Idle, None);
    reporter.release();
    reporter.release();
    reporter.state(State::Working, None);
    drop(reporter);

    let lines: Vec<JsonValue> = sent.wait_lines(3).into_iter().map(|(_, item)| item).collect();
    let methods: Vec<&str> = lines
        .iter()
        .map(|item| method_str(item).expect("method"))
        .collect();
    assert_eq!(
        methods,
        ["pane.report_agent", "pane.report_agent", "pane.release_agent"]
    );
    assert_eq!(param_str(&lines[1], "state"), Some("idle"));

    let seqs: Vec<u64> = lines
        .iter()
        .map(|item| {
            item.get("params")
                .and_then(|params| params.get("seq"))
                .and_then(JsonValue::as_u64)
                .expect("seq")
        })
        .collect();
    assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]), "{seqs:?}");
}

#[test]
fn connect_sets_timeouts_for_sockets() {
    let dir = TempDir::new("herdr-connect");
    let missing = dir.path().join("missing.sock");
    assert!(herdr::connect(&missing).is_err());
    assert!(herdr::SocketTransport { path: missing }.send("{}").is_err());

    let silent = dir.path().join("silent.sock");
    let _listener = UnixListener::bind(&silent).expect("bind silent socket");
    let stream = herdr::connect(&silent).expect("connect silent socket");
    assert_eq!(stream.read_timeout().expect("read timeout"), Some(IO_TIMEOUT));
    assert_eq!(stream.write_timeout().expect("write timeout"), Some(IO_TIMEOUT));
    drop(stream);

    // A listener that never replies stops reading after IO_TIMEOUT rather than hanging.
    let started = Instant::now();
    let result = herdr::SocketTransport { path: silent }.send("{}");
    assert!(result.is_ok());
    assert!(started.elapsed() < Duration::from_secs(5));
}

fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let entries: Vec<(String, String)> = pairs
        .iter()
        .map(|(key, val)| (key.to_string(), val.to_string()))
        .collect();
    move |name| {
        entries
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, val)| val.clone())
    }
}

#[test]
fn detect_reads_injected_env_and_setting() {
    let inside = [
        ("HERDR_ENV", "1"),
        ("HERDR_SOCKET_PATH", "/x/h.sock"),
        ("HERDR_PANE_ID", "p9"),
    ];
    assert_eq!(
        detect(&vars(&inside), None),
        Some(Pane {
            socket: PathBuf::from("/x/h.sock"),
            pane_id: "p9".into(),
            debug: false,
        })
    );
    assert_eq!(
        detect(&vars(&inside), Some(&JsonValue::Bool(true))).map(|pane| pane.pane_id),
        Some("p9".into())
    );
    assert_eq!(detect(&vars(&inside), Some(&JsonValue::Bool(false))), None);

    for off in ["0", "false", "OFF", "no"] {
        let mut env = inside.to_vec();
        env.push((herdr::ULTRON_HERDR_ENV, off));
        assert_eq!(detect(&vars(&env), None), None, "{off}");
    }

    let mut kernel_env = inside.to_vec();
    kernel_env.push((kernel::env::IN_KERNEL_ENV, "1"));
    assert_eq!(detect(&vars(&kernel_env), None), None);

    let mut limited = inside.to_vec();
    limited.push((kernel::env::RLM_MAX_MEMORY_MB_ENV, "4096"));
    assert_eq!(
        detect(&vars(&limited), None).map(|pane| pane.pane_id),
        Some("p9".into())
    );

    assert_eq!(detect(&vars(&inside[1..]), None), None);
    assert_eq!(
        detect(&vars(&[("HERDR_ENV", "1"), ("HERDR_PANE_ID", "p")]), None),
        None
    );
    assert_eq!(
        detect(
            &vars(&[
                ("HERDR_ENV", "1"),
                ("HERDR_SOCKET_PATH", "/s"),
                ("HERDR_PANE_ID", ""),
            ]),
            None,
        ),
        None
    );
    assert_eq!(
        detect(
            &vars(&[
                ("HERDR_ENV", "0"),
                ("HERDR_SOCKET_PATH", "/s"),
                ("HERDR_PANE_ID", "p"),
            ]),
            None,
        ),
        None
    );
}

#[test]
fn question_and_needs_user_rules() {
    assert!(ends_with_question("Done.\n\nShould I also update the docs?"));
    assert!(ends_with_question("Which one do you want: **A or B?**"));
    assert!(ends_with_question("Proceed? \n"));
    assert!(!ends_with_question("Is it fixed? Yes.\n\nAll tests pass."));
    assert!(!ends_with_question("Why? Because.\n\nDone"));
    assert!(!ends_with_question(""));

    assert!(needs_user("401 Unauthorized: invalid x-api-key"));
    assert!(needs_user("No API key found for anthropic"));
    assert!(needs_user("Claude usage limit reached"));
    assert!(needs_user("Model not found: foo/bar"));
    assert!(!needs_user("connection reset by peer"));
}

#[test]
fn core_detection_osc_and_session_note() {
    let core_env = vars(&[
        ("HC_TERMINAL_ID", "t9"),
        ("HC_TERMINAL_SOCKET", "/run/user/1000/herdr-core/default.sock"),
    ]);
    assert_eq!(
        detect_core(&core_env, None),
        Some(CoreTerminal {
            terminal_id: "t9".into(),
            socket: PathBuf::from("/run/user/1000/herdr-core/default.sock"),
            debug: false,
        })
    );
    assert!(matches!(detect_any(&core_env, None), Some(Target::Core(_))));
    assert_eq!(
        detect_core(&core_env, Some(&JsonValue::Bool(false))),
        None
    );

    let off = vars(&[
        ("HC_TERMINAL_ID", "t9"),
        ("HC_TERMINAL_SOCKET", "/run/user/1000/herdr-core/default.sock"),
        ("ULTRON_HERDR", "0"),
    ]);
    assert_eq!(detect_core(&off, None), None);
    assert_eq!(session_note(&off), None);

    let note = session_note(&core_env).expect("session_note inside herdr-core");
    assert!(
        note.contains("t9") && note.contains("hc --skill") && note.contains("herdr-app --skill")
    );

    let seq = osc_7501(
        State::Blocked,
        Some(BlockKind::Question),
        Some("ultron"),
        Some("Fix auth"),
        Some("Proceed?"),
    );
    assert_eq!(
        seq,
        "\x1b]7501;state=blocked:kind=question:app=ultron:title=Rml4IGF1dGg=:msg=UHJvY2VlZD8=\x1b\\"
    );
    assert_eq!(osc_7501_clear(), "\x1b]7501;state=clear\x1b\\");
    assert_eq!(
        osc_7501_task("sub/1", State::Working, None, Some("ultron"), None, None),
        "\x1b]7501;state=working:id=sub/1:app=ultron\x1b\\"
    );
    assert_eq!(
        osc_7501_clear_task("sub/1"),
        "\x1b]7501;state=clear:id=sub/1\x1b\\"
    );

    let (sender, receiver) = mpsc::channel();
    struct Capture(mpsc::Sender<String>);
    impl Transport for Capture {
        fn send(&mut self, line: &str) -> Result<(), String> {
            let _ = self.0.send(line.to_string());
            Ok(())
        }
    }

    let reporter = Reporter::with_osc_transport("t9", "ultron", false, Box::new(Capture(sender)));
    reporter.state(State::Working, None);
    assert_eq!(
        receiver.recv_timeout(HANG_GUARD).expect("working osc"),
        "\x1b]7501;state=working:app=ultron\x1b\\"
    );

    reporter.state_with_kind(State::Done, None, None);
    reporter.release();
    assert_eq!(
        receiver.recv_timeout(HANG_GUARD).expect("done osc"),
        "\x1b]7501;state=done:app=ultron\x1b\\"
    );
    assert_eq!(
        receiver.recv_timeout(HANG_GUARD).expect("clear osc"),
        "\x1b]7501;state=clear\x1b\\"
    );
}

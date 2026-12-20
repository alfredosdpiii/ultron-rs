//! Process-level tests driving the real `runtime.py` through `Kernel`.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use kernel::{
    ExecutionResult, HostHandler, Kernel, KernelError, KernelOptions, LimitOverrides, Signal,
    Status,
};
use ultron_json::{JsonMap, JsonValue};

use crate::common::{TempDir, clean_test_env, json_arr, json_obj, runtime_path, test_options};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;
const HANG_GUARD: Duration = Duration::from_secs(120);

fn null_handler() -> Arc<dyn HostHandler> {
    Arc::new(|_: &str, _: JsonMap, _: &Signal| Ok(JsonValue::Null))
}

fn options() -> KernelOptions {
    test_options(env!("CARGO_MANIFEST_DIR"), runtime_path())
}

fn kernel_with(mut opts: KernelOptions, handler: Arc<dyn HostHandler>) -> Kernel {
    if opts.base_env.is_none() {
        opts.base_env = Some(clean_test_env());
    }
    Kernel::new(opts, handler).expect("kernel options")
}

fn kernel() -> Kernel {
    kernel_with(options(), null_handler())
}

fn run(kernel: &Kernel, code: &str) -> ExecutionResult {
    kernel
        .execute(code, None, None)
        .unwrap_or_else(|error| panic!("{code}: {error}"))
}

fn value(kernel: &Kernel, code: &str) -> String {
    let result = run(kernel, code);
    assert_eq!(result.status, Status::Ok, "{code}: {result:?}");
    result.result.unwrap_or_default()
}

fn failure(kernel: &Kernel, code: &str) -> KernelError {
    kernel.execute(code, None, None).expect_err(code)
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| !stat.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'))
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + HANG_GUARD;
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "{what}: not reached in {HANG_GUARD:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn gone(pid: u32) -> bool {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        if !alive(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[derive(Default)]
struct Gate(Mutex<bool>, Condvar);

impl Gate {
    fn open(&self) {
        *self.0.lock().unwrap() = true;
        self.1.notify_all();
    }

    fn wait(&self) {
        let open = self.0.lock().unwrap();
        drop(self.1.wait_while(open, |open| !*open).unwrap());
    }
}

#[test]
fn preserves_state_and_host_replies() {
    let handler: Arc<dyn HostHandler> =
        Arc::new(|kind: &str, _: JsonMap, _: &Signal| {
            if kind == "agents.list" {
                return Ok(json_arr([json_obj([("id", JsonValue::from("identity"))])]));
            }
            Err("Unknown request".to_string())
        });
    let kernel = kernel_with(options(), handler);
    let first = run(&kernel, "answer = 42\nprint('ready')\nanswer");
    assert_eq!(
        (first.status, first.stdout.as_str(), first.result.as_deref()),
        (Status::Ok, "ready\n", Some("42"))
    );
    assert_eq!(value(&kernel, "answer + 1"), "43");
    assert_eq!(value(&kernel, "await agents.list()"), "[{'id': 'identity'}]");
    let error = run(&kernel, "raise ValueError('bad')");
    assert_eq!(error.status, Status::Error);
    let error = error.error.unwrap();
    assert_eq!(
        (error.ename.as_str(), error.evalue.as_str()),
        ("ValueError", "bad")
    );
    assert_eq!(
        error.traceback.last().map(String::as_str),
        Some("ValueError: bad")
    );
    let refused = run(&kernel, "await rlm.host_request('other.thing', {})")
        .error
        .unwrap();
    assert_eq!(
        (refused.ename.as_str(), refused.evalue.as_str()),
        ("RuntimeError", "Unknown request")
    );
}

#[test]
fn queued_cancel_keeps_active_cell() {
    let gate = Arc::new(Gate::default());
    let (entered, entered_rx) = mpsc::channel();
    let handler_gate = gate.clone();
    let handler: Arc<dyn HostHandler> =
        Arc::new(move |_: &str, _: JsonMap, _: &Signal| {
            let _ = entered.send(());
            handler_gate.wait();
            Ok(JsonValue::from("completed"))
        });
    let kernel = Arc::new(kernel_with(options(), handler));
    let active_kernel = kernel.clone();
    let active =
        std::thread::spawn(move || active_kernel.execute("await agents.list()", None, None));
    entered_rx.recv_timeout(HANG_GUARD).unwrap();

    let pid = kernel.pid().unwrap();
    let signal = Signal::new();
    let queued_kernel = kernel.clone();
    let queued_signal = signal.clone();
    let queued =
        std::thread::spawn(move || queued_kernel.execute("1 + 1", Some(&queued_signal), None));

    wait_until("the second call is queued", || kernel.pending_calls() == 2);
    signal.abort("cancel queued");
    assert_eq!(
        queued.join().unwrap(),
        Err(KernelError::new("cancel queued"))
    );
    gate.open();
    let active = active.join().unwrap().unwrap();
    assert_eq!(
        (active.status, active.result.as_deref()),
        (Status::Ok, Some("'completed'"))
    );
    assert_eq!(value(&kernel, "6 * 7"), "42");
    assert_eq!(kernel.pid(), Some(pid));
}

#[test]
fn active_cancel_kills_kernel_and_host() {
    let (entered, entered_rx) = mpsc::channel();
    let host_aborted = Arc::new(Mutex::new(None));
    let seen = host_aborted.clone();
    let handler: Arc<dyn HostHandler> =
        Arc::new(move |_: &str, _: JsonMap, signal: &Signal| {
            let _ = entered.send(());
            signal.wait(HANG_GUARD);
            *seen.lock().unwrap() = signal.reason();
            Ok(json_arr([]))
        });
    let kernel = Arc::new(kernel_with(options(), handler));
    let pid_before = {
        assert_eq!(value(&kernel, "'started'"), "'started'");
        kernel.pid().unwrap()
    };
    let signal = Signal::new();
    let running = kernel.clone();
    let running_signal = signal.clone();
    let executing = std::thread::spawn(move || {
        running.execute("await agents.list()", Some(&running_signal), None)
    });

    entered_rx.recv_timeout(HANG_GUARD).unwrap();
    signal.abort("cancel active");
    assert_eq!(
        executing.join().unwrap(),
        Err(KernelError::new("cancel active"))
    );
    wait_until("the host work sees the abort", || {
        host_aborted.lock().unwrap().is_some()
    });
    assert_eq!(
        host_aborted.lock().unwrap().as_deref(),
        Some("cancel active")
    );
    assert!(gone(pid_before), "the cancelled kernel process is gone");
    assert_eq!(value(&kernel, "'fresh'"), "'fresh'");
    assert_ne!(kernel.pid(), Some(pid_before));
}

#[test]
fn cancel_stops_busy_cell_starts_fresh() {
    let kernel = Arc::new(kernel());
    assert_eq!(value(&kernel, "kept = 1\n'ok'"), "'ok'");
    let directory = TempDir::new("kernel-busy-cancel");
    let entered = directory.path().join("entered");
    let signal = Signal::new();
    let busy = kernel.clone();
    let busy_signal = signal.clone();

    let code = format!(
        "open({:?}, 'w').close()\nwhile True:\n    pass",
        entered.display().to_string()
    );
    let executing = std::thread::spawn(move || busy.execute(&code, Some(&busy_signal), None));
    wait_until("the busy cell runs", || entered.exists());

    signal.abort("stop");
    assert_eq!(executing.join().unwrap(), Err(KernelError::new("stop")));
    assert_eq!(value(&kernel, "'kept' in globals()"), "False");

    let pid = kernel.pid();
    assert_eq!(
        kernel.execute("1", Some(&signal), None),
        Err(KernelError::new("stop"))
    );
    assert_eq!(kernel.pid(), pid);
}

#[test]
fn rejects_malformed_and_stalled_start() {
    let directory = TempDir::new("kernel-malformed");
    let invalid = directory.path().join("invalid.py");
    std::fs::write(
        &invalid,
        concat!(
            "import os, time\n",
            "print('plain output', flush=True)\n",
            "os.write(3, b'not JSON\\n')\n",
            "time.sleep(30)\n",
        ),
    )
    .unwrap();
    let kernel = kernel_with(KernelOptions::new(directory.path(), &invalid), null_handler());
    let error = failure(&kernel, "1");
    assert!(
        error
            .message()
            .starts_with("RLM kernel invalid protocol frame: invalid JSON:"),
        "{error}"
    );
    let stalled = directory.path().join("stalled.py");
    std::fs::write(&stalled, "import time\ntime.sleep(3600)\n").unwrap();
    let mut opts = KernelOptions::new(directory.path(), &stalled);
    opts.startup_timeout = Duration::from_millis(100);
    let hanging = kernel_with(opts, null_handler());
    let started = Instant::now();
    assert_eq!(
        failure(&hanging, "1"),
        KernelError::new("RLM kernel startup timed out after 100ms")
    );
    assert!(started.elapsed() < HANG_GUARD);
}

#[test]
fn protocol_violations_report_errors() {
    let directory = TempDir::new("kernel-proto-viol");
    let cases = [
        (
            "os.write(3, b'[1]\\n')",
            "RLM kernel invalid protocol frame: protocol frame must be a JSON object",
        ),
        (
            "os.write(3, b'{\"id\": 1}\\n')",
            "RLM kernel invalid protocol frame: protocol frame is missing event",
        ),
        (
            "os.write(3, b'{\"event\": \"nope\"}\\n')",
            "RLM kernel invalid protocol frame: unknown protocol event: nope",
        ),
        (
            "os.write(3, b'\\xff\\n')",
            "RLM kernel invalid protocol frame: The encoded data was not valid for encoding utf-8",
        ),
        (
            "os.write(3, b'x' * (1024 * 1024 + 1))",
            "RLM kernel protocol frame exceeds 1 MiB (1048576 bytes)",
        ),
        (
            "os.write(3, b'{\"event\": \"ready\"}\\n')",
            "RLM kernel invalid protocol frame: duplicate ready event",
        ),
        (
            "os.write(3, b'{\"event\": \"stdout\", \"id\": \"zzz\", \"text\": \"\"}\\n')",
            "RLM kernel invalid protocol frame: protocol frame references unknown request id: zzz",
        ),
        (
            "os.write(3, b'{\"event\": \"done\", \"id\": \"\"}\\n')",
            "RLM kernel invalid protocol frame: done event requires an id",
        ),
        (
            concat!(
                "os.write(3, b'{\"event\": \"host_request\", \"id\": \"h\", ",
                "\"type\": \"t\", \"payload\": []}\\n')",
            ),
            "RLM kernel invalid protocol frame: host_request payload must be an object",
        ),
        ("os._exit(5)", "RLM kernel exited (5)"),
        (
            "os.close(3); time.sleep(3600)",
            "RLM kernel protocol channel (fd 3) closed",
        ),
    ];
    for (action, expected) in cases {
        let script = directory.path().join("bad.py");
        std::fs::write(
            &script,
            format!(
                concat!(
                    "import os, time\n",
                    "os.write(3, b'{{\"event\": \"ready\"}}\\n')\n",
                    "os.read(4, 1)\n{action}\ntime.sleep(30)\n",
                ),
                action = action,
            ),
        )
        .unwrap();
        let kernel = kernel_with(KernelOptions::new(directory.path(), &script), null_handler());
        assert_eq!(failure(&kernel, "1"), KernelError::new(expected), "{action}");
    }

    let script = directory.path().join("status.py");
    std::fs::write(
        &script,
        concat!(
            "import os, json, time\n",
            "os.write(3, b'{\"event\": \"ready\"}\\n')\n",
            "request = json.loads(os.fdopen(4).readline())\n",
            "os.write(3, json.dumps({'event': 'done', 'id': request['id'], ",
            "'status': 'maybe'}).encode() + b'\\n')\ntime.sleep(30)\n",
        ),
    )
    .unwrap();
    let kernel = kernel_with(KernelOptions::new(directory.path(), &script), null_handler());
    assert_eq!(
        failure(&kernel, "1"),
        KernelError::new("RLM kernel invalid protocol frame: done event has invalid status")
    );
}

#[test]
fn rejects_oversized_input_keeps_state() {
    let kernel = kernel();
    run(&kernel, "answer = 42");
    let error = failure(&kernel, &format!("#{}", "x".repeat(MIB)));
    assert_eq!(
        error,
        KernelError::new("RLM kernel outbound frame exceeds 1 MiB (1048576 bytes)")
    );
    assert_eq!(value(&kernel, "answer"), "42");
}

#[test]
fn crash_rejects_queued_then_restarts() {
    let kernel = Arc::new(kernel());
    assert_eq!(
        value(&kernel, "kept = 'x'\nimport os\nos.getpid()"),
        kernel.pid().unwrap().to_string()
    );
    let pid = kernel.pid().unwrap();
    let directory = TempDir::new("kernel-crash");
    let go = directory.path().join("go");
    let crashing = kernel.clone();
    let code = format!(
        "import time, os\nwhile not os.path.exists({:?}):\n    time.sleep(0.01)\nos._exit(3)",
        go.display().to_string()
    );
    let crash = std::thread::spawn(move || crashing.execute(&code, None, None));
    wait_until("the crashing cell runs", || kernel.pending_calls() == 1);

    let queued = kernel.clone();
    let queued = std::thread::spawn(move || queued.execute("'never runs'", None, None));
    wait_until("the second cell is queued", || kernel.pending_calls() == 2);

    std::fs::write(&go, "").unwrap();
    let crashed = crash.join().unwrap().unwrap_err();
    assert!(crashed.message().starts_with("RLM kernel exited (3)"), "{crashed}");
    assert_eq!(queued.join().unwrap(), Err(crashed));
    assert!(!kernel.is_running());
    assert_eq!(value(&kernel, "'kept' in globals()"), "False");
    assert!(kernel.is_running());
    assert_ne!(kernel.pid(), Some(pid));
}

#[test]
fn exit_reports_stderr_and_signals() {
    let kernel = kernel();
    run(&kernel, "import os, sys\nos.write(2, b'diagnostic line\\n')");
    let error = failure(&kernel, "os._exit(4)");
    assert!(error.message().starts_with("RLM kernel exited (4): "), "{error}");
    assert!(error.message().ends_with("diagnostic line\n"), "{error}");
    let error = failure(&kernel, "import os, signal\nos.kill(os.getpid(), signal.SIGTERM)");
    assert!(
        error.message().starts_with("RLM kernel exited (SIGTERM)"),
        "{error}"
    );
    assert!(!error.message().contains("out-of-memory"));
    let error = failure(&kernel, "import os, signal\nos.kill(os.getpid(), signal.SIGKILL)");
    assert!(
        error.message().starts_with(
            "RLM kernel exited (SIGKILL); the system out-of-memory killer may have stopped it"
        ),
        "{error}"
    );
}

#[test]
fn shutdown_kills_tree_rejects_calls() {
    let kernel = kernel();
    let child = value(
        &kernel,
        "import subprocess\nchild = subprocess.Popen(['sleep', '60'])\nchild.pid",
    );
    let child: u32 = child.parse().unwrap();
    let pid = kernel.pid().unwrap();
    assert!(alive(pid) && alive(child));
    kernel.shutdown();
    assert!(gone(pid), "kernel process is gone");
    assert!(gone(child), "the cell's subprocess is gone");
    assert_eq!(
        kernel.execute("1", None, None),
        Err(KernelError::new("RLM kernel is shut down"))
    );
    assert_eq!(
        kernel.start(),
        Err(KernelError::new("RLM kernel is shut down"))
    );
    assert!(!kernel.is_running());
}

#[test]
fn host_requests_round_trip_and_limits() {
    let echo: Arc<dyn HostHandler> = Arc::new(kernel::EchoHandler);
    let kernel = kernel_with(options(), echo);
    assert_eq!(
        value(
            &kernel,
            "await rlm.host_request('test.echo', {'n': 1, 'list': [1, 'two']})"
        ),
        "{'type': 'test.echo', 'payload': {'n': 1, 'list': [1, 'two']}}"
    );
    let override_handler: Arc<dyn HostHandler> =
        Arc::new(|kind: &str, _: JsonMap, _: &Signal| {
            Ok(JsonValue::from(format!("cell handler: {kind}")))
        });
    let result = kernel
        .execute("await rlm.host_request('x.y')", None, Some(override_handler))
        .unwrap();
    assert_eq!(result.result.as_deref(), Some("'cell handler: x.y'"));

    let directory = TempDir::new("kernel-host-late");
    let go = directory.path().join("go");
    let asked = directory.path().join("asked");
    let late_code = format!(
        concat!(
            "import asyncio, os\n",
            "async def later():\n",
            "    while not os.path.exists({go:?}):\n",
            "        await asyncio.sleep(0.01)\n",
            "    try:\n",
            "        return await rlm.host_request('test.echo', {{}})\n",
            "    finally:\n",
            "        open({asked:?}, 'w').close()\n",
            "late = asyncio.ensure_future(later())",
        ),
        go = go.display().to_string(),
        asked = asked.display().to_string(),
    );
    run(&kernel, &late_code);
    std::fs::write(&go, "").unwrap();
    wait_until("the late request is answered", || asked.exists());
    let late = value(
        &kernel,
        "try:\n    await late\nexcept Exception as error:\n    message = str(error)\nmessage",
    );
    assert_eq!(late, "'RLM host request from a cell that has finished'");

    let big: Arc<dyn HostHandler> =
        Arc::new(|_: &str, _: JsonMap, _: &Signal| Ok(JsonValue::from("b".repeat(MIB))));
    let result = kernel
        .execute("await rlm.host_request('big')", None, Some(big))
        .unwrap()
        .error
        .unwrap();
    assert_eq!(
        result.evalue,
        "RLM kernel outbound frame exceeds 1 MiB (1048576 bytes)"
    );
}

#[test]
fn finished_cell_task_isolated_from_new() {
    let kernel = kernel();
    let directory = TempDir::new("kernel-stale-task");
    let go = directory.path().join("go");
    let stale_code = format!(
        concat!(
            "import asyncio, os\n",
            "async def later():\n",
            "    while not os.path.exists({go:?}):\n",
            "        await asyncio.sleep(0.01)\n",
            "    print('stale print')\n",
            "    return await rlm.host_request('test.echo', {{}})\n",
            "late = asyncio.ensure_future(later())",
        ),
        go = go.display().to_string(),
    );
    run(&kernel, &stale_code);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let later_cell: Arc<dyn HostHandler> =
        Arc::new(move |_: &str, _: JsonMap, _: &Signal| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(JsonValue::from("later cell's handler"))
        });
    let code = format!(
        concat!(
            "open({go:?}, 'w').close()\n",
            "try:\n    message = await late\n",
            "except Exception as error:\n    message = str(error)\nmessage",
        ),
        go = go.display().to_string(),
    );
    let result = kernel.execute(&code, None, Some(later_cell)).unwrap();
    assert_eq!(
        result.result.as_deref(),
        Some("'RLM host request from a cell that has finished'"),
        "{result:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(!result.stdout.contains("stale print"), "{result:?}");
    assert!(
        result
            .stderr
            .contains("[12 characters printed by a task of an earlier cell were dropped]"),
        "{result:?}"
    );
}

#[test]
fn inflight_request_answered_on_end() {
    let handler: Arc<dyn HostHandler> =
        Arc::new(|_: &str, _: JsonMap, signal: &Signal| {
            assert!(signal.wait(HANG_GUARD), "the cell's end aborts the request");
            Err(signal.reason().unwrap_or_default())
        });
    let kernel = kernel_with(options(), handler);
    run(
        &kernel,
        concat!(
            "import asyncio\n",
            "pending = asyncio.ensure_future(rlm.host_request('test.slow'))\n",
            "await asyncio.sleep(0)",
        ),
    );
    let late = value(
        &kernel,
        concat!(
            "try:\n    await asyncio.wait_for(pending, 60)\n",
            "except Exception as error:\n    message = f'{type(error).__name__}: {error}'\n",
            "message",
        ),
    );
    assert_eq!(late, "'RuntimeError: RLM cell completed'");
}

#[test]
fn kept_request_signal_ends_with_cell() {
    let kept = Arc::new(Mutex::new(None::<Signal>));
    let keep = kept.clone();
    let handler: Arc<dyn HostHandler> =
        Arc::new(move |_: &str, _: JsonMap, signal: &Signal| {
            *keep.lock().unwrap() = Some(signal.clone());
            Ok(JsonValue::Null)
        });
    let kernel = kernel_with(options(), handler);
    run(&kernel, "await rlm.host_request('test.keep')");
    let signal = kept.lock().unwrap().clone().unwrap();
    assert!(signal.wait(HANG_GUARD));
    assert_eq!(signal.reason().as_deref(), Some("RLM cell completed"));
}

#[test]
fn cancelled_host_request_aborts_host() {
    let reasons = Arc::new(Mutex::new(Vec::new()));
    let seen = reasons.clone();
    let directory = TempDir::new("kernel-cancel-host");
    let stopped = directory.path().join("stopped");
    let marker = stopped.clone();
    let handler: Arc<dyn HostHandler> =
        Arc::new(move |kind: &str, _: JsonMap, signal: &Signal| {
            if kind == "test.empty_error" {
                return Err(String::new());
            }
            signal.wait(HANG_GUARD);
            seen.lock().unwrap().push(signal.reason().unwrap_or_default());
            std::fs::write(&marker, "").unwrap();
            Ok(JsonValue::Null)
        });
    let kernel = kernel_with(options(), handler);
    let code = format!(
        concat!(
            "import asyncio, os\n",
            "try:\n    await asyncio.wait_for(rlm.host_request('test.slow'), 0.05)\n",
            "except asyncio.TimeoutError:\n    pass\n",
            "for _ in range(6000):\n",
            "    if os.path.exists({stopped:?}):\n        break\n",
            "    await asyncio.sleep(0.01)\n",
            "os.path.exists({stopped:?})",
        ),
        stopped = stopped.display().to_string(),
    );
    assert_eq!(value(&kernel, &code), "True");
    assert_eq!(*reasons.lock().unwrap(), ["RLM host request cancelled"]);

    assert_eq!(
        value(
            &kernel,
            concat!(
                "try:\n    outcome = repr(await rlm.host_request('test.empty_error'))\n",
                "except RuntimeError as error:\n    outcome = f'RuntimeError({error})'\noutcome",
            ),
        ),
        "'RuntimeError()'"
    );
    assert_eq!(
        value(
            &kernel,
            concat!(
                "import sys\nruntime = sys.modules['__main__']\n",
                "orig_write = runtime._write_frame\n",
                "def broken(line):\n    raise OSError('pipe closed')\n",
                "runtime._write_frame = broken\n",
                "try:\n    await rlm.host_request('test.echo')\n",
                "except OSError:\n    pass\n",
                "finally:\n    runtime._write_frame = orig_write\n",
                "len(runtime._STATE.bridge._host_requests)",
            ),
        ),
        "0"
    );
}

#[test]
fn reset_scratch_error_keeps_kernel() {
    let kernel = kernel();
    run(&kernel, "state = {'__agents__': {'classes': [1], 'instances': {}}}");
    let pid = kernel.pid();
    let reset = kernel.reset_scratch().unwrap();
    assert_eq!(reset.status, Status::Error, "{reset:?}");
    assert_eq!(kernel.pid(), pid);
    assert_eq!(value(&kernel, "1 + 1"), "2");
}

#[test]
fn runtime_ops_wait_without_blocking() {
    let directory = TempDir::new("kernel-runtime-ops");
    let mut child = Command::new(kernel::env::python(|name| std::env::var(name).ok()))
        .arg(runtime_path())
        .current_dir(directory.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let output = BufReader::new(child.stdout.take().unwrap());
    let (frames, received) = mpsc::channel::<JsonValue>();

    std::thread::spawn(move || {
        for line in output.lines().map_while(Result::ok) {
            if frames.send(ultron_json::parse(&line).unwrap()).is_err() {
                return;
            }
        }
    });

    let next = || received.recv_timeout(HANG_GUARD).expect("runtime frame");
    let mut send = |frame: JsonValue| {
        let encoded = ultron_json::stringify_exact(&frame);
        writeln!(input, "{encoded}").and_then(|()| input.flush()).unwrap();
    };
    assert_eq!(next().get("event").and_then(JsonValue::as_str), Some("ready"));

    send(json_obj([
        ("request", JsonValue::from("execute")),
        ("id", JsonValue::from("c1")),
        ("code", JsonValue::from("await rlm.host_request('t')")),
    ]));
    let request = next();
    assert_eq!(
        (
            request.get("event").and_then(JsonValue::as_str),
            request.get("cell").and_then(JsonValue::as_str),
        ),
        (Some("host_request"), Some("c1"))
    );

    send(json_obj([
        ("request", JsonValue::from("reset_scratch")),
        ("id", JsonValue::from("r1")),
    ]));
    let path = directory.path().join("snap").display().to_string();
    send(json_obj([
        ("request", JsonValue::from("snapshot")),
        ("id", JsonValue::from("s1")),
        ("path", JsonValue::from(path)),
    ]));

    send(json_obj([
        ("request", JsonValue::from("host_reply")),
        ("id", request.get("id").unwrap().clone()),
        ("payload", JsonValue::from(5)),
    ]));
    let mut done = Vec::new();
    while done.len() < 3 {
        let frame = next();
        if frame.get("event").and_then(JsonValue::as_str) == Some("done") {
            assert_eq!(
                frame.get("status").and_then(JsonValue::as_str),
                Some("ok"),
                "{frame}"
            );
            done.push(frame.get("id").unwrap().as_str().unwrap().to_string());
        }
    }
    assert_eq!(done, ["c1", "r1", "s1"]);
    drop(send);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn host_requests_past_16_are_refused() {
    let in_flight = Arc::new(AtomicUsize::new(0));
    let counter = in_flight.clone();
    let handler: Arc<dyn HostHandler> =
        Arc::new(move |_: &str, _: JsonMap, _: &Signal| {
            counter.fetch_add(1, Ordering::SeqCst);
            let deadline = Instant::now() + HANG_GUARD;
            while counter.load(Ordering::SeqCst) < 16 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(JsonValue::from("ok"))
        });
    let kernel = kernel_with(options(), handler);
    let result = value(
        &kernel,
        concat!(
            "import asyncio\n",
            "results = await asyncio.gather(*[rlm.host_request('slow', {}) for _ in range(17)], ",
            "return_exceptions=True)\n",
            "[str(r) for r in results if isinstance(r, Exception)], results.count('ok')",
        ),
    );
    assert_eq!(result, "(['RLM host request concurrency exceeds 16'], 16)");
    assert_eq!(in_flight.load(Ordering::SeqCst), 16);
}

#[test]
fn lone_surrogates_become_replacement() {
    let kernel = kernel_with(options(), Arc::new(kernel::EchoHandler));
    assert_eq!(
        value(
            &kernel,
            "(await rlm.host_request('test.echo', \
             {'s': '\\udcff', 'pair': '\\ud83c\\udf89'}))['payload']"
        ),
        "{'s': '\u{fffd}', 'pair': '🎉'}"
    );
}

#[test]
fn top_level_await_and_namespace() {
    let kernel = kernel();
    assert_eq!(
        value(
            &kernel,
            "import asyncio\nasync def twice(x):\n    await asyncio.sleep(0)\n    return 2 * x"
        ),
        ""
    );
    assert_eq!(value(&kernel, "await twice(21)"), "42");
    assert_eq!(
        value(&kernel, "results = await asyncio.gather(twice(1), twice(2))\nresults"),
        "[2, 4]"
    );
    assert_eq!(value(&kernel, "results"), "[2, 4]");
    run(&kernel, "state['keep'] = 1\nscratch = 2");
    assert_eq!(kernel.reset_scratch().unwrap().status, Status::Ok);
    assert_eq!(
        value(&kernel, "state, 'scratch' in globals()"),
        "({'keep': 1}, False)"
    );
}

#[test]
fn start_and_running_state() {
    let kernel = kernel();
    assert!(!kernel.is_running());
    kernel.start().unwrap();
    assert!(kernel.is_running());
    let missing = kernel_with(
        KernelOptions {
            python: Some("/nonexistent/python".into()),
            ..options()
        },
        null_handler(),
    );
    assert!(
        missing
            .start()
            .unwrap_err()
            .message()
            .starts_with("RLM kernel spawn failed: ")
    );
    let mut zero = options();
    zero.startup_timeout = Duration::ZERO;
    assert_eq!(
        Kernel::new(zero, null_handler()).err(),
        Some(KernelError::new(
            "RLM startupTimeoutMs must be a positive, finite timer duration"
        ))
    );
}

fn with_kernel(check: impl FnOnce(&Kernel)) {
    let kernel = kernel();
    let first = run(&kernel, "import os, subprocess, sys\nkept = 'intact'\nos.getpid()");
    assert_eq!(
        (first.status, first.stdout.as_str(), first.stderr.as_str()),
        (Status::Ok, "", "")
    );
    let pid = first.result.unwrap();
    check(&kernel);
    assert_eq!(value(&kernel, "os.getpid(), kept"), format!("({pid}, 'intact')"));
}

#[test]
fn raw_write_3mb_lands_whole() {
    with_kernel(|kernel| {
        let result = run(kernel, "os.write(1, b'<' + b'x' * 3_000_000 + b'>')\n'done'");
        assert_eq!(result.result.as_deref(), Some("'done'"));
        assert_eq!(result.stdout.len(), 3_000_002);
        assert!(result.stdout.starts_with("<xxx") && result.stdout.ends_with("xxx>"));
    });
}

#[test]
fn raw_output_over_4mib_keeps_ends() {
    with_kernel(|kernel| {
        let result = run(kernel, "os.write(1, b'H' + b'y' * 6_000_000 + b'T')\n1");
        assert_eq!(result.result.as_deref(), Some("1"));
        assert!(result.stdout.len() <= 4 * MIB + 256);
        assert!(result.stdout.starts_with("Hyyy") && result.stdout.ends_with("yyyT"));
        let cut = 6_000_002 - 4 * MIB;
        assert!(result.stdout.contains(&format!(
            "\n[... {cut} characters of raw fd 1 output cut from the middle: \
             over the RLM kernel's 4 MiB per-cell output limit ...]\n"
        )));
    });
}

#[test]
fn os_system_and_orig_stdout_captured() {
    with_kernel(|kernel| {
        let shell = run(kernel, "os.system('yes | head -c 2000000')");
        assert_eq!(shell.result.as_deref(), Some("0"));
        assert_eq!(shell.stdout.len(), 2_000_000);
        assert!(shell.stdout.starts_with("y\ny\n"));
        let child = run(
            kernel,
            "subprocess.run([sys.executable, '-c', \"print('hi' * 500000)\"]).returncode",
        );
        assert_eq!(child.result.as_deref(), Some("0"));
        assert_eq!(child.stdout, format!("{}\n", "hi".repeat(500_000)));
        let original = run(kernel, "print('via __stdout__', file=sys.__stdout__)");
        assert_eq!(original.stdout, "via __stdout__\n");
    });
}

#[test]
fn c_stdio_flushed_into_cell() {
    with_kernel(|kernel| {
        let result = run(
            kernel,
            "import ctypes\nctypes.CDLL(None).printf(b'from C %d\\n', 42)\nNone",
        );
        assert_eq!(
            (result.status, result.stdout.as_str()),
            (Status::Ok, "from C 42\n")
        );
    });
}

#[test]
fn fd2_writes_land_in_stderr() {
    with_kernel(|kernel| {
        let result = run(
            kernel,
            concat!(
                "os.write(2, b'raw error\\n')\n",
                "print('buffered error', file=sys.__stderr__)\n",
                "subprocess.run(['sh', '-c', 'echo from child >&2'])\nNone",
            ),
        );
        assert_eq!(
            (result.stdout.as_str(), result.stderr.as_str()),
            ("", "raw error\nbuffered error\nfrom child\n")
        );
        let flood = run(kernel, "os.write(2, b'e' * 3_000_000)\n2");
        assert_eq!(
            (flood.result.as_deref(), flood.stderr.len()),
            (Some("2"), 3_000_000)
        );
    });
}

#[test]
fn print_and_raw_ordered_consistently() {
    let code = concat!(
        "for i in range(3):\n",
        "    print(f'print {i}')\n",
        "    os.write(1, f'raw {i}\\n'.encode())\n",
        "    subprocess.run(['echo', f'child {i}'])",
    );
    let expected =
        "print 0\nprint 1\nprint 2\nraw 0\nchild 0\nraw 1\nchild 1\nraw 2\nchild 2\n";
    with_kernel(|kernel| {
        for _ in 0..20 {
            assert_eq!(run(kernel, code).stdout, expected);
        }
    });
}

#[test]
fn failing_cell_collects_raw_output() {
    with_kernel(|kernel| {
        let result = run(
            kernel,
            "os.write(1, b'before failure\\n')\nraise ValueError('boom')",
        );
        assert_eq!(result.status, Status::Error);
        assert_eq!(result.error.unwrap().ename, "ValueError");
        assert_eq!(result.stdout, "before failure\n");
    });
}

#[test]
fn orphan_output_reported_once() {
    with_kernel(|kernel| {
        let directory = TempDir::new("kernel-orphan");
        let go = directory.path().join("go");
        let started = run(
            kernel,
            &format!(
                concat!(
                    "bg_proc = subprocess.Popen(['sh', '-c', ",
                    "'i=0; while [ ! -e {} ] && [ $i -lt 12000 ]; do sleep 0.01; ",
                    "i=$((i+1)); done; echo late output >&2'])\n'started'",
                ),
                go.display(),
            ),
        );
        assert_eq!(
            (started.stderr.as_str(), started.result.as_deref()),
            ("", Some("'started'"))
        );

        std::fs::write(&go, "").unwrap();
        wait_until("the host reads the late output", || {
            kernel.stderr_tail().ends_with("late output\n")
        });

        let next = run(kernel, "bg_proc.wait()\nprint('next cell', file=sys.stderr)");
        assert_eq!(
            next.stderr,
            concat!(
                "[kernel output written outside a cell, before this one ",
                "(a background thread or process):]\nlate output\n",
                "[end of output from outside a cell]\nnext cell\n",
            )
        );
        assert_eq!(run(kernel, "print('clean', file=sys.stderr)").stderr, "clean\n");
    });
}

#[test]
fn protocol_fds_not_inherited() {
    with_kernel(|kernel| {
        let code = concat!(
            "probe = \"import os\\nfor fd in (3, 4):\\n    try:\\n        ",
            "os.fstat(fd); print(fd, 'open')\\n    except OSError: print(fd, 'closed')\"\n",
            "inherited = subprocess.run([sys.executable, '-c', probe], close_fds=False, ",
            "capture_output=True, text=True).stdout\n",
            "shell = os.system('echo junk >&3 2>/dev/null; echo junk >&4 2>/dev/null')\n",
            "inherited, shell != 0, os.get_inheritable(3), os.get_inheritable(4)",
        );
        assert_eq!(
            value(kernel, code),
            "('3 closed\\n4 closed\\n', True, False, False)"
        );
    });
}

#[test]
fn kernel_stdin_is_empty() {
    with_kernel(|kernel| {
        let result = run(kernel, "input('name? ')");
        let error = result.error.unwrap();
        assert_eq!(error.ename, "EOFError");
        assert!(error.evalue.contains("no interactive stdin"));
        assert_eq!(
            value(
                kernel,
                "subprocess.run(['cat'], capture_output=True, timeout=10).stdout"
            ),
            "b''"
        );
        assert_eq!(value(kernel, "sys.stdin.readline()"), "''");
    });
}

#[test]
fn many_cells_keep_one_generation() {
    let kernel = kernel_with(
        KernelOptions {
            env: vec![(kernel::env::RLM_OUTPUT_BYTES_ENV.into(), "131072".into())],
            ..options()
        },
        null_handler(),
    );
    let pid = value(&kernel, "import os\nkept = {'answer': 42}\nos.getpid()");
    for cell in 0..200 {
        let result = run(
            &kernel,
            &format!("print('{}' * {}, end='')\nkept['answer']", cell % 10, 64 * KIB),
        );
        assert_eq!(
            (result.stdout.len(), result.result.as_deref()),
            (64 * KIB, Some("42"))
        );
    }
    assert_eq!(value(&kernel, "os.getpid()"), pid);
    assert_eq!(value(&kernel, "kept"), "{'answer': 42}");
}

#[test]
fn bridge_requests_over_4mib_keep_gen() {
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let handler: Arc<dyn HostHandler> =
        Arc::new(move |_: &str, payload: JsonMap, _: &Signal| {
            counted.fetch_add(1, Ordering::SeqCst);
            let size = payload.get("text").and_then(JsonValue::as_str).map_or(0, str::len);
            Ok(json_obj([
                ("size", JsonValue::from(size)),
                ("echo", JsonValue::from("r".repeat(64 * KIB))),
            ]))
        });
    let kernel = kernel_with(options(), handler);
    let pid = value(&kernel, "import os\nstate_value = 'survives'\nos.getpid()");
    for _ in 0..4 {
        let result = value(
            &kernel,
            &format!(
                concat!(
                    "sizes = []\nfor _ in range(64):\n",
                    "    reply = await rlm.host_request('test.echo', {{'text': 'q' * {}}})\n",
                    "    sizes.append((reply['size'], len(reply['echo'])))\n",
                    "set(sizes), len(sizes)",
                ),
                64 * KIB,
            ),
        );
        assert_eq!(result, format!("({{({}, {})}}, 64)", 64 * KIB, 64 * KIB));
    }
    assert_eq!(requests.load(Ordering::SeqCst), 256);
    assert_eq!(value(&kernel, "os.getpid()"), pid);
    assert_eq!(value(&kernel, "state_value"), "'survives'");
}

#[test]
fn single_output_over_frame_is_cut() {
    let kernel = kernel_with(
        KernelOptions {
            env: vec![(kernel::env::RLM_OUTPUT_BYTES_ENV.into(), (4 * MIB).to_string())],
            ..options()
        },
        null_handler(),
    );
    let pid = value(&kernel, "import os\nbefore = 'kept'\nos.getpid()");
    let result = run(
        &kernel,
        concat!(
            "import sys\nprint('h' + 'x' * (3 * 1024 * 1024) + 't')\n",
            "print('\\u00e9' * (1024 * 1024), file=sys.stderr)\n7",
        ),
    );
    assert_eq!(result.result.as_deref(), Some("7"));
    assert!(result.stdout.len() < MIB);
    assert!(result.stdout.starts_with("hxxx") && result.stdout.trim_end().ends_with("xxxt"));
    assert!(result.stdout.contains("characters cut to fit the 1 MiB protocol frame"));
    assert!(result.stderr.contains("characters cut to fit the 1 MiB protocol frame"));
    assert_eq!(value(&kernel, "os.getpid(), before"), format!("({pid}, 'kept')"));
}

#[test]
fn raw_output_many_cells_keeps_gen() {
    let kernel = kernel();
    let pid = value(&kernel, "import os\nkept = 'raw'\nos.getpid()");
    for cell in 0..40 {
        let result = run(
            &kernel,
            &format!("os.write(1, b'{}' * {})\nkept", cell % 10, 512 * KIB),
        );
        assert_eq!(result.result.as_deref(), Some("'raw'"));
        assert_eq!(result.stdout, (cell % 10).to_string().repeat(512 * KIB));
    }
    assert_eq!(value(&kernel, "os.getpid()"), pid);
}

#[test]
fn host_bounds_accumulated_cell_output() {
    let directory = TempDir::new("kernel-flood");
    let flooding = directory.path().join("flooding.py");
    std::fs::write(
        &flooding,
        [
            "import json, os, sys",
            "private = '--protocol-fds' in sys.argv",
            "out = os.fdopen(3, 'w') if private else sys.stdout",
            "def emit(**frame):",
            "    out.write(json.dumps(frame) + '\\n'); out.flush()",
            "emit(event='ready')",
            "for line in (os.fdopen(4) if private else sys.stdin):",
            "    request = json.loads(line)",
            "    if request.get('request') == 'execute':",
            concat!(
                "        for _ in range(12): emit(event='stdout', id=request['id'], ",
                "text='s' * (900 * 1024))",
            ),
            "        emit(event='result', id=request['id'], result=str(len(request['code'])))",
            "    emit(event='done', id=request['id'], status='ok')",
        ]
        .join("\n"),
    )
    .unwrap();
    let kernel = kernel_with(KernelOptions::new(directory.path(), &flooding), null_handler());
    for _ in 0..3 {
        let result = run(&kernel, "1234");
        assert_eq!(result.result.as_deref(), Some("4"));
        assert_eq!(
            result.stdout,
            format!(
                "{}\n[... further output dropped: over the RLM kernel's 4 MiB \
                 per-cell output limit ...]\n",
                "s".repeat(4 * MIB)
            )
        );
    }
    assert!(kernel.is_running());
}

fn limited(memory: u64, cpu: u64) -> Kernel {
    kernel_with(
        KernelOptions {
            limits: LimitOverrides {
                max_memory_mb: Some(memory),
                max_cpu_seconds: Some(cpu),
            },
            ..options()
        },
        null_handler(),
    )
}

#[test]
fn default_limits_reach_kernel() {
    let kernel = limited(4096, 1800);
    let result = value(
        &kernel,
        concat!(
            "import resource\ndata = bytearray(200 * 1024 * 1024)\nsum(range(2_000_000))\n",
            "(resource.getrlimit(resource.RLIMIT_DATA), ",
            "resource.getrlimit(resource.RLIMIT_CPU)[0] > 0, len(data))",
        ),
    );
    assert_eq!(
        result,
        format!("(({}, {}), True, {})", 4096 * MIB, 4096 * MIB, 200 * MIB)
    );
    let unlimited = limited(0, 0);
    assert_eq!(
        value(
            &unlimited,
            concat!(
                "import resource\n",
                "resource.getrlimit(resource.RLIMIT_DATA)[0] != 4096 * 1024 * 1024 ",
                "and resource.getrlimit(resource.RLIMIT_CPU)[0] == resource.RLIM_INFINITY",
            ),
        ),
        "True"
    );
}

#[test]
fn memory_limit_in_band_keeps_state() {
    let kernel = limited(256, 0);
    run(&kernel, "kept = 'still here'");
    let failed = run(&kernel, "hog = bytearray(512 * 1024 * 1024)")
        .error
        .unwrap();
    assert_eq!(failed.ename, "MemoryError");
    assert!(
        failed
            .evalue
            .contains("RLM kernel exceeded its memory limit (256 MiB per process")
    );
    assert_eq!(
        value(&kernel, "(kept, 'hog' in globals(), 6 * 7)"),
        "('still here', False, 42)"
    );
    let raise_limit = run(
        &kernel,
        "import resource\nresource.setrlimit(resource.RLIMIT_DATA, \
         (resource.RLIM_INFINITY, resource.RLIM_INFINITY))",
    );
    assert_eq!(raise_limit.status, Status::Error);
}

#[test]
fn memory_exit_reported_and_replaced() {
    let kernel = limited(256, 1800);
    run(&kernel, "before = 1");
    let error = failure(&kernel, "import os\nos._exit(86)");
    assert_eq!(
        error.message(),
        concat!(
            "RLM kernel exceeded its memory limit (256 MiB per process, ULTRON_RLM_MAX_MEMORY_MB) ",
            "and was stopped; the next cell starts a fresh kernel without earlier Python state",
        )
    );
    assert_eq!(value(&kernel, "('before' in globals(), 1 + 1)"), "(False, 2)");
}

#[test]
fn cpu_limit_stops_python_loop() {
    let kernel = limited(4096, 1);
    run(&kernel, "kept = 5");
    let burned = run(&kernel, "while True:\n    pass").error.unwrap();
    assert_eq!(burned.ename, "RlmCpuLimitExceeded");
    assert!(burned.evalue.contains("exceeded its CPU limit of 1 CPU-seconds"));
    assert_eq!(value(&kernel, "sum(range(100_000)) and kept"), "5");
}

#[test]
fn cpu_backstop_kills_unstoppable_cell() {
    let kernel = Arc::new(limited(4096, 1));
    let expected = KernelError::new(concat!(
        "RLM kernel exceeded its CPU limit (1 CPU-seconds per cell, ULTRON_RLM_MAX_CPU_SECONDS) ",
        "and was stopped; the next cell starts a fresh kernel without earlier Python state",
    ));
    let swallow = concat!(
        "while True:\n    try:\n        while True:\n            pass\n",
        "    except BaseException:\n        pass",
    );
    let bounded = |code: &'static str| {
        let (sender, receiver) = mpsc::channel();
        let running = kernel.clone();
        std::thread::spawn(move || {
            let _ = sender.send(running.execute(code, None, None));
        });
        receiver.recv_timeout(HANG_GUARD).unwrap_or_else(|_| {
            kernel.shutdown();
            panic!("no CPU backstop for {code}")
        })
    };
    assert_eq!(bounded(swallow), Err(expected.clone()));
    assert_eq!(value(&kernel, "1 + 1"), "2");
    assert_eq!(bounded("sum(range(10 ** 12))"), Err(expected));
    assert_eq!(value(&kernel, "2 + 2"), "4");
}

#[test]
fn limits_propagate_to_subprocesses() {
    let kernel = limited(256, 2);
    let code = concat!(
        "import subprocess, sys\n",
        "code = 'import resource; print(resource.getrlimit(resource.RLIMIT_DATA)[0], ",
        "resource.getrlimit(resource.RLIMIT_CPU)[0], ",
        "resource.getrlimit(resource.RLIMIT_CORE)[1]); bytearray(512 * 1024 * 1024)'\n",
        "child = subprocess.run([sys.executable, '-c', code], capture_output=True, text=True)\n",
        "data, cpu, core = map(int, child.stdout.split())\n",
        "(data, 0 < cpu < 60, child.returncode != 0, 'MemoryError' in child.stderr, core)",
    );
    assert_eq!(
        value(&kernel, code),
        format!("({}, True, True, True, 0)", 256 * MIB)
    );
}

#[test]
fn env_reaches_python_no_credentials() {
    let kernel = kernel_with(
        KernelOptions {
            env: vec![
                ("EXTRA_TOKEN".into(), "explicit".into()),
                ("PLAIN_EXTRA".into(), "1".into()),
            ],
            ..options()
        },
        null_handler(),
    );
    assert_eq!(
        value(
            &kernel,
            "import os\n[os.environ.get(name) for name in \
             ('NO_COLOR', 'PYTHONDONTWRITEBYTECODE', 'ULTRON_RLM_OUTPUT_BYTES', \
              'EXTRA_TOKEN', 'PLAIN_EXTRA')]"
        ),
        "['1', '1', '20000', 'explicit', '1']"
    );
    assert_eq!(
        value(&kernel, "os.getcwd()"),
        format!("'{}'", env!("CARGO_MANIFEST_DIR"))
    );
    assert_eq!(value(&kernel, "os.getpgrp() == os.getpid()"), "True");
}

#[test]
fn interrupt_active_keeps_pid_and_vars() {
    let kernel = Arc::new(kernel_with(options(), null_handler()));
    run(&kernel, "kept = 'alive_across_interrupt'");
    let pid_before = kernel.pid().unwrap();

    let directory = TempDir::new("kernel-interrupt");
    for (label, body) in [
        ("async", "import asyncio\nawait asyncio.sleep(30)"),
        ("sync", "while True:\n    pass"),
    ] {
        let entered = directory.path().join(label);
        let code = format!(
            "open({:?}, 'w').close()\n{body}",
            entered.display().to_string()
        );
        let (tx, rx) = mpsc::channel();
        let running = kernel.clone();
        std::thread::spawn(move || {
            let _ = tx.send(running.execute(&code, None, None));
        });

        wait_until(&format!("{label} cell starts running"), || entered.exists());
        assert!(kernel.interrupt_active(), "{label} cell must be active");

        let outcome = rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("{label} cell did not unwind after interrupt_active"))
            .unwrap_or_else(|err| panic!("{label} interrupt killed kernel: {err}"));
        assert_eq!(outcome.status, Status::Error, "{label} cell should error");

        let err = outcome.error.unwrap();
        assert!(
            err.ename == "CancelledError" || err.ename == "KeyboardInterrupt",
            "{label} unexpected error: {err:?}"
        );
        assert_eq!(kernel.pid(), Some(pid_before));
        assert_eq!(value(&kernel, "kept"), "'alive_across_interrupt'");
    }
}

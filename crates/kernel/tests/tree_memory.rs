//! Whole-tree memory cap tests: pure fixture replay, watchdog enforcement, and fake cgroup scope.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kernel::tree_memory::{
    cgroup_oom_kills, cgroup_pids, cgroup_scope_command, kernel_tree_memory_limit,
    tree_memory_backend, tree_memory_limit_message, watchdog_poll_ms,
};
use kernel::{
    HostHandler, Kernel, KernelOptions, LimitOverrides, Signal, Status, TreeMemoryBackend,
    TreeMemoryOptions,
};
use ultron_json::{JsonEncode, JsonMap, JsonValue};

use crate::common::{TempDir, json_obj, runtime_path, test_options};

const HANG_GUARD: Duration = Duration::from_secs(120);

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/tree-memory.json");
    ultron_json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn null_handler() -> Arc<dyn HostHandler> {
    Arc::new(|_: &str, _: JsonMap, _: &Signal| Ok(JsonValue::Null))
}

fn options(backend: &str, cap_mb: u64) -> KernelOptions {
    let mut options = test_options(env!("CARGO_MANIFEST_DIR"), runtime_path());
    options.limits = LimitOverrides {
        max_memory_mb: Some(256),
        max_cpu_seconds: Some(0),
    };
    options.tree_memory = Some(TreeMemoryOptions {
        max_mb: Some(cap_mb),
        backend: Some(backend.into()),
        ..TreeMemoryOptions::default()
    });
    options
}

fn kernel(backend: &str, cap_mb: u64) -> Kernel {
    Kernel::new(options(backend, cap_mb), null_handler()).unwrap()
}

fn value(kernel: &Kernel, code: &str) -> String {
    let result = kernel
        .execute(code, None, None)
        .unwrap_or_else(|error| panic!("{code}: {error}"));
    assert_eq!(result.status, Status::Ok, "{code}: {result:?}");
    result.result.unwrap_or_default()
}

fn stat(pid: i32) -> Option<(String, i32)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &text[text.rfind(')')? + 2..];
    let mut fields = rest.split(' ');
    Some((fields.next()?.to_string(), fields.next()?.parse().ok()?))
}

fn gone(pid: i32) -> bool {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        match stat(pid) {
            None => return true,
            Some((state, _)) if state == "Z" => return true,
            _ if Instant::now() >= deadline => return false,
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn daemon_pid(file: &Path) -> i32 {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        if let Some(pid) = std::fs::read_to_string(file)
            .ok()
            .and_then(|text| text.parse().ok())
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "the daemon never wrote its pid");
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct Reaper(i32, PathBuf);

impl Drop for Reaper {
    fn drop(&mut self) {
        let marker = self.1.to_string_lossy().into_owned();
        let ours = std::fs::read(format!("/proc/{}/cmdline", self.0))
            .is_ok_and(|cmdline| String::from_utf8_lossy(&cmdline).contains(&marker));
        if ours && self.0 > 1 {
            let _ = proc_shim::kill(self.0, proc_shim::sys::SIGKILL);
        }
    }
}

fn json_str(text: &str) -> String {
    ultron_json::stringify_exact(&JsonValue::from(text))
}

fn double_fork(pid_file: &Path, code: &str) -> String {
    let daemon = format!(
        "import os\nopen({:?}, 'w').write(str(os.getpid()))\n{code}",
        pid_file.to_str().unwrap()
    );
    let launcher = [
        "import os, sys".to_string(),
        "if os.fork() == 0:".into(),
        "    os.setsid()".into(),
        "    if os.fork() == 0:".into(),
        format!(
            "        os.execv(sys.executable, [sys.executable, '-c', {}])",
            json_str(&daemon)
        ),
        "    os._exit(0)".into(),
        "os.wait()".into(),
    ]
    .join("\n");
    format!(
        "import subprocess, sys\nsubprocess.run([sys.executable, '-c', {}], check=True)",
        json_str(&launcher)
    )
}

fn hogs(count: u32, mb: u32) -> String {
    [
        "import subprocess, sys, time".to_string(),
        format!("code = \"import time\\nb = b'x' * ({mb} * 1024 * 1024)\\ntime.sleep(60)\""),
        format!(
            "procs = [subprocess.Popen([sys.executable, '-c', code]) for _ in range({count})]"
        ),
        "for p in procs: p.wait()".into(),
        "'finished'".into(),
    ]
    .join("\n")
}

#[test]
fn tree_memory_config_matches_fixture() {
    let data = fixture();
    for case in data.get("limits").unwrap().as_array().unwrap() {
        let env = case
            .get("env")
            .and_then(|e| e.get(kernel::env::RLM_MAX_TREE_MEMORY_MB_ENV))
            .and_then(JsonValue::as_str);
        let per_proc = case.get("perProcess").unwrap().as_u64().unwrap();
        let override_mb = case.get("override").and_then(JsonValue::as_u64);

        let got = match kernel_tree_memory_limit(env, per_proc, override_mb) {
            Ok(val) => json_obj([("ok", JsonValue::from(val))]),
            Err(error) => json_obj([("error", JsonValue::from(error.message()))]),
        };
        assert_eq!(got, *case.get("result").unwrap(), "{case}");
    }
    for case in data.get("backends").unwrap().as_array().unwrap() {
        let cap = case.get("cap").unwrap().as_u64().unwrap();
        let req = case.get("requested").and_then(JsonValue::as_str);
        let got = tree_memory_backend(cap, req, || panic!("probed for {case}"));
        assert_eq!(
            got.name(),
            case.get("result").unwrap().as_str().unwrap(),
            "{case}"
        );
    }
    for case in data.get("scopeCommand").unwrap().as_array().unwrap() {
        let cap = case.get("cap").unwrap().as_u64().unwrap();
        assert_eq!(
            cgroup_scope_command(cap).to_json(),
            *case.get("command").unwrap()
        );
    }
    for case in data.get("polls").unwrap().as_array().unwrap() {
        let bytes = case.get("bytes").unwrap().as_u64().unwrap();
        let cap = case.get("cap").unwrap().as_u64().unwrap();
        assert_eq!(
            watchdog_poll_ms(bytes, cap),
            case.get("result").unwrap().as_u64().unwrap(),
            "{case}"
        );
    }
    assert_eq!(
        tree_memory_backend(100, Some("cgroup"), || true),
        TreeMemoryBackend::Cgroup
    );
    assert_eq!(
        tree_memory_backend(100, None, || true),
        TreeMemoryBackend::Cgroup
    );
    assert_eq!(
        tree_memory_backend(100, Some("bogus"), || false),
        TreeMemoryBackend::Watchdog
    );
    assert_eq!(
        tree_memory_backend(100, Some(" Auto "), || false),
        TreeMemoryBackend::Watchdog
    );
}

#[test]
fn cgroup_files_match_fixture() {
    let dir = TempDir::new("kernel-tm-cgroup");
    let data = fixture();
    for case in data.get("cgroups").unwrap().as_array().unwrap() {
        let name = case.get("name").unwrap().as_str().unwrap();
        let path = dir.path().join(name);
        if name == "pids" {
            std::fs::create_dir_all(path.join("child/grandchild")).unwrap();
            std::fs::write(path.join("cgroup.procs"), "12\n34\nx\n\n56").unwrap();
            std::fs::write(path.join("child/cgroup.procs"), "78\n").unwrap();
            std::fs::write(path.join("child/grandchild/cgroup.procs"), "90\n").unwrap();
            let mut pids = cgroup_pids(&path);
            pids.sort_unstable();
            assert_eq!(pids.to_json(), *case.get("pids").unwrap());
            assert_eq!(
                cgroup_pids(&dir.path().join("gone")).to_json(),
                *case.get("gone").unwrap()
            );
            continue;
        }
        if let Some(events) = case.get("events").and_then(JsonValue::as_str) {
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("memory.events"), events).unwrap();
        }
        assert_eq!(
            cgroup_oom_kills(&path).to_json(),
            *case.get("kills").unwrap(),
            "{case}"
        );
    }
}

#[test]
fn tree_memory_limit_message_format() {
    assert_eq!(
        tree_memory_limit_message(320, TreeMemoryBackend::Watchdog),
        concat!(
            "RLM kernel process tree exceeded its memory limit (320 MiB total across the kernel ",
            "and every process its cells started, ULTRON_RLM_MAX_TREE_MEMORY_MB, enforced by host ",
            "watchdog) and was stopped; the next cell starts a fresh kernel without earlier Python ",
            "state"
        )
    );
    let cgroup_msg = tree_memory_limit_message(64, TreeMemoryBackend::Cgroup);
    assert!(cgroup_msg.contains("(64 MiB total"));
    assert!(cgroup_msg.contains("enforced by cgroup MemoryMax)"));
}

#[test]
fn watchdog_stops_tree_over_cap() {
    let kernel = kernel("watchdog", 160);
    assert_eq!(value(&kernel, "kept = 1\n'ok'"), "'ok'");
    assert_eq!(
        kernel.tree_memory_backend(),
        Some(TreeMemoryBackend::Watchdog)
    );
    let (bytes, cap) = kernel.memory_usage().unwrap();
    assert!(bytes > 0);
    assert_eq!(cap, Some(160 * 1024 * 1024));
    let error = kernel
        .execute(&hogs(3, 70), None, None)
        .expect_err("the tree was not stopped");
    assert_eq!(
        error.message(),
        tree_memory_limit_message(160, TreeMemoryBackend::Watchdog)
    );
    assert_eq!(value(&kernel, "('kept' in globals(), 6 * 7)"), "(False, 42)");
}

#[test]
fn watchdog_leaves_modest_cells_alone() {
    let kernel = kernel("watchdog", 256);
    let code = [
        "import subprocess, sys",
        "data = bytearray(60 * 1024 * 1024)",
        concat!(
            "out = subprocess.run([sys.executable, '-c', ",
            "\"b = b'x' * (60 * 1024 * 1024); print(len(b))\"], ",
            "capture_output=True, text=True)",
        ),
        "(len(data) // 2**20, out.stdout.strip())",
    ]
    .join("\n");
    assert_eq!(
        value(&kernel, &code),
        format!("(60, '{}')", 60 * 1024 * 1024)
    );
    assert_eq!(value(&kernel, "1 + 1"), "2");
}

#[test]
fn watchdog_kills_double_forked_hog() {
    let kernel = kernel("watchdog", 120);
    let dir = TempDir::new("kernel-tm-hog");
    let pid_file = dir.path().join("daemon.pid");
    let cell = format!(
        "{}\nimport time\ntime.sleep(60)\n'finished'",
        double_fork(
            &pid_file,
            "import time\nb = b'x' * (130 * 1024 * 1024)\ntime.sleep(60)"
        )
    );
    let error = kernel
        .execute(&cell, None, None)
        .expect_err("the tree was not stopped");
    assert_eq!(
        error.message(),
        tree_memory_limit_message(120, TreeMemoryBackend::Watchdog)
    );
    let pid = daemon_pid(&pid_file);
    let _reaper = Reaper(pid, pid_file);
    assert!(gone(pid), "the escaped daemon outlived the tree");
    assert_eq!(value(&kernel, "1 + 1"), "2");
}

#[test]
fn double_forked_daemon_adopted_stopped() {
    let kernel = kernel("watchdog", 512);
    let dir = TempDir::new("kernel-tm-adopt");
    let pid_file = dir.path().join("daemon.pid");
    let cell = format!(
        "{}\n'started'",
        double_fork(&pid_file, "import time\ntime.sleep(60)")
    );
    assert_eq!(value(&kernel, &cell), "'started'");
    let pid = daemon_pid(&pid_file);
    let _reaper = Reaper(pid, pid_file);
    let kernel_pid = value(&kernel, "__import__('os').getpid()");
    assert_eq!(kernel_pid, stat(pid).unwrap().1.to_string());
    kernel.shutdown();
    assert!(gone(pid));
}

#[test]
fn cow_pages_are_counted_once() {
    let kernel = kernel("watchdog", 160);
    let worker = [
        "import os, time",
        "b = bytearray(100 * 1024 * 1024)",
        "for i in range(0, len(b), 4096): b[i] = 1",
        "kids = []",
        "for _ in range(4):",
        "    pid = os.fork()",
        "    if pid == 0:",
        "        time.sleep(3)",
        "        os._exit(0)",
        "    kids.append(pid)",
        "for pid in kids: os.waitpid(pid, 0)",
        "print('done')",
    ]
    .join("\n");
    let code = format!(
        concat!(
            "import subprocess, sys\n",
            "out = subprocess.run([sys.executable, '-c', {}], capture_output=True, text=True)\n",
            "(out.returncode, out.stdout.strip())",
        ),
        json_str(&worker),
    );
    assert_eq!(value(&kernel, &code), "(0, 'done')");
}

fn fake_launcher(dir: &Path, memory_max: &str) -> (PathBuf, PathBuf) {
    let log = dir.join("launcher.log");
    let script = dir.join("systemd-run");
    let body = format!(
        concat!(
            "#!/bin/sh\n",
            "for arg in \"$@\"; do printf '%s\\n' \"$arg\" >> '{log}'; done\n",
            "echo --end-- >> '{log}'\n",
            "while [ \"$1\" != \"--\" ]; do shift; done\n",
            "shift\n",
            "if [ \"$1\" = /bin/sh ]; then echo {memory_max}; exit 0; fi\n",
            "exec \"$@\"\n",
        ),
        log = log.display(),
        memory_max = memory_max,
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (script, log)
}

fn calls(log: &Path) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    text.split("--end--\n")
        .filter(|call| !call.is_empty())
        .map(|call| call.lines().map(str::to_string).collect())
        .collect()
}

fn options_with_launcher(launcher: &Path) -> KernelOptions {
    let mut opts = options("cgroup", 64);
    opts.tree_memory.as_mut().unwrap().launcher = launcher.to_path_buf();
    opts
}

fn kernel_python() -> String {
    kernel::env::python(|name| std::env::var(name).ok())
}

#[test]
fn cgroup_scope_wraps_kernel() {
    let dir = TempDir::new("kernel-tm-scope");
    let (launcher, log) = fake_launcher(dir.path(), "67108864");
    let mut opts = options("auto", 320);
    opts.tree_memory.as_mut().unwrap().launcher = launcher;
    let python = kernel_python();
    opts.python = Some(python.clone().into());
    let kernel = Kernel::new(opts, null_handler()).unwrap();
    assert_eq!(value(&kernel, "6 * 7"), "42");
    assert_eq!(kernel.tree_memory_backend(), Some(TreeMemoryBackend::Cgroup));

    let recorded = calls(&log);
    assert_eq!(recorded.len(), 2, "{recorded:?}");

    let mut probe = cgroup_scope_command(64)[1..].to_vec();
    probe.extend([
        "/bin/sh".into(),
        "-c".into(),
        r#"cat "/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)/memory.max""#.into(),
    ]);
    assert_eq!(recorded[0], probe);

    let mut kernel_call = cgroup_scope_command(320)[1..].to_vec();
    kernel_call.extend([
        python,
        runtime_path().to_string_lossy().into_owned(),
        "--protocol-fds".into(),
    ]);
    assert_eq!(recorded[1], kernel_call);

    let mut second_opts = options_with_launcher(&dir.path().join("systemd-run"));
    second_opts.python = Some(kernel_python().into());
    let second = Kernel::new(second_opts, null_handler()).unwrap();
    assert_eq!(value(&second, "1"), "1");
    assert_eq!(calls(&log).len(), 3);
}

#[test]
fn unusable_scope_falls_back_watchdog() {
    let dir = TempDir::new("kernel-tm-fallback");
    let (launcher, log) = fake_launcher(dir.path(), "max");
    let kernel = Kernel::new(options_with_launcher(&launcher), null_handler()).unwrap();
    assert_eq!(value(&kernel, "1 + 1"), "2");
    assert_eq!(
        kernel.tree_memory_backend(),
        Some(TreeMemoryBackend::Watchdog)
    );
    assert_eq!(calls(&log).len(), 1, "only the probe ran");

    let missing = Kernel::new(
        options_with_launcher(&dir.path().join("missing")),
        null_handler(),
    )
    .unwrap();
    assert_eq!(value(&missing, "1 + 1"), "2");
    assert_eq!(
        missing.tree_memory_backend(),
        Some(TreeMemoryBackend::Watchdog)
    );
}

#[test]
fn tree_memory_off_without_cap() {
    let plain = Kernel::new(
        test_options(env!("CARGO_MANIFEST_DIR"), runtime_path()),
        null_handler(),
    )
    .unwrap();
    assert_eq!(value(&plain, "1"), "1");
    assert_eq!(plain.tree_memory_backend(), Some(TreeMemoryBackend::Off));
    assert_eq!(plain.memory_usage().unwrap().1, None);
    let zero = kernel("cgroup", 0);
    assert_eq!(value(&zero, "1"), "1");
    assert_eq!(zero.tree_memory_backend(), Some(TreeMemoryBackend::Off));
    assert_eq!(zero.memory_usage().unwrap().1, None);
    zero.shutdown();
    assert_eq!(zero.memory_usage(), None);
}

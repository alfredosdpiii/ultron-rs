//! Sandboxed kernel integration tests under every working sandbox mechanism (bwrap, unshare).

mod common;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{TempDir, json_obj, runtime_path};
use kernel::{
    ContinuityPolicy, ExecutionResult, HostHandler, Kernel, KernelOptions, LimitOverrides, Signal,
    Status,
};
use sandbox::launcher::{Launcher, Mechanism, Policy};
use sandbox::settings::{Mode, Settings};
use ultron_json::{JsonMap, JsonValue};

const KEY: [u8; 32] = [7; 32];
const HANG_GUARD: Duration = Duration::from_secs(120);

struct Tree {
    _dir: TempDir,
    home: PathBuf,
    project: PathBuf,
    outside: PathBuf,
    session: PathBuf,
    spill: PathBuf,
}

fn tree() -> Tree {
    tree_in(Path::new(env!("CARGO_TARGET_TMPDIR")))
}

fn tree_in(base: &Path) -> Tree {
    let dir = TempDir::in_dir(base, "kernel-sandbox");
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let home = base.join("fakehome");
    let project = home.join("work/project");
    let outside = base.join("outside");
    let session = home.join(".ultron/sessions/s1");
    for path in [&project, &outside, &home.join(".ssh"), &session] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(home.join("notes.txt"), "original\n").unwrap();
    std::fs::write(home.join(".ssh/id_test"), "SECRET-KEY-MATERIAL\n").unwrap();
    std::fs::write(home.join(".ultron/auth.json"), "SECRET-AUTH\n").unwrap();
    Tree {
        _dir: dir,
        spill: home.join(".ultron/spill"),
        home,
        project,
        outside,
        session,
    }
}

fn policy(tree: &Tree) -> Policy {
    let settings = Settings {
        mode: Mode::Required,
        writable: Vec::new(),
        readable: Vec::new(),
        hidden: vec!["~/.ssh".into(), "~/.ultron".into()],
        network: false,
        env: Vec::new(),
        image: None,
    };
    let host_env: Vec<(String, String)> = vec![
        ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ("HOME".into(), tree.home.to_string_lossy().into_owned()),
        ("SECRET_TOKEN".into(), "leaked-token".into()),
    ];
    Policy::new(&settings, &tree.project, &tree.home, &[], None, &host_env)
}

fn launcher(tree: &Tree, mode: Mode, mechanism: Option<Mechanism>) -> Arc<Launcher> {
    Arc::new(Launcher::new(mode, policy(tree)).with_mechanism(mechanism))
}

fn backends() -> Vec<Mechanism> {
    let tree = tree();
    let mut out = Vec::new();
    for mechanism in [Mechanism::Bwrap, Mechanism::Unshare] {
        if Launcher::new(Mode::Required, policy(&tree)).probe(mechanism) {
            out.push(mechanism);
        } else {
            println!(
                "skip {}: not installed or not permitted on this machine",
                mechanism.name()
            );
        }
    }
    out
}

fn host_handler(cwd: PathBuf) -> Arc<dyn HostHandler> {
    Arc::new(move |kind: &str, payload: JsonMap, _: &Signal| {
        if kind != "bash" {
            return Err(format!("unexpected {kind}"));
        }
        let command = payload
            .get("command")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let output = Command::new("bash")
            .args(["-c", command])
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| error.to_string())?;
        Ok(json_obj([
            (
                "output",
                JsonValue::from(String::from_utf8_lossy(&output.stdout).into_owned()),
            ),
            ("exit_code", JsonValue::from(output.status.code().unwrap_or(-1))),
        ]))
    })
}

fn options(tree: &Tree, launcher: Arc<Launcher>) -> KernelOptions {
    let mut opts = KernelOptions::new(&tree.project, runtime_path());
    opts.sandbox = Some(launcher);
    opts.snapshot_key = Some(KEY.to_vec());
    opts.snapshot_path = Some(tree.session.join("main.snapshot"));
    opts.env = vec![(
        kernel::env::RLM_SPILL_DIR_ENV.into(),
        tree.spill.display().to_string(),
    )];
    opts
}

fn sandboxed(tree: &Tree, mechanism: Mechanism) -> Kernel {
    let opts = options(tree, launcher(tree, Mode::Required, Some(mechanism)));
    Kernel::new(opts, host_handler(tree.project.clone())).unwrap()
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

fn alive(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| !stat.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'))
}

fn live_parent_pid(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.rsplit(')').next()?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?;
    if state == "Z" {
        return None;
    }
    fields.next()?.parse().ok()
}

fn descendants(root: i32) -> Vec<i32> {
    let mut parents: Vec<(i32, i32)> = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let pid = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok());
        if let Some(pid) = pid
            && let Some(ppid) = live_parent_pid(pid)
        {
            parents.push((pid, ppid));
        }
    }

    let mut out = Vec::new();
    let mut queue = vec![root];
    while let Some(parent) = queue.pop() {
        for (pid, _) in parents.iter().filter(|(_, ppid)| *ppid == parent) {
            out.push(*pid);
            queue.push(*pid);
        }
    }
    out
}

fn python_pid(kernel: &Kernel) -> i32 {
    let root = i32::try_from(kernel.pid().unwrap()).unwrap();
    let runtime = runtime_path();
    descendants(root)
        .into_iter()
        .find(|pid| {
            std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmdline| {
                cmdline.split(|byte| *byte == 0).nth(1)
                    == Some(runtime.as_os_str().as_encoded_bytes())
            })
        })
        .expect("the sandboxed Python process")
}

fn kill(pid: i32) {
    proc_shim::kill(pid, proc_shim::sys::SIGKILL).unwrap();
}

#[test]
fn sandbox_contains_direct_io() {
    for mechanism in backends() {
        let name = mechanism.name();
        let tree = tree();
        let kernel = sandboxed(&tree, mechanism);
        let host_tmp = PathBuf::from(format!(
            "/tmp/kernel-sandbox-{}-{name}.txt",
            std::process::id()
        ));
        let code = format!(
            r"import os
def attempt(path, text='x'):
    try:
        with open(path, 'w') as handle:
            handle.write(text)
        return 'wrote'
    except OSError as error:
        return type(error).__name__
def read_file(path):
    try:
        with open(path) as handle:
            return handle.read()
    except OSError as error:
        return type(error).__name__
results = {{
    'project': attempt('inproject.txt', 'in'),
    'home_new': attempt(os.path.expanduser('~/new.txt')),
    'home_existing': attempt(os.path.expanduser('~/notes.txt'), 'clobbered'),
    'outside': attempt({outside:?}),
    'host_tmp': attempt({host_tmp:?}),
    'private_tmp': attempt('/tmp/private.txt'),
    'ssh': read_file(os.path.expanduser('~/.ssh/id_test')),
    'auth': read_file(os.path.expanduser('~/.ultron/auth.json')),
    'secret_env': os.environ.get('SECRET_TOKEN'),
    'home_env': os.environ.get('HOME'),
}}
results",
            outside = tree.outside.join("direct.txt").display().to_string(),
            host_tmp = host_tmp.display().to_string(),
        );
        let result = value(&kernel, &code);
        let leaked_tmp = host_tmp.exists();
        let _ = std::fs::remove_file(&host_tmp);
        assert_eq!(kernel.sandbox(), Some(mechanism), "{name}");
        assert!(result.contains("'project': 'wrote'"), "{name}: {result}");
        assert!(result.contains("'private_tmp': 'wrote'"), "{name}: {result}");
        assert!(!result.contains("SECRET"), "{name}: {result}");
        assert!(result.contains("'secret_env': None"), "{name}: {result}");
        assert!(
            result.contains(&format!("'home_env': '{}'", tree.home.display())),
            "{name}: {result}"
        );
        assert_eq!(
            std::fs::read_to_string(tree.project.join("inproject.txt")).unwrap(),
            "in",
            "{name}"
        );
        assert_eq!(
            std::fs::read_to_string(tree.home.join("notes.txt")).unwrap(),
            "original\n",
            "{name}: {result}"
        );
        assert!(!tree.home.join("new.txt").exists(), "{name}: {result}");
        assert!(!tree.outside.join("direct.txt").exists(), "{name}: {result}");
        assert!(!leaked_tmp, "{name}: {result}");
        for key in ["home_new", "home_existing", "outside"] {
            assert!(
                !result.contains(&format!("'{key}': 'wrote'")),
                "{name}: {key}: {result}"
            );
        }
    }
}

#[test]
fn sandbox_host_requests_and_raw() {
    for mechanism in backends() {
        let name = mechanism.name();
        let tree = tree();
        let kernel = sandboxed(&tree, mechanism);
        let marker = tree.home.join("from-host.txt");
        let code = format!(
            concat!(
                "import os\n",
                "out = await bash('echo host-side > {} && echo done')\n",
                "print('printed')\n",
                "os.write(1, b'raw1\\n')\n",
                "os.write(2, b'raw2\\n')\n",
                "str(out), out.exit_code",
            ),
            marker.display(),
        );
        let result = run(&kernel, &code);
        assert_eq!(result.status, Status::Ok, "{name}: {result:?}");
        assert_eq!(result.result.as_deref(), Some("('done', 0)"), "{name}");
        assert_eq!(result.stdout, "printed\nraw1\n", "{name}");
        assert_eq!(result.stderr, "raw2\n", "{name}");
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "host-side\n",
            "{name}"
        );
        let long = run(&kernel, "print('y' * 100_000)");
        assert_eq!(long.status, Status::Ok, "{name}");
        let spilled: Vec<_> = std::fs::read_dir(&tree.spill).unwrap().flatten().collect();
        assert_eq!(spilled.len(), 1, "{name}: {}", long.stdout.len());
        assert_eq!(
            std::fs::read_to_string(spilled[0].path()).unwrap(),
            format!("{}\n", "y".repeat(100_000)),
            "{name}"
        );
    }
}

#[test]
fn sandbox_snapshot_and_continuity() {
    for mechanism in backends() {
        let name = mechanism.name();
        let tree = tree();
        let snapshot = tree.session.join("main.snapshot");
        let writer = sandboxed(&tree, mechanism);
        value(&writer, "saved = {'rows': [1, 2]}");
        let reply = writer.snapshot(None).unwrap();
        assert_eq!(reply.result.status, Status::Ok, "{name}: {reply:?}");
        assert!(snapshot.exists(), "{name}");
        writer.shutdown();
        let reader = sandboxed(&tree, mechanism);
        assert_eq!(value(&reader, "saved"), "{'rows': [1, 2]}", "{name}");
        reader.shutdown();

        let mut opts = options(&tree, launcher(&tree, Mode::Required, Some(mechanism)));
        opts.continuity = Some(ContinuityPolicy::default());
        let kernel = Kernel::new(opts, host_handler(tree.project)).unwrap();
        value(&kernel, "total = 41");
        wait_until("checkpoint", || {
            kernel
                .checkpoint()
                .is_some_and(|ckpt| ckpt.saved.iter().any(|saved| saved == "total"))
        });
        let old = kernel.pid().unwrap();
        kill(python_pid(&kernel));
        wait_until("restart", || {
            kernel.is_running() && kernel.pid().is_some_and(|pid| pid != old)
        });
        let restarted = kernel.pid().unwrap();
        let reply = kernel.execute_cell("total + 1", None, None).unwrap();
        assert_eq!(
            reply.result.result.as_deref(),
            Some("42"),
            "{name}: {reply:?}"
        );
        assert_eq!(value(&kernel, "6 * 7"), "42", "{name}");
        assert_eq!(kernel.pid(), Some(restarted), "{name}");
        let recovery = reply.recovery.expect("recovery report");
        assert!(
            recovery.reason.starts_with("RLM kernel exited (SIGKILL)"),
            "{name}: {}",
            recovery.reason
        );
        assert_eq!(recovery.restored, ["saved", "state", "total"], "{name}");
    }
}

#[test]
fn sandbox_limits_and_exits() {
    for mechanism in backends() {
        let name = mechanism.name();
        let tree = tree();
        let mut opts = options(&tree, launcher(&tree, Mode::Required, Some(mechanism)));
        opts.limits = LimitOverrides {
            max_memory_mb: Some(256),
            max_cpu_seconds: Some(1),
        };
        let kernel = Arc::new(Kernel::new(opts, host_handler(tree.project.clone())).unwrap());
        let error = kernel
            .execute("import os\nos._exit(86)", None, None)
            .unwrap_err();
        assert!(
            error
                .message()
                .starts_with("RLM kernel exceeded its memory limit (256 MiB per process"),
            "{name}: {error}"
        );
        let running = kernel.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(running.execute("sum(range(10 ** 12))", None, None));
        });
        let outcome = receiver.recv_timeout(HANG_GUARD).unwrap_or_else(|_| {
            kernel.shutdown();
            panic!("{name}: no CPU backstop")
        });
        assert!(
            outcome
                .unwrap_err()
                .message()
                .starts_with("RLM kernel exceeded its CPU limit (1 CPU-seconds per cell"),
            "{name}"
        );
        assert_eq!(value(&kernel, "2 + 2"), "4", "{name}");

        let old = kernel.pid().unwrap();
        let entered = tree.project.join("entered");
        let (sender, receiver) = std::sync::mpsc::channel();
        let running = kernel.clone();
        let code = format!(
            "open({:?}, 'w').close()\nimport time\ntime.sleep(3600)",
            entered.display().to_string()
        );
        std::thread::spawn(move || {
            let _ = sender.send(running.execute(&code, None, None));
        });
        wait_until("the cell runs", || entered.exists());
        assert_eq!(kernel.pid(), Some(old), "{name}");
        kill(python_pid(&kernel));
        let error = receiver.recv_timeout(HANG_GUARD).unwrap().unwrap_err();
        assert!(
            error.message().starts_with("RLM kernel exited (SIGKILL)"),
            "{name}: {error}"
        );
    }
}

#[test]
fn sandbox_docker_and_off_modes() {
    let tree = tree();
    let required = Kernel::new(
        options(&tree, launcher(&tree, Mode::Required, Some(Mechanism::Docker))),
        host_handler(tree.project.clone()),
    )
    .unwrap();
    let error = required.execute("1", None, None).unwrap_err();
    assert_eq!(
        error.message(),
        concat!(
            "sandbox.mode is required but no sandbox can host the RLM kernel here ",
            "(install bubblewrap or allow unprivileged user namespaces; Docker cannot pass ",
            "the kernel's protocol descriptors)"
        )
    );
    let nothing = Kernel::new(
        options(&tree, launcher(&tree, Mode::Required, None)),
        host_handler(tree.project.clone()),
    )
    .unwrap();
    assert_eq!(nothing.execute("1", None, None).unwrap_err(), error);
    for (mode, mechanism) in [
        (Mode::Auto, Some(Mechanism::Docker)),
        (Mode::Auto, None),
        (Mode::Off, Some(Mechanism::Bwrap)),
    ] {
        let kernel = Kernel::new(
            options(&tree, launcher(&tree, mode, mechanism)),
            host_handler(tree.project.clone()),
        )
        .unwrap();
        assert_eq!(value(&kernel, "6 * 7"), "42", "{mode:?} {mechanism:?}");
        assert_eq!(kernel.sandbox(), None, "{mode:?} {mechanism:?}");
    }
}

const HELPER_ENV: &str = "KERNEL_SANDBOX_HELPER_MECHANISM";
const HELPER_BASE_ENV: &str = "KERNEL_SANDBOX_HELPER_BASE";

#[test]
fn kernel_sandbox_helper_host() {
    let Some(mechanism) = std::env::var(HELPER_ENV)
        .ok()
        .and_then(|name| Mechanism::parse(&name))
    else {
        return;
    };
    let tree = tree_in(Path::new(&std::env::var(HELPER_BASE_ENV).unwrap()));
    let kernel = sandboxed(&tree, mechanism);

    std::thread::scope(|scope| {
        scope.spawn(|| kernel.start().unwrap());
    });

    let started = kernel.pid();
    assert_eq!(value(&kernel, "6 * 7"), "42");
    assert_eq!(kernel.pid(), started);

    let root = i32::try_from(kernel.pid().unwrap()).unwrap();
    let mut pids = vec![root];
    pids.extend(descendants(root));
    let list: Vec<String> = pids.iter().map(i32::to_string).collect();
    println!("KERNEL-PIDS {}", list.join(" "));
    std::mem::forget(tree);
    kill(std::process::id().cast_signed());
}

#[test]
fn sandbox_kernel_dies_with_host() {
    for mechanism in backends() {
        let name = mechanism.name();
        let base = TempDir::in_dir(Path::new(env!("CARGO_TARGET_TMPDIR")), "kernel-sb-host");
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "kernel_sandbox_helper_host",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(HELPER_ENV, name)
            .env(HELPER_BASE_ENV, base.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = helper.stdout.take().unwrap();
        let pids: Vec<i32> = BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .find_map(|line| {
                line.split_once("KERNEL-PIDS ")
                    .map(|(_, rest)| rest)
                    .map(|rest| rest.split(' ').filter_map(|pid| pid.parse().ok()).collect())
            })
            .unwrap_or_default();
        let status = helper.wait().unwrap();
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(proc_shim::sys::SIGKILL),
            "{name}: helper host did not die by SIGKILL"
        );
        assert!(pids.len() >= 2, "{name}: {pids:?}");
        let deadline = Instant::now() + HANG_GUARD;
        while pids.iter().any(|pid| alive(*pid)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let survivors: Vec<i32> = pids.iter().copied().filter(|pid| alive(*pid)).collect();
        for pid in &survivors {
            kill(*pid);
        }
        assert!(survivors.is_empty(), "{name}: survivors {survivors:?}");
    }
}

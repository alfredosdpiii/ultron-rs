//! Launching `runtime.py` inside the session's sandbox (opt-in via [`crate::KernelOptions::sandbox`]).
//!
//! Bubblewrap and `unshare` pass inherited protocol descriptors (fd 3 and fd 4) through to the
//! child; Docker cannot, so `required` refuses Docker and `auto` runs unsandboxed. Both
//! mechanisms tie the sandbox to its parent via `PR_SET_PDEATHSIG` (which fires when the
//! spawning *thread* exits), so sandboxed kernels are spawned from one process-lifetime thread.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};

use proc_shim::SpawnSpec;
use sandbox::launcher::{Launcher, Mechanism, PathLayout, Policy, SANDBOX_PATH};
use sandbox::settings::Mode;

use crate::KernelError;
use crate::config::kernel_environment;

/// Returns the sandbox mechanism to use, `None` when unsandboxed, or an error when `required`
/// cannot be satisfied.
pub(crate) fn mechanism(launcher: &Launcher) -> Result<Option<Mechanism>, KernelError> {
    let missing_msg = concat!(
        "sandbox.mode is required but no sandbox can host the RLM kernel here ",
        "(install bubblewrap or allow unprivileged user namespaces; Docker cannot pass ",
        "the kernel's protocol descriptors)"
    );
    match launcher.mechanism() {
        Some(Mechanism::Docker) | None if launcher.mode == Mode::Required => {
            Err(KernelError::new(missing_msg))
        }
        Some(Mechanism::Docker) | None => Ok(None),
        Some(mechanism) => Ok(Some(mechanism)),
    }
}

fn environment(
    policy: &Policy,
    base: Vec<(OsString, OsString)>,
    fixed: &[(String, String)],
    extra: &[(String, String)],
) -> Vec<(String, String)> {
    let runtime_settings = base
        .into_iter()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| name.starts_with("ULTRON_"));
    let filtered = kernel_environment(policy.env.iter().cloned().chain(runtime_settings));
    let mut out: Vec<(String, String)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (name, value) in filtered
        .into_iter()
        .chain(fixed.iter().cloned())
        .chain(extra.iter().cloned())
    {
        match index.get(&name) {
            Some(&slot) => out[slot].1 = value,
            None => {
                index.insert(name.clone(), out.len());
                out.push((name, value));
            }
        }
    }
    out
}

fn push_unique(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.contains(&path) {
        list.push(path);
    }
}

fn python_paths(python: &Path, runtime: &Path) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if python.is_absolute() {
        candidates.extend(python.parent().and_then(Path::parent).map(Path::to_path_buf));
        if let Ok(real) = std::fs::canonicalize(python) {
            candidates.extend(real.parent().and_then(Path::parent).map(Path::to_path_buf));
        }
    }
    candidates.extend(
        std::fs::canonicalize(runtime)
            .ok()
            .and_then(|real| real.parent().map(Path::to_path_buf)),
    );
    let mut out = Vec::new();
    for path in candidates
        .into_iter()
        .filter_map(|path| std::fs::canonicalize(path).ok())
    {
        if path != Path::new("/") {
            push_unique(&mut out, path);
        }
    }
    out
}

fn writable_dir(dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.recursive(true).create(dir).ok()?;
    }
    std::fs::canonicalize(dir).ok()
}

pub(crate) struct Launch<'a> {
    pub launcher: &'a Launcher,
    pub mechanism: Mechanism,
    pub python: &'a Path,
    pub argv: Vec<String>,
    pub cwd: &'a Path,
    pub runtime: &'a Path,
    pub snapshot_path: Option<&'a Path>,
    pub fixed_env: Vec<(String, String)>,
    pub extra_env: &'a [(String, String)],
    pub base_env: Vec<(OsString, OsString)>,
}

/// Builds a [`SpawnSpec`] that starts `argv` under `mechanism` with the session's policy
/// extended for the kernel.
pub(crate) fn spawn_spec(launch: Launch<'_>) -> SpawnSpec {
    let mut policy = launch.launcher.policy.clone();
    policy.env = environment(&policy, launch.base_env, &launch.fixed_env, launch.extra_env);
    let spill = policy
        .env
        .iter()
        .find(|(name, _)| name == crate::env::RLM_SPILL_DIR_ENV)
        .map(|(_, value)| PathBuf::from(value.trim()))
        .filter(|dir| dir.is_absolute());
    let snapshot_dir = launch.snapshot_path.and_then(Path::parent).map(Path::to_path_buf);
    for dir in snapshot_dir.into_iter().chain(spill) {
        if let Some(dir) = writable_dir(&dir) {
            push_unique(&mut policy.writable, dir);
        }
    }
    let skills = policy
        .env
        .iter()
        .find(|(name, _)| name == crate::env::CODE_SKILLS_DIR_ENV)
        .and_then(|(_, value)| std::fs::canonicalize(value.trim()).ok());
    for path in python_paths(launch.python, launch.runtime).into_iter().chain(skills) {
        if !policy.writable.contains(&path) {
            push_unique(&mut policy.readable, path);
        }
    }

    let launch_path = policy
        .launch
        .iter()
        .find(|(name, _)| name == "PATH")
        .map_or_else(|| SANDBOX_PATH.to_owned(), |(_, value)| value.clone());
    let layout = PathLayout {
        path: launch_path.clone(),
    };
    let wrapped = policy.wrap(launch.mechanism, &layout, &launch.argv, launch.cwd);
    let program = resolve_program(&wrapped[0], &launch_path);

    SpawnSpec {
        program,
        argv: wrapped,
        env: Some(policy.launch),
        cwd: Some(launch.cwd.to_string_lossy().into_owned()),
        fd_actions: Vec::new(),
        new_pgroup: true,
        reset_signals: false,
    }
}

fn resolve_program(name: &str, path: &str) -> String {
    if name.contains('/') || name.is_empty() {
        return name.to_owned();
    }
    jsrt::process::which(name, path)
        .map(|found| found.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_owned())
}

type SpawnJob = (SpawnSpec, Vec<OwnedFd>, mpsc::Sender<std::io::Result<i32>>);

/// Spawns `spec` from the process-lifetime spawner thread so `PR_SET_PDEATHSIG` tracks the
/// host process rather than a short-lived worker thread.
pub(crate) fn spawn(spec: SpawnSpec, child_fds: Vec<OwnedFd>) -> std::io::Result<i32> {
    static SPAWNER: OnceLock<mpsc::Sender<SpawnJob>> = OnceLock::new();
    let spawner = SPAWNER.get_or_init(|| {
        let (jobs, receiver) = mpsc::channel::<SpawnJob>();
        let _ = std::thread::Builder::new()
            .name("rlm-kernel-sandbox-spawner".into())
            .spawn(move || {
                for (spec, child_fds, reply) in receiver {
                    let result = proc_shim::spawn(&spec);
                    drop(child_fds);
                    let _ = reply.send(result);
                }
            });
        jobs
    });
    let unavailable = || std::io::Error::other("the sandboxed kernel spawner thread is not running");
    let (reply, result) = mpsc::channel();
    spawner.send((spec, child_fds, reply)).map_err(|_| unavailable())?;
    result.recv().map_err(|_| unavailable())?
}

/// Finds the host pid of the Python process under sandbox `root` by matching `/proc/<pid>/cmdline`.
pub(crate) fn python_pid(root: i32, python: &Path, runtime: &Path) -> Option<i32> {
    let python = python.as_os_str().as_encoded_bytes();
    let runtime = runtime.as_os_str().as_encoded_bytes();
    crate::process::descendant_pids(root).into_iter().find(|pid| {
        std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmdline| {
            let mut args = cmdline.split(|byte| *byte == 0);
            args.next() == Some(python) && args.next() == Some(runtime)
        })
    })
}

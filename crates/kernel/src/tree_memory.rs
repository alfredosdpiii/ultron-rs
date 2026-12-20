//! Whole-tree memory cap for a kernel: the kernel plus every process its cells spawn.
//!
//! - `Cgroup`: transient systemd user scope (`MemoryMax`, `MemorySwapMax=0`).
//! - `Watchdog`: sums proportional memory of the descendant tree from `/proc` and kills the
//!   tree when it exceeds the cap.
//! - `Off`: no tree cap (cap is 0, or non-Linux).

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use crate::KernelError;

const PROBE_BYTES: u64 = 64 * 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeMemoryBackend {
    Cgroup,
    Watchdog,
    Off,
}

impl TreeMemoryBackend {
    pub fn name(self) -> &'static str {
        match self {
            TreeMemoryBackend::Cgroup => "cgroup",
            TreeMemoryBackend::Watchdog => "watchdog",
            TreeMemoryBackend::Off => "off",
        }
    }
}

/// Resolves the tree memory cap in MiB from `override_mb`, else `ULTRON_RLM_MAX_TREE_MEMORY_MB`,
/// else twice `per_process_mb`; 0 disables. Values past `2^53 - 1` fail.
pub fn kernel_tree_memory_limit(
    env_value: Option<&str>,
    per_process_mb: u64,
    override_mb: Option<u64>,
) -> Result<u64, KernelError> {
    let error = || KernelError::new("RLM maxTreeMemoryMb must be a non-negative integer");
    let fallback = per_process_mb.checked_mul(2).ok_or_else(error)?;
    let value = match override_mb {
        Some(value) => value,
        None => match env_value.map(jsrt::string::trim) {
            Some(text) if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) => {
                text.parse::<u64>().unwrap_or(u64::MAX)
            }
            _ => fallback,
        },
    };
    if value > jsrt::number::MAX_SAFE_INTEGER as u64 {
        return Err(error());
    }
    Ok(value)
}

/// Selects the tree memory backend from `requested` (`auto|cgroup|watchdog|off`).
pub fn tree_memory_backend(
    cap_mb: u64,
    requested: Option<&str>,
    cgroup_available: impl FnOnce() -> bool,
) -> TreeMemoryBackend {
    if cap_mb == 0 || !cfg!(target_os = "linux") {
        return TreeMemoryBackend::Off;
    }
    let choice = requested.map_or_else(String::new, |text| jsrt::string::trim(text).to_lowercase());
    match choice.as_str() {
        "off" => TreeMemoryBackend::Off,
        "watchdog" => TreeMemoryBackend::Watchdog,
        _ if cgroup_available() => TreeMemoryBackend::Cgroup,
        _ => TreeMemoryBackend::Watchdog,
    }
}

static PROBES: LazyLock<Mutex<HashMap<OsString, bool>>> = LazyLock::new(Mutex::default);

/// Probes once per launcher program whether `program` (`systemd-run`) can start a capped
/// transient user scope on this machine.
pub fn cgroup_scope_available(program: &OsStr) -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    let mut probes = jsrt::sync::lock(&PROBES);
    if let Some(known) = probes.get(program) {
        return *known;
    }
    let available = probe(program);
    probes.insert(program.to_os_string(), available);
    available
}

fn probe(program: &OsStr) -> bool {
    let mut args: Vec<String> = cgroup_scope_command(PROBE_BYTES / (1024 * 1024))[1..].to_vec();
    args.extend([
        "/bin/sh".into(),
        "-c".into(),
        r#"cat "/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)/memory.max""#.into(),
    ]);
    let bound = signals::child::Bound {
        timeout: Some(PROBE_TIMEOUT),
        ..Default::default()
    };
    let mut command = Command::new(program);
    command.args(&args).stdout(Stdio::piped()).stderr(Stdio::null());
    signals::child::run(&mut command, None, bound).is_ok_and(|out| {
        let text = String::from_utf8_lossy(&out.stdout);
        let trimmed = jsrt::string::trim(&text);
        out.success() && trimmed == PROBE_BYTES.to_string()
    })
}

/// Command prefix that runs the kernel inside a capped transient scope.
pub fn cgroup_scope_command(cap_mb: u64) -> Vec<String> {
    [
        "systemd-run",
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "-p",
        &format!("MemoryMax={cap_mb}M"),
        "-p",
        "MemorySwapMax=0",
        "-p",
        "OOMPolicy=continue",
        "--",
    ]
    .map(String::from)
    .to_vec()
}

/// Error message reported when the tree memory limit stops a kernel.
pub fn tree_memory_limit_message(cap_mb: u64, backend: TreeMemoryBackend) -> String {
    let how = if backend == TreeMemoryBackend::Cgroup {
        "cgroup MemoryMax"
    } else {
        "host watchdog"
    };
    format!(
        concat!(
            "RLM kernel process tree exceeded its memory limit ({cap_mb} MiB total across ",
            "the kernel and every process its cells started, ULTRON_RLM_MAX_TREE_MEMORY_MB, ",
            "enforced by {how}) and was stopped; the next cell starts a fresh kernel ",
            "without earlier Python state"
        ),
        cap_mb = cap_mb,
        how = how,
    )
}

/// Cgroup v2 directory of `pid` from `/proc/<pid>/cgroup`, or `None`.
pub fn process_cgroup_dir(pid: i32) -> Option<PathBuf> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    cgroup_dir_of(&text)
}

/// Returns whether `dir` is a `.scope` cgroup that is neither this host process's cgroup nor
/// one of its ancestors.
pub fn is_foreign_scope(dir: &Path) -> bool {
    let Some(own) = process_cgroup_dir(std::process::id() as i32) else {
        return false;
    };
    dir.to_string_lossy().ends_with(".scope") && !own.starts_with(dir)
}

/// Extracts the cgroup v2 directory from `/proc/<pid>/cgroup` content.
pub fn cgroup_dir_of(text: &str) -> Option<PathBuf> {
    let line = text.split('\n').find(|line| line.starts_with("0::"))?;
    Some(PathBuf::from(format!("/sys/fs/cgroup{}", &line[3..])))
}

/// Reads `oom_kill` count from `dir/memory.events`, or `None` when the cgroup is gone.
pub fn cgroup_oom_kills(dir: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(dir.join("memory.events")).ok()?;
    let count = text
        .lines()
        .find_map(|line| line.strip_prefix("oom_kill "))
        .filter(|raw| raw.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(0);
    Some(count)
}

/// Lists pids in `dir/cgroup.procs` and its child cgroups.
pub fn cgroup_pids(dir: &Path) -> Vec<i32> {
    let mut pids = Vec::new();
    collect_cgroup_pids(dir, &mut pids);
    pids
}

fn collect_cgroup_pids(dir: &Path, pids: &mut Vec<i32>) {
    let Ok(text) = std::fs::read_to_string(dir.join("cgroup.procs")) else {
        return;
    };
    pids.extend(
        text.split('\n')
            .filter(|line| !line.is_empty() && line.bytes().all(|byte| byte.is_ascii_digit()))
            .filter_map(|line| line.parse::<i32>().ok()),
    );
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            collect_cgroup_pids(&entry.path(), pids);
        }
    }
}

fn parse_kib_line(line: &str, fields: &[&str]) -> Option<u64> {
    let (name, rest) = line.split_once(':')?;
    if !fields.contains(&name) {
        return None;
    }
    let value = rest
        .strip_prefix([' ', '\t'])?
        .trim_start_matches([' ', '\t'])
        .strip_suffix(" kB")?;
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse::<u64>().ok()
}

fn sum_kib(text: &str, fields: &[&str]) -> u64 {
    let kib: u64 = text
        .lines()
        .filter_map(|line| parse_kib_line(line, fields))
        .sum();
    kib * 1024
}

/// Computes `RssAnon + RssShmem + VmSwap` in bytes from `/proc/<pid>/status`.
pub fn private_rss_bytes(status: &str) -> u64 {
    sum_kib(status, &["RssAnon", "RssShmem", "VmSwap"])
}

/// Computes `Pss_Anon + Pss_Shmem + SwapPss` in bytes from `/proc/<pid>/smaps_rollup`.
pub fn proportional_bytes(rollup: &str) -> Option<u64> {
    if !rollup.lines().any(|line| line.starts_with("Pss_Anon:")) {
        return None;
    }
    Some(sum_kib(rollup, &["Pss_Anon", "Pss_Shmem", "SwapPss"]))
}

/// Proportional memory of one process in bytes; 0 when gone or a kernel thread.
pub fn process_memory_bytes(pid: i32) -> u64 {
    let fallback = || {
        std::fs::read_to_string(format!("/proc/{pid}/status"))
            .map_or(0, |text| private_rss_bytes(&text))
    };
    match std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")) {
        Err(_) => fallback(),
        Ok(rollup) => match proportional_bytes(&rollup) {
            Some(bytes) => bytes,
            None if rollup.trim().is_empty() => 0,
            None => fallback(),
        },
    }
}

/// Memory of `root` and its live descendant tree in bytes, alongside the descendant pids.
pub fn tree_memory_usage(root: i32) -> (u64, Vec<i32>) {
    let descendants = crate::process::descendant_pids(root);
    let desc_bytes: u64 = descendants
        .iter()
        .map(|pid| process_memory_bytes(*pid))
        .sum();
    (process_memory_bytes(root) + desc_bytes, descendants)
}

/// Next watchdog poll interval in milliseconds for `bytes` against `cap_bytes`.
pub fn watchdog_poll_ms(bytes: u64, cap_bytes: u64) -> u64 {
    let (bytes, cap) = (bytes as f64, cap_bytes as f64);
    if bytes >= cap * 0.7 {
        100
    } else if bytes >= cap * 0.4 {
        250
    } else {
        500
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_cgroup_never_treated_as_foreign() {
        let Some(own) = process_cgroup_dir(std::process::id() as i32) else {
            return;
        };
        assert!(!is_foreign_scope(&own));
        for ancestor in own.ancestors() {
            assert!(!is_foreign_scope(ancestor), "{}", ancestor.display());
        }
        assert!(is_foreign_scope(&own.with_file_name("run-u-kernel.scope")));
        assert!(!is_foreign_scope(&own.with_file_name("run-u-kernel.slice")));
    }

    #[test]
    fn tree_memory_text_parsers_work() {
        let rollup = "Rss:  9000 kB\nPss_Anon:   100 kB\nPss_File: 7 kB\n\
                      Pss_Shmem: 20 kB\nSwapPss:  3 kB\n";
        assert_eq!(proportional_bytes(rollup), Some(123 * 1024));
        assert_eq!(proportional_bytes("Rss: 10 kB\n"), None);
        let status = "Name:\tpython3\nRssAnon:\t   40 kB\nRssFile:\t 99 kB\n\
                      RssShmem:\t 2 kB\nVmSwap:\t 1 kB\n";
        assert_eq!(private_rss_bytes(status), 43 * 1024);
        assert_eq!(
            cgroup_dir_of("1:name=x:/a\n0::/user.slice/run-u1.scope\n"),
            Some(PathBuf::from("/sys/fs/cgroup/user.slice/run-u1.scope"))
        );
        assert_eq!(cgroup_dir_of("1:cpu:/a\n"), None);
    }
}

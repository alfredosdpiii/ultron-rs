//! Linux process inspection and process-tree termination.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::Duration;

use proc_shim::sys::{SIGINT, SIGKILL, SIGSTOP};

pub(crate) struct ProcStat {
    pub state: String,
    pub ppid: i32,
    /// Start time in clock ticks since boot, distinguishing a live process from a reused pid.
    pub start_time: u64,
}

fn stat_fields(pid: i32) -> Option<Vec<String>> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.get(stat.rfind(')')? + 2..)?;
    Some(rest.split(' ').map(str::to_string).collect())
}

/// Parent, state, and start time of one process, or `None` when gone.
pub(crate) fn process_stat(pid: i32) -> Option<ProcStat> {
    let fields = stat_fields(pid)?;
    Some(ProcStat {
        state: fields.first()?.clone(),
        ppid: fields.get(1)?.parse().ok()?,
        start_time: fields.get(19)?.parse().ok()?,
    })
}

/// CPU seconds (user + system) of one Linux process, or `None` when unavailable.
pub(crate) fn process_cpu_seconds(pid: i32) -> Option<f64> {
    let fields = stat_fields(pid)?;
    let user: f64 = fields.get(11)?.parse().ok()?;
    let system: f64 = fields.get(12)?.parse().ok()?;
    Some((user + system) / 100.0)
}

/// Live descendants of `root`, breadth first (skipping zombies).
pub(crate) fn descendant_pids(root: i32) -> Vec<i32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        let Some(stat) = process_stat(pid) else {
            continue;
        };
        if stat.state == "Z" || stat.state == "X" {
            continue;
        }
        children.entry(stat.ppid).or_default().push(pid);
    }

    let mut result = Vec::new();
    let mut queue = VecDeque::from([root]);
    while let Some(parent) = queue.pop_front() {
        for &child in children.get(&parent).map_or(&[][..], Vec::as_slice) {
            result.push(child);
            queue.push_back(child);
        }
    }
    result
}

/// Pure guard: returns `Some(pgid)` only for a positive group id other than init, own pid,
/// and own process group.
fn command_group_target(pgid: i32, own_pid: i32, own_group: i32) -> Option<i32> {
    if pgid <= 1 || pgid == own_pid || pgid == own_group {
        return None;
    }
    Some(pgid)
}

/// Pure guard: returns `Some(pid)` only for a positive pid other than init and own pid.
pub(crate) fn process_target(pid: i32, own_pid: i32) -> Option<i32> {
    if pid <= 1 || pid == own_pid {
        return None;
    }
    Some(pid)
}

/// Sends `SIGKILL` to the process group `pgid` after verifying it is not init or the host's
/// own process/group; returns whether a signal was sent.
pub fn kill_command_group(pgid: i32) -> bool {
    let own_pid = std::process::id() as i32;
    let own_group = proc_shim::getpgrp();
    match command_group_target(pgid, own_pid, own_group) {
        Some(group) => proc_shim::kill_pg(group, SIGKILL).is_ok(),
        None => false,
    }
}

fn send_signal(pid: i32, sig: i32) {
    let own = std::process::id() as i32;
    if let Some(target) = process_target(pid, own) {
        let _ = proc_shim::kill(target, sig);
    }
}

/// Sends `SIGINT` to `pid` (subject to [`process_target`]) so an active Python cell can unwind.
pub(crate) fn interrupt_process(pid: i32) -> bool {
    let own = std::process::id() as i32;
    match process_target(pid, own) {
        Some(target) => proc_shim::kill(target, SIGINT).is_ok(),
        None => false,
    }
}

/// Extra targets reached by a tree kill.
#[derive(Default)]
pub(crate) struct KillExtras<'a> {
    /// Previously observed descendants (pid to start time), killed if still the same process.
    pub known: Option<&'a HashMap<i32, u64>>,
    /// The kernel's cgroup scope: every remaining member is killed.
    pub cgroup_dir: Option<&'a Path>,
}

fn kill_descendants_until_gone(root: i32) {
    send_signal(root, SIGSTOP);
    for sweep in 0..20 {
        let pids = descendant_pids(root);
        if pids.is_empty() {
            break;
        }
        for pid in pids {
            send_signal(pid, SIGKILL);
        }
        let delay = if sweep < 5 { 2 } else { 10 };
        std::thread::sleep(Duration::from_millis(delay));
    }
}

fn kill_known_descendants(known: Option<&HashMap<i32, u64>>) {
    for (&pid, &start_time) in known.into_iter().flatten() {
        if process_stat(pid).is_some_and(|stat| stat.start_time == start_time && stat.state != "Z")
        {
            send_signal(pid, SIGKILL);
        }
    }
}

fn kill_cgroup_members(cgroup_dir: Option<&Path>) {
    let Some(dir) = cgroup_dir.filter(|dir| crate::tree_memory::is_foreign_scope(dir)) else {
        return;
    };
    let own = std::process::id() as i32;
    for pid in crate::tree_memory::cgroup_pids(dir) {
        if pid != own {
            send_signal(pid, SIGKILL);
        }
    }
}

/// Sends `SIGKILL` to `root` and every process in its tree, stopping `root` first so it cannot
/// spawn new children while descendants are swept.
pub(crate) fn kill_process_tree(
    root: i32,
    owns_process_group: bool,
    root_alive: bool,
    extras: KillExtras<'_>,
) {
    if root_alive {
        kill_descendants_until_gone(root);
    }
    if owns_process_group {
        kill_command_group(root);
    }
    if root_alive {
        send_signal(root, SIGKILL);
    }
    kill_known_descendants(extras.known);
    kill_cgroup_members(extras.cgroup_dir);
}

#[cfg(test)]
mod tests {
    use super::command_group_target;

    #[test]
    fn guard_refuses_host_and_special_pgids() {
        let (own_pid, own_group) = (4242, 4000);
        for refused in [0, -1, -4242, 1, own_pid, own_group, i32::MIN] {
            assert_eq!(
                command_group_target(refused, own_pid, own_group),
                None,
                "{refused}"
            );
        }
        for allowed in [2, 4001, 4243, i32::MAX] {
            assert_eq!(
                command_group_target(allowed, own_pid, own_group),
                Some(allowed)
            );
        }
    }
}

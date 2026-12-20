//! Single ownership of a storage file (daemon::owner): a second claimant is refused with the owner's pid while
//! the owner lives, and a dead owner's lock is taken over. The dead owner is a real process killed with SIGKILL:
//! this test binary re-runs itself as the holder.
#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

mod common;

use daemon::owner::{OwnerError, OwnerLock, owner_path, recorded_owner};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::Duration;

const HOLDER_ENV: &str = "DAEMON_OWNER_TEST_HOLD";
/// How long a refusal waits for the owner's record: one a loaded machine still meets.
const GRACE: Duration = Duration::from_secs(30);

/// Run as the holder process: take ownership of the file named by the environment, announce it, then wait to be
/// killed.
#[test]
fn daemon_owner_holder_process() {
    let Ok(target) = std::env::var(HOLDER_ENV) else { return };
    let _lock = OwnerLock::acquire(std::path::Path::new(&target), Duration::ZERO).unwrap();
    println!("held");
    // Held until the parent kills this process.
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[test]
fn daemon_owner_second_claimant_is_refused_with_the_owner_pid() {
    let dir = crate::common::tempdir().unwrap();
    let target = dir.path().join("s.jsonl");
    let first = OwnerLock::acquire(&target, GRACE).unwrap();
    assert_eq!(first.path(), owner_path(&target));
    assert_eq!(recorded_owner(&target), Some(std::process::id()));
    match OwnerLock::acquire(&target, GRACE) {
        Err(OwnerError::InUse { pid }) => assert_eq!(pid, Some(std::process::id())),
        other => panic!("a second claimant must be refused, got {other:?}"),
    }
    drop(first);
    assert_eq!(recorded_owner(&target), None, "a released lock leaves no owner record");
    let again = OwnerLock::acquire(&target, GRACE).unwrap();
    assert_eq!(recorded_owner(&target), Some(std::process::id()));
    drop(again);
}

#[test]
fn daemon_owner_dead_owner_lock_is_adopted() {
    let dir = crate::common::tempdir().unwrap();
    let target = dir.path().join("s.jsonl");
    let mut holder = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "daemon_owner_holder_process",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(HOLDER_ENV, &target)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let held = BufReader::new(holder.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .any(|line| line.ends_with("held"));
    assert!(held, "the holder never took ownership");
    assert_eq!(recorded_owner(&target), Some(holder.id()));
    match OwnerLock::acquire(&target, GRACE) {
        Err(OwnerError::InUse { pid }) => assert_eq!(pid, Some(holder.id())),
        other => panic!("a live owner must refuse, got {other:?}"),
    }
    holder.kill().unwrap();
    holder.wait().unwrap();
    // The dead owner's record is still there, but its lock went with it.
    assert_eq!(recorded_owner(&target), Some(holder.id()));
    let adopted = OwnerLock::acquire(&target, GRACE).unwrap();
    assert_eq!(recorded_owner(&target), Some(std::process::id()));
    drop(adopted);
}

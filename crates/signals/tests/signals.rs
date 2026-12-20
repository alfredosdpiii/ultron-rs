//! Process-wide signal installation tests (own test binary because `install` is once per process).

use signals::{Sig, install, raise, received, set_handler};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

#[test]
fn signals_unblocked_and_dispatched() {
    install().unwrap();
    let status = std::process::Command::new("grep")
        .args(["SigBlk", "/proc/self/status"])
        .output()
        .unwrap();
    let line = String::from_utf8(status.stdout).unwrap();
    let hex = line.split(':').nth(1).unwrap().trim();
    let blocked = u64::from_str_radix(hex, 16).unwrap();

    for signal in [Sig::SIGINT, Sig::SIGTERM, Sig::SIGHUP] {
        let mask = 1u64 << (signal as i32 - 1);
        assert_eq!(blocked & mask, 0, "{signal} blocked in child: {line}");
    }

    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    set_handler(Arc::new(move |signal| {
        tx.lock().unwrap().send(signal).unwrap();
    }));
    raise(Sig::SIGHUP).unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), Sig::SIGHUP);
    assert_eq!(received(), Some(Sig::SIGHUP));
}

#[test]
fn pid_alive_checks_kill_zero_and_eperm() {
    assert!(signals::pid_alive(std::process::id()));
    assert!(signals::pid_alive(1));
    assert!(!signals::pid_alive(0));
    assert!(!signals::pid_alive(u32::MAX));

    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    assert!(!signals::pid_alive(pid));
}

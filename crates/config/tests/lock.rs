use std::time::{Duration, Instant, SystemTime};

use config::lock::{Options, Retry, SYNC, Until, acquire};
use ultron_json::JsonValue;

use crate::common::TempDir;

fn once(stale: Duration, update: Option<Duration>) -> Options {
    Options {
        stale,
        retry: Retry {
            until: Until::Tries(1),
            ..SYNC.retry
        },
        update,
    }
}

#[test]
fn lock_held_refused_and_freed_on_drop() {
    let dir = TempDir::new("lock-held");
    let path = dir.path().join("file.lock");
    let held = acquire(&path, SYNC).unwrap();
    let error = acquire(&path, once(Duration::from_secs(10), None)).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(error.to_string(), "Lock file is already being held");
    drop(held);
    assert!(!path.exists());
    acquire(&path, SYNC).unwrap();
}

#[test]
fn lock_stale_is_taken_over() {
    let dir = TempDir::new("lock-stale");
    let path = dir.path().join("file.lock");
    std::fs::create_dir(&path).unwrap();
    let old = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::open(&path).unwrap().set_modified(old).unwrap();
    acquire(&path, once(Duration::from_secs(10), None)).unwrap();
}

#[test]
fn lock_update_keeps_lock_fresh() {
    let dir = TempDir::new("lock-refresh");
    let path = dir.path().join("file.lock");
    let held = acquire(&path, once(Duration::from_secs(10), Some(Duration::from_millis(10)))).unwrap();
    let old = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::open(&path).unwrap().set_modified(old).unwrap();
    let modified = || std::fs::metadata(&path).unwrap().modified().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while modified() <= old + Duration::from_secs(30) {
        assert!(Instant::now() < deadline, "the holder never refreshed its lock");
        std::thread::yield_now();
    }
    assert!(acquire(&path, once(Duration::from_secs(10), None)).is_err());
    drop(held);
    assert!(!path.exists());
}

#[test]
fn lock_superseded_drop_keeps_new_lock() {
    let dir = TempDir::new("lock-super");
    let path = dir.path().join("file.lock");
    let first = acquire(&path, once(Duration::from_secs(10), None)).unwrap();
    let old = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::open(&path).unwrap().set_modified(old).unwrap();

    let second = acquire(&path, once(Duration::from_secs(10), None)).unwrap();
    drop(first);

    assert!(path.exists(), "superseded holder must not remove the new holder's lock");
    let third = acquire(&path, once(Duration::from_secs(10), None));
    assert!(
        third.is_err(),
        "a third contender must not acquire while second still holds the lock"
    );
    drop(second);
    assert!(!path.exists());
}

#[test]
fn lock_concurrent_stale_single_winner() {
    use std::sync::{Arc, Barrier};
    let dir = TempDir::new("lock-race");
    let path = dir.path().join("stale.lock");
    for _ in 0..20 {
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path).unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        std::fs::File::open(&path).unwrap().set_modified(old).unwrap();

        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let lock_path = path.clone();
            let bar = barrier.clone();
            handles.push(std::thread::spawn(move || {
                bar.wait();
                let guard = acquire(&lock_path, once(Duration::from_secs(10), None)).ok();
                bar.wait();
                let won = guard.is_some();
                drop(guard);
                won
            }));
        }
        let winners: usize = handles
            .into_iter()
            .filter_map(|handle| handle.join().unwrap().then_some(()))
            .count();
        assert_eq!(winners, 1, "exactly one contender must win stale-lock recovery");
    }
}

#[test]
fn cold_start_concurrent_saves_keep_all() {
    use std::sync::{Arc, Barrier};
    let dir = TempDir::new("cold-start");
    let agent_dir = dir.path().join("agent");
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();

    let barrier = Arc::new(Barrier::new(2));
    let (a1, c1, b1) = (agent_dir.clone(), cwd.clone(), barrier.clone());
    let first = std::thread::spawn(move || {
        let mut mgr = config::settings::SettingsManager::create(&c1, &a1, false);
        b1.wait();
        mgr.set_global("defaultThinkingLevel", Some(JsonValue::from("high")));
    });
    let (a2, c2, b2) = (agent_dir.clone(), cwd, barrier);
    let second = std::thread::spawn(move || {
        let mut mgr = config::settings::SettingsManager::create(&c2, &a2, false);
        b2.wait();
        mgr.set_global("hideThinkingBlock", Some(JsonValue::Bool(true)));
    });
    first.join().unwrap();
    second.join().unwrap();

    let saved =
        ultron_json::parse(&std::fs::read_to_string(agent_dir.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(saved.get("defaultThinkingLevel"), Some(&JsonValue::from("high")));
    assert_eq!(saved.get("hideThinkingBlock"), Some(&JsonValue::Bool(true)));
}

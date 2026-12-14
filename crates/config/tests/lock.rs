use config::lock::{Options, Retry, SYNC, Until, acquire};
use std::time::{Duration, Instant, SystemTime};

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
fn config_lock_a_held_lock_is_refused_with_proper_lockfiles_error_and_freed_on_drop() {
    let dir = tempfile::tempdir().unwrap();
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
fn config_lock_a_stale_lock_is_taken_over() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.lock");
    std::fs::create_dir(&path).unwrap();
    let old = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::open(&path).unwrap().set_modified(old).unwrap();
    acquire(&path, once(Duration::from_secs(10), None)).unwrap();
}

#[test]
fn config_lock_a_holder_with_update_keeps_its_lock_fresh_until_released() {
    let dir = tempfile::tempdir().unwrap();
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
fn config_lock_drop_of_superseded_holder_does_not_remove_new_holders_lock() {
    let dir = tempfile::tempdir().unwrap();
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
fn config_lock_concurrent_stale_takeover_grants_at_most_one_holder() {
    use std::sync::{Arc, Barrier};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stale.lock");
    for _ in 0..20 {
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path).unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        std::fs::File::open(&path).unwrap().set_modified(old).unwrap();

        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let p = path.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                let guard = acquire(&p, once(Duration::from_secs(10), None)).ok();
                b.wait();
                let won = guard.is_some();
                drop(guard);
                won
            }));
        }
        let winners: usize = handles
            .into_iter()
            .filter_map(|h| h.join().unwrap().then_some(()))
            .count();
        assert_eq!(winners, 1, "exactly one contender must win stale-lock recovery");
    }
}

#[test]
fn config_settings_cold_start_concurrent_saves_preserve_both_keys() {
    use std::sync::{Arc, Barrier};
    let dir = tempfile::tempdir().unwrap();
    let agent_dir = dir.path().join("agent");
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();

    let barrier = Arc::new(Barrier::new(2));
    let (a1, c1, b1) = (agent_dir.clone(), cwd.clone(), barrier.clone());
    let t1 = std::thread::spawn(move || {
        let mut mgr = config::settings::SettingsManager::create(&c1, &a1, false);
        b1.wait();
        mgr.set_global("defaultThinkingLevel", Some(serde_json::json!("high")));
    });
    let (a2, c2, b2) = (agent_dir.clone(), cwd, barrier);
    let t2 = std::thread::spawn(move || {
        let mut mgr = config::settings::SettingsManager::create(&c2, &a2, false);
        b2.wait();
        mgr.set_global("hideThinkingBlock", Some(serde_json::json!(true)));
    });
    t1.join().unwrap();
    t2.join().unwrap();

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(agent_dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(saved["defaultThinkingLevel"], "high");
    assert_eq!(saved["hideThinkingBlock"], true);
}

//! `ULTRON_LOKI_TIMEOUT_MS` (`loki_timeout`): per-call time limit on Loki's before-write check.

use crate::common::{json_arr, json_obj, tempdir};
use host::Guard;
use host::file_hooks::FileHooks;
use host::loki_guard::{LokiGuard, LokiMode, loki_timeout};
use std::time::Duration;
use ultron_json::JsonValue;

#[test]
fn loki_timeout_parses_env() {
    assert_eq!(loki_timeout(Some("250")), Some(Duration::from_millis(250)));
    assert_eq!(loki_timeout(Some("soon")), None);
    assert_eq!(loki_timeout(None), None);
    assert_eq!(loki_timeout(Some(" 1200 ")), Some(Duration::from_millis(1200)));
    assert_eq!(loki_timeout(Some("1e3")), Some(Duration::from_secs(1)));
    for invalid in ["", "0", "-5", "1.5", "Infinity", "9007199254740992"] {
        assert_eq!(loki_timeout(Some(invalid)), None, "{invalid:?}");
    }
}

fn check(limit: Option<Duration>, file: &str, content: &str) -> (JsonValue, u64) {
    let dir = tempdir();
    let root = dir.path().canonicalize().unwrap();
    let mut hooks = FileHooks::new(&root);
    hooks.add(Box::new(LokiGuard::new(&root, LokiMode::On).with_timeout(limit)));
    let verdict = hooks.before_write("main", file, content);
    (verdict, hooks.stats()[0].unchecked)
}

#[test]
fn loki_timeout_is_applied() {
    let guard = LokiGuard::new("/tmp", LokiMode::On).with_timeout(loki_timeout(Some("250")));
    assert_eq!(
        host::file_hooks::FileWriteGuard::timeout(&guard),
        Some(Duration::from_millis(250))
    );

    // Pure-Rust in-process Loki finishes cleanly with or without a timeout.
    let (verdict, unchecked) = check(None, "unlimited.py", "UNLIMITED_LOKI_CHECK = 2\n");
    assert_eq!(
        verdict,
        json_obj([("blocked", JsonValue::from(false)), ("notes", json_arr([]))])
    );
    assert_eq!(unchecked, 0);
}

//! An open lane is not a live kernel: `rlm.pool` shows 0 of 16 before the first cell.
//! Replays `fixtures/idle-pool.json`, then checks admission with the first cell and the capacity
//! refusal at open against the real `runtime.py`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use kernel::{Kernel, Status};
use lanes::{CellOutcome, Lanes, LanesOptions, PoolLimits};
use ultron_json::JsonValue;

use crate::common::{TempDir, null_handler, test_options};

const HANG_GUARD: Duration = Duration::from_secs(120);

fn fixture() -> JsonValue {
    ultron_json::parse(include_str!("../fixtures/idle-pool.json")).unwrap()
}

fn create_lanes(dir: &Path, max_live: usize) -> Lanes {
    let cwd = dir.to_path_buf();
    let null = null_handler();
    let (lanes, _ends) = Lanes::new(LanesOptions {
        create: Arc::new(move |_| {
            Kernel::new(test_options(cwd.clone()), null.clone())
                .map_err(|error| error.message().to_string())
        }),
        handlers: Arc::new(|_, _, _| null_handler()),
        max_lanes: 4,
        cancel_grace: Duration::from_secs(120),
        pool: Some(PoolLimits {
            max_pinned: Some(max_live),
            ..PoolLimits::new(max_live, None)
        }),
    })
    .unwrap();
    lanes
}

fn run_cell(lanes: &Lanes, lane: &str) {
    match lanes.run(lane, "1", HANG_GUARD).unwrap() {
        CellOutcome::Done(Ok(result)) => assert_eq!(result.status, Status::Ok),
        other => panic!("{other:?}"),
    }
}

fn live_lanes(lanes: &Lanes) -> Vec<String> {
    lanes
        .pool_stats()
        .get("lanes")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .map(|item| item.get("lane").and_then(JsonValue::as_str).unwrap().to_string())
        .collect()
}

#[test]
fn idle_pool_starts_empty() {
    let dir = TempDir::new("lanes-idle-pool");
    let lanes = create_lanes(dir.path(), 16);

    lanes.open("main").unwrap();
    let expected = fixture()
        .get("idle")
        .and_then(|idle| idle.get("stats"))
        .cloned()
        .unwrap();
    assert_eq!(lanes.pool_stats(), expected);

    run_cell(&lanes, "main");
    let stats = lanes.pool_stats();
    assert_eq!(stats.get("live").and_then(JsonValue::as_u64), Some(1));
    assert_eq!(stats.get("maxLive").and_then(JsonValue::as_u64), Some(16));
    assert_eq!(live_lanes(&lanes), ["main"]);
    lanes.close();
}

#[test]
fn open_refuses_only_when_pool_full() {
    let dir = TempDir::new("lanes-idle-evict");
    let lanes = create_lanes(dir.path(), 1);
    lanes.open("a").unwrap();
    run_cell(&lanes, "a");

    lanes.open("b").unwrap();
    assert_eq!(live_lanes(&lanes), ["a"]);
    assert_eq!(
        lanes.pool_stats().get("evictions").and_then(JsonValue::as_u64),
        Some(0)
    );

    run_cell(&lanes, "b");
    assert_eq!(live_lanes(&lanes), ["b"]);
    assert_eq!(
        lanes.pool_stats().get("evictions").and_then(JsonValue::as_u64),
        Some(1)
    );

    assert!(lanes.pin("b", "instance:x"));
    assert_eq!(
        lanes.open("c").unwrap_err(),
        "RLM kernel capacity exhausted: 1/1 kernels are running or pinned"
    );

    lanes.open("b").unwrap();
    lanes.unpin("b", "instance:x");
    lanes.open("c").unwrap();
    assert_eq!(live_lanes(&lanes), ["b"]);
    lanes.close();
}

//! `rlm.pool` reports each live kernel's process-tree memory and the tree cap (`memoryBytes` per
//! lane and in total, `memoryCapBytes`), against the real `runtime.py`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use kernel::{Kernel, Status, TreeMemoryOptions};
use lanes::{CellOutcome, Lanes, LanesOptions};
use ultron_json::JsonValue;

use crate::common::{TempDir, null_handler, test_options};

fn create_lanes(dir: &Path, tree_memory: Option<u64>) -> Lanes {
    let cwd = dir.to_path_buf();
    let null = null_handler();
    let (lanes, _ends) = Lanes::new(LanesOptions {
        create: Arc::new(move |_| {
            let mut options = test_options(cwd.clone());
            options.tree_memory = tree_memory.map(|cap| TreeMemoryOptions {
                max_mb: Some(cap),
                backend: Some("watchdog".into()),
                ..TreeMemoryOptions::default()
            });
            Kernel::new(options, null.clone()).map_err(|error| error.message().to_string())
        }),
        handlers: Arc::new(|_, _, _| null_handler()),
        max_lanes: 4,
        cancel_grace: Duration::from_secs(120),
        pool: None,
    })
    .unwrap();
    lanes
}

fn allocate_in_lane(lanes: &Lanes, lane: &str) {
    lanes.open(lane).unwrap();
    match lanes
        .run(
            lane,
            "data = bytearray(8 * 1024 * 1024)\n1",
            Duration::from_secs(120),
        )
        .unwrap()
    {
        CellOutcome::Done(Ok(result)) => assert_eq!(result.status, Status::Ok),
        other => panic!("{other:?}"),
    }
}

#[test]
fn reports_tree_memory_and_cap() {
    let dir = TempDir::new("lanes-pool-mem");
    let lanes = create_lanes(dir.path(), Some(512));

    let idle = lanes.pool_stats();
    assert!(idle.get("memoryBytes").is_none(), "{idle}");

    allocate_in_lane(&lanes, "main");
    allocate_in_lane(&lanes, "side");

    let stats = lanes.pool_stats();
    let per_lane: Vec<u64> = stats
        .get("lanes")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .map(|lane| lane.get("memoryBytes").and_then(JsonValue::as_u64).unwrap())
        .collect();
    assert_eq!(per_lane.len(), 2);
    assert!(
        per_lane.iter().all(|bytes| *bytes >= 8 * 1024 * 1024),
        "{stats}"
    );
    assert_eq!(
        stats.get("memoryBytes").and_then(JsonValue::as_u64),
        Some(per_lane.iter().sum::<u64>())
    );
    assert_eq!(
        stats.get("memoryCapBytes").and_then(JsonValue::as_u64),
        Some(512 * 1024 * 1024)
    );
    lanes.close();
}

#[test]
fn reports_memory_without_tree_cap() {
    let dir = TempDir::new("lanes-pool-mem-nocap");
    let lanes = create_lanes(dir.path(), None);
    allocate_in_lane(&lanes, "main");

    let stats = lanes.pool_stats();
    assert!(
        stats
            .get("memoryBytes")
            .and_then(JsonValue::as_u64)
            .unwrap()
            > 0,
        "{stats}"
    );
    assert!(stats.get("memoryCapBytes").is_none(), "{stats}");
    lanes.close();
}

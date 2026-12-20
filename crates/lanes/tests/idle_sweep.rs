//! Sweeping idle kernels on a timer: an idle unpinned kernel past its TTL is evicted at the next
//! sweep without any lane being leased.

use std::path::Path;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kernel::{Kernel, Status};
use lanes::{CellOutcome, Lanes, LanesOptions, PoolLimits};
use ultron_json::JsonValue;

use crate::common::{TempDir, null_handler, test_options};

const HANG_GUARD: Duration = Duration::from_secs(120);
const TTL_MS: f64 = 30.0 * 60.0 * 1000.0;

fn create_lanes(dir: &Path, now: Arc<Mutex<f64>>) -> Lanes {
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
            now: Some(Arc::new(move || *now.lock().unwrap())),
            ..PoolLimits::new(4, None)
        }),
    })
    .unwrap();
    lanes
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
fn idle_sweep_evicts_kernels_past_ttl() {
    let dir = TempDir::new("lanes-idle-sweep");
    let now = Arc::new(Mutex::new(1_000.0));
    let lanes = create_lanes(dir.path(), now.clone());

    for lane in ["a", "b"] {
        lanes.open(lane).unwrap();
        match lanes.run(lane, "x = 1", HANG_GUARD).unwrap() {
            CellOutcome::Done(Ok(result)) => assert_eq!(result.status, Status::Ok),
            other => panic!("{other:?}"),
        }
    }

    *now.lock().unwrap() = 1_000.0 + TTL_MS / 2.0;
    lanes.run("b", "x = 2", HANG_GUARD).unwrap();

    let (tick, ticks) = channel();
    let (swept, sweeps) = channel();
    let sweeper = lanes.sweep_on(ticks, Some(swept));

    *now.lock().unwrap() = 1_000.0 + TTL_MS - 1.0;
    tick.send(()).unwrap();
    assert_eq!(sweeps.recv_timeout(HANG_GUARD).unwrap(), Vec::<String>::new());
    assert_eq!(live_lanes(&lanes), ["a", "b"]);

    *now.lock().unwrap() = 1_000.0 + TTL_MS;
    tick.send(()).unwrap();
    assert_eq!(sweeps.recv_timeout(HANG_GUARD).unwrap(), ["a"]);
    assert_eq!(live_lanes(&lanes), ["b"]);

    lanes.run("a", "x = 3", HANG_GUARD).unwrap();
    drop(tick);
    sweeper.join().unwrap();
    lanes.close();
}

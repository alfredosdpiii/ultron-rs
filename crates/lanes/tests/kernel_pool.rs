//! Replays `fixtures/kernel-pool.json` over fake kernels with a fixed clock: every operation
//! returns the same value or error, and each lane sees the same kernel lifecycle.

use std::path::Path;
use std::sync::{Arc, Mutex};

use lanes::kernel_pool::{
    KernelPool, KernelPoolOptions, Lease, PoolableKernel, SnapshotPath, snapshot_outcome,
};
use ultron_json::JsonValue;

use crate::common::json_obj;

struct FakeKernel {
    lane: String,
    reply: JsonValue,
    log: Arc<Mutex<Vec<String>>>,
}

impl PoolableKernel for FakeKernel {
    fn snapshot(&mut self, path: &str) -> Result<Vec<String>, String> {
        self.log
            .lock()
            .unwrap()
            .push(format!("snapshot {} {path}", self.lane));
        snapshot_outcome(&self.reply)
    }

    fn shutdown(&mut self) {
        self.log
            .lock()
            .unwrap()
            .push(format!("shutdown {}", self.lane));
    }
}

/// Converts the fixture's scripted snapshot outcome into a kernel reply JSON object.
fn scripted_reply(outcome: &JsonValue) -> JsonValue {
    if let Some(text) = outcome.get("throws").and_then(JsonValue::as_str) {
        return json_obj([
            ("status", JsonValue::from("error")),
            ("error", json_obj([("evalue", JsonValue::from(text))])),
        ]);
    }
    if outcome.get("none").and_then(JsonValue::as_bool) == Some(true) {
        return json_obj([("status", JsonValue::from("ok"))]);
    }
    if let Some(error) = outcome.get("error") {
        if error.is_null() {
            return json_obj([("status", JsonValue::from("error"))]);
        }
        return json_obj([
            ("status", JsonValue::from("error")),
            ("error", json_obj([("evalue", error.clone())])),
        ]);
    }

    let skipped = outcome
        .get("skipped")
        .cloned()
        .unwrap_or_else(|| JsonValue::Array(Vec::new()));
    json_obj([
        ("status", JsonValue::from("ok")),
        ("snapshot", json_obj([("skipped", skipped)])),
    ])
}

fn per_lane(log: &[String], lane: &str) -> Vec<String> {
    log.iter()
        .filter(|entry| entry.split(' ').nth(1) == Some(lane))
        .cloned()
        .collect()
}

fn run_step(
    pool: &mut KernelPool<FakeKernel>,
    clock: &Mutex<f64>,
    leases: &mut Vec<Lease>,
    op: &[JsonValue],
) -> Result<JsonValue, String> {
    let arg_str = |index: usize| {
        op.get(index)
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string()
    };

    match op[0].as_str().unwrap() {
        "acquire" => pool.acquire(&arg_str(1)).map(|lease| {
            leases.push(lease);
            JsonValue::from(pool.kernel(lease).unwrap().lane.clone())
        }),
        "release" => {
            let idx = op[1].as_u64().unwrap() as usize;
            pool.release(leases[idx]);
            Ok(JsonValue::Null)
        }
        "tick" => {
            *clock.lock().unwrap() += op[1].as_f64().unwrap();
            Ok(JsonValue::Null)
        }
        "pin" => pool.pin(&arg_str(1), &arg_str(2)).map(|()| JsonValue::Null),
        "unpin" => {
            pool.unpin(&arg_str(1), &arg_str(2));
            Ok(JsonValue::Null)
        }
        "evict" => Ok(pool.evict(&arg_str(1), "explicit")),
        "sweep" => Ok(JsonValue::Array(pool.sweep())),
        "stats" => Ok(pool.stats()),
        "evictions" => Ok(JsonValue::Array(pool.evictions().to_vec())),
        "live" => Ok(pool
            .live(&arg_str(1))
            .map_or(JsonValue::Null, |kernel| JsonValue::from(kernel.lane.clone()))),
        "close" => {
            pool.close();
            Ok(JsonValue::Null)
        }
        other => panic!("unknown op {other}"),
    }
}

fn replay_scenario(scenario: &JsonValue) {
    let name = scenario.get("name").and_then(JsonValue::as_str).unwrap();
    let options = scenario.get("options").unwrap();
    let clock = Arc::new(Mutex::new(1000.0_f64));
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let snapshots = scenario
        .get("snapshots")
        .cloned()
        .unwrap_or(JsonValue::Null);

    let create_log = log.clone();
    let now = clock.clone();
    let snapshot_enabled = options.get("snapshot").and_then(JsonValue::as_bool) == Some(true);
    let pool = KernelPool::new(KernelPoolOptions {
        create: Box::new(move |lane: &str| {
            create_log.lock().unwrap().push(format!("create {lane}"));
            let default_outcome = json_obj([("skipped", JsonValue::Array(Vec::new()))]);
            let outcome = snapshots.get(lane).cloned().unwrap_or(default_outcome);
            FakeKernel {
                lane: lane.into(),
                reply: scripted_reply(&outcome),
                log: create_log.clone(),
            }
        }),
        max_live: options.get("maxLive").and_then(JsonValue::as_u64).unwrap() as usize,
        idle_ttl_ms: options
            .get("idleTtlMs")
            .and_then(JsonValue::as_f64)
            .unwrap(),
        max_pinned: options
            .get("maxPinned")
            .and_then(JsonValue::as_u64)
            .map(|value| value as usize),
        snapshot_path: snapshot_enabled
            .then(|| Box::new(|lane: &str| Some(format!("/snap/{lane}.pkl"))) as SnapshotPath),
        now: Box::new(move || *now.lock().unwrap()),
    });

    let construct_error = scenario
        .get("constructError")
        .and_then(JsonValue::as_str);
    let mut pool = match pool {
        Ok(pool) => pool,
        Err(error) => {
            assert_eq!(Some(error.as_str()), construct_error, "{name}");
            return;
        }
    };
    assert!(construct_error.is_none(), "{name}");

    let mut leases: Vec<Lease> = Vec::new();
    let steps = scenario.get("steps").and_then(JsonValue::as_array).unwrap();
    for (index, step) in steps.iter().enumerate() {
        let op = step.get("op").and_then(JsonValue::as_array).unwrap();
        let outcome = run_step(&mut pool, &clock, &mut leases, op);
        let at = format!("{name} step {index} {op:?}");
        match outcome {
            Ok(result) => {
                let expected = step.get("result").cloned().unwrap_or(JsonValue::Null);
                assert_eq!(result, expected, "{at}");
            }
            Err(error) => {
                let expected = step.get("error").and_then(JsonValue::as_str);
                assert_eq!(Some(error.as_str()), expected, "{at}");
            }
        }
    }

    let expected: Vec<String> = scenario
        .get("log")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap().to_string())
        .collect();
    let actual = log.lock().unwrap().clone();
    assert_eq!(actual.len(), expected.len(), "{name} log");
    for line in &expected {
        let lane = line.split(' ').nth(1).unwrap();
        assert_eq!(
            per_lane(&actual, lane),
            per_lane(&expected, lane),
            "{name} lane {lane}"
        );
    }
}

#[test]
fn replays_typescript_pool_scenarios() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/kernel-pool.json");
    let raw = std::fs::read_to_string(path).unwrap();
    let fixture = ultron_json::parse(&raw).unwrap();
    for scenario in fixture.as_array().unwrap() {
        replay_scenario(scenario);
    }
}

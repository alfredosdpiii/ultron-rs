//! The pool over real kernels (`impl PoolableKernel for kernel::Kernel`): snapshot before eviction
//! records the non-restorable names and a recreated kernel restores the rest; a failed snapshot
//! refuses eviction and keeps the kernel's state.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kernel::{ExecutionResult, Kernel, Status};
use lanes::kernel_pool::{KernelPool, KernelPoolOptions};
use ultron_json::JsonValue;

use crate::common::{TempDir, json_arr, json_obj, null_handler, test_options};

type PathFor = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

fn create_pool(
    max_live: usize,
    idle_ttl_ms: f64,
    path_for: PathFor,
    created: Arc<AtomicUsize>,
) -> KernelPool<Kernel> {
    let key = vec![3u8; 32];
    let create_path = path_for.clone();
    KernelPool::new(KernelPoolOptions {
        create: Box::new(move |lane| {
            created.fetch_add(1, Ordering::SeqCst);
            let mut options = test_options(env!("CARGO_MANIFEST_DIR"));
            options.snapshot_key = Some(key.clone());
            options.snapshot_path = create_path(lane).map(PathBuf::from);
            Kernel::new(options, null_handler()).unwrap()
        }),
        max_live,
        idle_ttl_ms,
        max_pinned: None,
        snapshot_path: Some(Box::new(move |lane| path_for(lane))),
        now: Box::new(|| 1000.0),
    })
    .unwrap()
}

fn execute_cell(pool: &Mutex<KernelPool<Kernel>>, lane: &str, code: &str) -> ExecutionResult {
    let mut guard = pool.lock().unwrap();
    let lease = guard.acquire(lane).unwrap();
    let result = guard
        .kernel(lease)
        .unwrap()
        .execute(code, None, None)
        .unwrap();
    guard.release(lease);
    result
}

#[test]
fn real_kernel_snapshot_and_restore() {
    let directory = TempDir::new("lanes-pool-real");
    let root = directory.path().to_path_buf();
    let created = Arc::new(AtomicUsize::new(0));
    let pool = Mutex::new(create_pool(
        2,
        60_000.0,
        Arc::new(move |lane| Some(root.join(format!("{lane}.snap")).display().to_string())),
        created.clone(),
    ));

    execute_cell(&pool, "worker", "total = 41\nhelper = lambda x: x + 1");
    let record = pool.lock().unwrap().evict("worker", "explicit");
    let path = directory.path().join("worker.snap").display().to_string();
    let expected = json_obj([
        ("lane", JsonValue::from("worker")),
        ("reason", JsonValue::from("explicit")),
        ("at", JsonValue::from(1000)),
        ("evicted", JsonValue::from(true)),
        ("restorable", JsonValue::from("partial")),
        ("nonRestorable", json_arr([JsonValue::from("helper")])),
        ("snapshotPath", JsonValue::from(path)),
    ]);
    assert_eq!(record, expected);
    assert!(pool.lock().unwrap().live("worker").is_none());

    let restored = execute_cell(&pool, "worker", "(total + 1, 'helper' in globals())");
    assert_eq!(restored.status, Status::Ok);
    assert_eq!(restored.result.as_deref(), Some("(42, False)"));
    assert_eq!(created.load(Ordering::SeqCst), 2);
    pool.lock().unwrap().close();
}

#[test]
fn failed_snapshot_refuses_eviction() {
    let created = Arc::new(AtomicUsize::new(0));
    let pool = Mutex::new(create_pool(
        1,
        0.0,
        Arc::new(|_| Some("/dev/null/cannot/write.snap".into())),
        created,
    ));

    execute_cell(&pool, "only", "value = 'precious'");
    let swept = pool.lock().unwrap().sweep();
    assert_eq!(swept.len(), 1);
    assert_eq!(
        swept[0].get("lane").and_then(JsonValue::as_str),
        Some("only")
    );
    assert_eq!(
        swept[0].get("evicted").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        swept[0].get("refused").and_then(JsonValue::as_str),
        Some("snapshot-failed")
    );
    assert!(
        swept[0]
            .get("error")
            .and_then(JsonValue::as_str)
            .is_some_and(|error| !error.is_empty()),
        "{}",
        swept[0]
    );

    assert_eq!(
        pool.lock().unwrap().acquire("other").unwrap_err(),
        "RLM kernel capacity exhausted: 1/1 kernels are running or pinned"
    );
    assert_eq!(
        execute_cell(&pool, "only", "value").result.as_deref(),
        Some("'precious'")
    );
    pool.lock().unwrap().close();
}

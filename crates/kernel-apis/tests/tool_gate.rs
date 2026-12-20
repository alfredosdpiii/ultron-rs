//! `executionMode: "sequential"` and `onUpdate` for REPL tool calls, ported from
//! packages/coding-agent/test/ultron-extension-tools.test.ts ("sequential extension tools from the REPL") with its
//! literal expectations: a gated runner whose calls log `start <name>` and end when the test opens their gate;
//! `seq_*` tools are sequential. Where TypeScript sleeps 30 ms before checking that a call has not started, these
//! tests check the call's queued preview and the start log once the preceding call has started.

use crate::common::JsonExt;
use kernel::Signal;
use kernel::store::MemoryDocumentStore;
use kernel_apis::tool_calls::{QUEUED_PREVIEW, ToolUpdate};
use kernel_apis::{ToolCalls, ToolInfo, ToolRunner};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use ultron_json::{JsonMap, JsonValue};

const HANG: Duration = Duration::from_secs(120);

#[derive(Default)]
struct Gated {
    log: Mutex<Vec<String>>,
    /// Open gates by tool name (a call ends once its gate is open).
    open: Mutex<HashMap<String, usize>>,
    changed: Condvar,
    /// Progress texts each call reports before it waits (`onUpdate`).
    updates: Vec<String>,
    /// Notified after every start, progress report, call end and record change, so a test waits on these events.
    wake: Mutex<()>,
    woke: Condvar,
}

impl Gated {
    fn open(&self, name: &str) {
        *self
            .open
            .lock()
            .unwrap()
            .entry(name.to_string())
            .or_default() += 1;
        self.changed.notify_all();
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn notify(&self) {
        let _held = self.wake.lock().unwrap();
        self.woke.notify_all();
    }

    /// Blocks until `check` holds, re-checking it on every event.
    fn until(&self, what: &str, check: impl Fn() -> bool) {
        let deadline = Instant::now() + HANG;
        let mut held = self.wake.lock().unwrap();
        while !check() {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for {what}");
            held = self.woke.wait_timeout(held, left).unwrap().0;
        }
    }
}

impl ToolRunner for Gated {
    fn tools(&self) -> Vec<ToolInfo> {
        ["seq_a", "seq_b", "par_a", "par_b"]
            .into_iter()
            .map(|name| ToolInfo {
                name: name.into(),
                label: None,
                description: name.into(),
                parameters: json!({"type": "object", "properties": {}}),
                execution_mode: name.starts_with("seq").then(|| "sequential".to_string()),
            })
            .collect()
    }

    fn execute(
        &self,
        name: &str,
        id: &str,
        params: &JsonMap,
        cancel: &Signal,
    ) -> Result<JsonValue, String> {
        self.execute_with_updates(name, id, params, cancel, &|_: &JsonValue| {})
    }

    fn execute_with_updates(
        &self,
        name: &str,
        _id: &str,
        _params: &JsonMap,
        cancel: &Signal,
        on_update: ToolUpdate<'_>,
    ) -> Result<JsonValue, String> {
        self.log.lock().unwrap().push(format!("start {name}"));
        for text in &self.updates {
            on_update(&json!({"content": [{"type": "text", "text": text}]}));
        }
        self.notify();
        let mut open = self.open.lock().unwrap();
        loop {
            if let Some(count) = open.get_mut(name).filter(|c| **c > 0) {
                *count -= 1;
                break;
            }
            if cancel.is_aborted() {
                return Err("aborted".into());
            }
            open = self
                .changed
                .wait_timeout(open, Duration::from_millis(20))
                .unwrap()
                .0;
        }
        drop(open);
        self.log.lock().unwrap().push(format!("end {name}"));
        Ok(json!({"content": [{"type": "text", "text": name}]}))
    }
}

fn record(calls: &ToolCalls, id: &str) -> JsonValue {
    calls
        .list()
        .into_iter()
        .find(|r| r.at("id").as_str() == Some(id))
        .unwrap()
}

fn setup(updates: Vec<String>) -> (Arc<Gated>, ToolCalls) {
    let runner = Arc::new(Gated {
        updates,
        ..Gated::default()
    });
    let calls = ToolCalls::new(
        Some(runner.clone() as Arc<dyn ToolRunner>),
        Arc::new(MemoryDocumentStore::default()),
    );
    let ended = runner.clone();
    calls.on_end(Arc::new(move |_| ended.notify()));
    (runner, calls)
}

#[test]
fn sequential_tool_runs_alone() {
    let (runner, calls) = setup(Vec::new());
    let par_a = calls.start("main", None, "par_a", JsonMap::new()).unwrap();
    let seq_a = calls.start("main", None, "seq_a", JsonMap::new()).unwrap();
    let seq_b = calls.start("main", None, "seq_b", JsonMap::new()).unwrap();
    let par_b = calls.start("main", None, "par_b", JsonMap::new()).unwrap();

    // Another lane is not held up by this lane's sequential call.
    let other = calls.start("child", None, "par_b", JsonMap::new()).unwrap();
    runner.until("two calls started", || runner.log().len() == 2);
    let mut started = runner.log();
    started.sort();
    assert_eq!(started, ["start par_a", "start par_b"]);
    assert_eq!(
        record(&calls, &seq_a).at("preview").as_str(),
        Some(QUEUED_PREVIEW)
    );

    runner.open("par_b"); // the other lane's call
    runner.until("the other lane's call ended", || {
        record(&calls, &other).at("status").as_str() == Some("completed")
    });
    assert!(!runner.log().iter().any(|i: &String| i == "start seq_a"));

    runner.open("par_a");
    runner.until("seq_a started", || {
        runner.log().iter().any(|i: &String| i == "start seq_a")
    });
    assert!(!runner.log().iter().any(|i: &String| i == "start seq_b"));
    assert_eq!(
        record(&calls, &seq_b).at("preview").as_str(),
        Some(QUEUED_PREVIEW)
    );
    assert!(record(&calls, &seq_a).get("preview").is_none());

    runner.open("seq_a");
    runner.until("seq_b started", || {
        runner.log().iter().any(|i: &String| i == "start seq_b")
    });
    assert_eq!(
        runner.log().iter().filter(|l| *l == "start par_b").count(),
        1
    );

    runner.open("seq_b");
    runner.until("par_b started", || {
        runner.log().iter().filter(|l| *l == "start par_b").count() == 2
    });

    runner.open("par_b");
    for id in [&par_a, &seq_a, &seq_b, &par_b, &other] {
        runner.until("every call ended", || {
            record(&calls, id).at("status").as_str() != Some("running")
        });
    }

    let statuses: Vec<JsonValue> = [&par_a, &seq_a, &seq_b, &par_b, &other]
        .iter()
        .map(|id| record(&calls, id).at("status").clone())
        .collect();
    assert_eq!(statuses, vec![json!("completed"); 5]);
    assert_eq!(record(&calls, &seq_a).at("preview").as_str(), Some("seq_a"));

    // The order the lane ran its calls in: par_a alone (par_b waits behind seq_a), seq_a, seq_b, then par_b.
    let main: Vec<String> = runner
        .log()
        .into_iter()
        .filter(|l| l.starts_with("start"))
        .skip(2)
        .collect();
    assert_eq!(main, ["start seq_a", "start seq_b", "start par_b"]);
    calls.close();
}

#[test]
fn queued_cancel_never_starts() {
    let (runner, calls) = setup(Vec::new());
    let seq_a = calls.start("main", None, "seq_a", JsonMap::new()).unwrap();
    let seq_b = calls.start("main", None, "seq_b", JsonMap::new()).unwrap();
    let par_a = calls.start("main", None, "par_a", JsonMap::new()).unwrap();
    runner.until("seq_a started", || runner.log().len() == 1);
    assert_eq!(runner.log(), ["start seq_a"]);
    calls.cancel(&seq_b, "cancelled");
    assert_eq!(
        record(&calls, &seq_b).at("status").as_str(),
        Some("cancelled")
    );
    assert!(record(&calls, &seq_b).get("preview").is_none());
    runner.open("seq_a");
    runner.until("par_a started", || {
        runner.log().iter().any(|i: &String| i == "start par_a")
    });
    runner.open("par_a");
    for id in [&seq_a, &par_a] {
        runner.until("the calls ended", || {
            record(&calls, id).at("status").as_str() == Some("completed")
        });
    }
    assert!(!runner.log().iter().any(|i: &String| i == "start seq_b"));
    calls.close();
}

/// `onUpdate(partial)`: the running call's latest progress text is its preview (`resultText`, previewed); the
/// result replaces it at the end.
#[test]
fn tool_progress_updates_preview() {
    let (runner, calls) = setup(vec!["step 1".into(), "step  2\n of 3".into()]);
    let id = calls.start("main", None, "par_a", JsonMap::new()).unwrap();
    runner.until("the progress arrived", || {
        record(&calls, &id).at("preview").as_str() == Some("step 2 of 3")
    });
    assert_eq!(record(&calls, &id).at("status").as_str(), Some("running"));
    runner.open("par_a");
    runner.until("the call ended", || {
        record(&calls, &id).at("status").as_str() == Some("completed")
    });
    assert_eq!(record(&calls, &id).at("preview").as_str(), Some("par_a"));
    calls.close();
}

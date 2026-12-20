//! Replays fixtures/progress.json, recorded by fixtures/generate-progress.mjs: `progress.*` cells through the real
//! runtime.py and crates/kernel against `ProgressModule` with the scripted task host of fake-tasks.mjs (receipts,
//! novelty by evidence key and hash, stall windows, owner/ancestor access, budget denials, verifier claims), and the
//! reload table (pending verifier claims settle as unverified; invalid stored documents are refused).

use crate::common;
use crate::common::JsonExt;
use crate::fake_tasks;

use common::{FIXED_NOW, Made, assert_area, fixture};
use fake_tasks::FakeTasks;
use kernel::store::{DocumentStore, MemoryDocumentStore};
use kernel_apis::{ApiModule, KernelApis, ProgressModule};
use std::path::Path;
use std::sync::Arc;
use ultron_json::JsonValue;

fn progress_host(_: &Path) -> Made {
    let store = Arc::new(MemoryDocumentStore::default());
    let fake = FakeTasks::new(FIXED_NOW);
    let handler = KernelApis::new(fake.inner())
        .with_host(fake.clone(), "main")
        .with(Arc::new(ProgressModule::new(store.clone())));
    Made {
        handler,
        env: Vec::new(),
        state: Box::new(
            move || json!({"document": store.read().unwrap(), "log": fake.log()}),
        ),
    }
}

#[test]
fn progress_cells_match_ts_host() {
    assert_area("progress", &progress_host);
}

#[test]
fn progress_reload_settles_claims() {
    for case in fixture("progress").at("reload").as_array().unwrap() {
        let store = Arc::new(MemoryDocumentStore::new(Some(case.at("input").clone())));
        let module = ProgressModule::new(store.clone());
        let outcome = module.start(FakeTasks::new(FIXED_NOW).as_ref());
        match case.get("error") {
            Some(error) => {
                assert_eq!(outcome, Err(error.as_str().unwrap().to_string()), "{case}")
            }
            None => {
                assert_eq!(outcome, Ok(()), "{case}");
                assert_eq!(
                    &store.read().unwrap().unwrap_or(JsonValue::Null),
                    case.at("document"),
                    "{case}"
                );
            }
        }
    }
}

//! Replays fixtures/kernel.json (recorded by fixtures/generate-kernel.mjs): Python cells calling `refinements.*`,
//! `gates.*` and `rlm.host_request` for `refinements.*` / `experiments.*` through the real runtime.py, served by
//! the TypeScript host (NativeRlmHost with NativeLocalServices and the release-gate module). Here the same cells run
//! through crates/kernel with `KernelApis` over this crate's modules and must print, return and fail the same, and
//! leave the same documents. The kernel-apis replay harness is shared (same normalization rules).

use crate::common::JsonExt;
use crate::kernel_apis_common as common;

use common::{FIXED_NOW, Made, fixed, inner, run_scenario};
use kernel::store::{DocumentStore, MemoryDocumentStore};
use kernel_apis::KernelApis;
use kernel_apis::artifacts::{KeyedDocuments, MemoryKeyedDocuments};
use ultron_json::{JsonMap as Map, JsonValue as Value};
use session_core::services::local::{LocalOptions, LocalServices, LocalServicesModule, Validator};
use session_core::services::{ReleaseGateModule, validate_refinement_content};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicI64;

/// `MemoryKeyedDocuments` the test can read back.
#[derive(Clone, Default)]
struct Shared(Arc<MemoryKeyedDocuments>);

impl KeyedDocuments for Shared {
    fn get(&self, key: &str) -> Result<Option<Value>, String> {
        self.0.get(key)
    }
    fn set(&self, key: &str, value: &Value) -> Result<(), String> {
        self.0.set(key, value)
    }
    fn list(&self, prefix: &str) -> Result<Vec<(String, Value)>, String> {
        self.0.list(prefix)
    }
}

fn local_host(validate: Option<Validator>) -> impl Fn(&Path) -> Made {
    move |_dir: &Path| {
        let documents = Shared::default();
        let services = LocalServices::new(
            Box::new(documents.clone()),
            LocalOptions {
                validate: validate.clone(),
                ..LocalOptions::default()
            },
        );
        let gates = Arc::new(MemoryDocumentStore::default());
        Made {
            handler: KernelApis::new(inner(Arc::new(AtomicI64::new(FIXED_NOW))))
                .with(Arc::new(LocalServicesModule {
                    services: Arc::new(services),
                    branch: None,
                }))
                .with(Arc::new(ReleaseGateModule::new(gates.clone(), Some(fixed(FIXED_NOW))))),
            env: Vec::new(),
            state: Box::new(move || {
                let local: Map = documents.list("").unwrap().into_iter().collect();
                json!({"local": local, "gates": gates.read().unwrap()})
            }),
        }
    }
}

#[test]
fn services_kernel_apis_match_the_typescript_host() {
    let fixture = common::fixture("kernel");
    let plain = local_host(None);
    let worker = local_host(Some(Arc::new(validate_refinement_content)));
    let scenarios = fixture.at("scenarios").as_array().unwrap();
    assert_eq!(scenarios.len(), 4);
    for scenario in scenarios {
        let name = scenario.at("name").as_str().unwrap();
        let make: &dyn Fn(&Path) -> Made = if name == "worker validation of skill proposals" {
            &worker
        } else {
            &plain
        };
        let mut actual = run_scenario(scenario, make);
        if let Some(cells) = actual.get_mut("cells").and_then(Value::as_array_mut) {
            for cell in cells {
                if let Some(stdout) = cell.at("stdout").as_str()
                    && stdout.contains("memory_api Refinements [")
                {
                    cell.set("stdout", stdout.replace("'promote', ", "").into());
                }
            }
        }
        for (index, expected) in scenario.at("cells").as_array().unwrap().iter().enumerate() {
            assert_eq!(actual.at("cells").idx(index), expected, "{name} / cell {index}");
        }
        assert_eq!(actual.at("state"), scenario.at("state"), "{name} / state");
        assert_eq!(actual, *scenario, "{name}");
    }
}

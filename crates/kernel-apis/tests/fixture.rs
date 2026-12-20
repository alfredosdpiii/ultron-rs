//! Replays crates/kernel-apis/fixtures/<area>.json, recorded by fixtures/generate.mjs from the TypeScript host
//! (NativeRlmHost with the skills / hints modules, or the worker services for memory) serving the real
//! runtime.py through kernel.ts: the same cells run through crates/kernel with `KernelApis` and must print, return
//! and fail the same, and leave the same durable state (module documents, the code-skills directory, the backend
//! calls). Ids, timestamps, durations and temp paths are normalized on both sides by the same rules.

use crate::common;
use crate::common::JsonExt;

use common::{FIXED_NOW, Made, assert_area, fixed, inner, runtime, tree};
use kernel::Signal;
use kernel::store::{DocumentStore, MemoryDocumentStore};
use kernel_apis::memory::MemoryBackend;
use kernel_apis::{
    CodeSkills, CodeSkillsOptions, HintsModule, KernelApis, MemoryApi, MemoryService,
    SkillSource, SkillsModule, worker_gate,
};
use std::path::Path;
use std::sync::atomic::AtomicI64;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

/// generate.mjs CATALOG.
fn catalog() -> Vec<SkillSource> {
    let source =
        |name: &str, description: &str, content: &str, disabled: bool| SkillSource {
            name: name.into(),
            description: description.into(),
            file_path: format!("/skills/{name}/SKILL.md"),
            content: content.into(),
            disable_model_invocation: disabled,
        };
    vec![
        source(
            "deploy-notes",
            "Write deployment notes for a release",
            concat!(
                "---\nname: deploy-notes\n",
                "description: Write deployment notes for a release\n",
                "allowed-tools: [bash]\nmodel: big\n---\n",
                "Collect the changelog and write release notes for the deploy.\n",
            ),
            false,
        ),
        source(
            "slug-helper",
            "Make URL slugs",
            concat!(
                "---\nname: slug-helper\n",
                "description: Make URL slugs\n---\n",
                "Use slugify on titles. Release slugs are lowercase.\n",
            ),
            false,
        ),
        source(
            "hidden",
            "Internal only",
            concat!(
                "---\nname: hidden\n",
                "description: Internal only\n",
                "disable-model-invocation: true\n---\n",
                "Release internals.\n",
            ),
            true,
        ),
    ]
}

fn skills_host(dir: &Path) -> Made {
    let skills_dir = dir.join("skills");
    std::fs::create_dir_all(&skills_dir).unwrap();
    let store = Arc::new(MemoryDocumentStore::default());
    let mut options = CodeSkillsOptions::new(&skills_dir, runtime());
    options.test_timeout_ms = 4000;
    let module = SkillsModule::new(
        store.clone(),
        Arc::new(|| Ok(catalog())),
        fixed(FIXED_NOW),
        Some(CodeSkills::new(options)),
    );
    let describe_dir = skills_dir.clone();
    Made {
        handler: KernelApis::new(inner(Arc::new(AtomicI64::new(FIXED_NOW))))
            .with(Arc::new(module)),
        env: vec![(
            kernel::env::CODE_SKILLS_DIR_ENV.into(),
            skills_dir.to_string_lossy().into_owned(),
        )],
        state: Box::new(move || {
            let describe =
                CodeSkills::new(CodeSkillsOptions::new(&describe_dir, runtime()))
                    .describe();
            json!({"module": store.read().unwrap(), "files": tree(&describe_dir), "describe": describe})
        }),
    }
}

fn recall_result(entry: &JsonValue) -> JsonValue {
    json!({
        "id": entry.at("id"),
        "text": entry.at("text"),
        "tags": entry.at("tags"),
        "document_id": entry.at("document_id"),
        "type": "world",
        "metadata": entry.at("metadata"),
    })
}

/// generate.mjs `fakeHindsight`: a lagging index (old entries of a document stay recallable, deletes leave them).
#[derive(Default)]
struct FakeHindsight {
    calls: Mutex<Vec<JsonValue>>,
    entries: Mutex<Vec<JsonValue>>,
    documents: Mutex<Vec<(String, JsonValue)>>,
    operations: Mutex<Vec<(String, String)>>,
}

impl MemoryBackend for FakeHindsight {
    fn namespace(&self) -> String {
        "fake://bank".into()
    }

    fn scope_tags(&self) -> JsonMap {
        json!({"session": ["ultron:session:s1"], "project": ["ultron:project:p1"]})
            .as_object()
            .unwrap()
            .clone()
    }

    fn recall(&self, request: &JsonValue, _: &Signal) -> Result<JsonValue, String> {
        jsrt::sync::lock(&self.calls).push(json!(["recall", request]));
        let tags = request.at("tags").as_array().unwrap();
        let query = request.at("query").as_str().unwrap().to_lowercase();
        let results: Vec<JsonValue> = jsrt::sync::lock(&self.entries)
            .iter()
            .filter(|entry| {
                let own = entry.at("tags").as_array().unwrap();
                let text = entry.at("text").as_str().unwrap().to_lowercase();
                let tags_match =
                    own.len() == tags.len() && own.iter().all(|tag| tags.contains(tag));
                tags_match && (query == "*" || text.contains(&query))
            })
            .map(recall_result)
            .collect();
        Ok(json!({"results": results}))
    }

    fn retain(&self, request: &JsonValue, _: &Signal) -> Result<JsonValue, String> {
        jsrt::sync::lock(&self.calls).push(json!(["retain", request]));
        let item = &request.at("items").idx(0);
        let mut entries = jsrt::sync::lock(&self.entries);
        let id = format!("entry-{}", entries.len() + 1);
        entries.push(json!({
            "id": id,
            "text": item.at("content"),
            "tags": item.at("tags"),
            "document_id": item.at("document_id"),
            "metadata": item.at("metadata"),
        }));
        let document_id = item.at("document_id").as_str().unwrap().to_string();
        let document = json!({
            "id": document_id,
            "original_text": item.at("content"),
            "tags": item.at("tags"),
        });
        let mut documents = jsrt::sync::lock(&self.documents);
        match documents.iter_mut().find(|(key, _)| *key == document_id) {
            Some(slot) => slot.1 = document,
            None => documents.push((document_id, document)),
        }
        let content = item.at("content").as_str().unwrap();
        let status = if content.contains("pending") {
            "pending"
        } else {
            "completed"
        };
        jsrt::sync::lock(&self.operations).push((
            request.at("operation_id").as_str().unwrap().into(),
            status.into(),
        ));
        if content.contains("sync") {
            return Ok(json!({"success": true, "async": false}));
        }
        Ok(
            json!({"success": true, "async": true, "operation_id": request.at("operation_id")}),
        )
    }

    fn get(&self, id: &str, _: &Signal) -> Result<JsonValue, String> {
        jsrt::sync::lock(&self.calls).push(json!(["get", id]));
        Ok(jsrt::sync::lock(&self.documents)
            .iter()
            .find(|(key, _)| key == id)
            .map_or_else(
                || json!({"id": id, "original_text": null, "tags": []}),
                |(_, document)| document.clone(),
            ))
    }

    fn delete(&self, id: &str, _: &Signal) -> Result<JsonValue, String> {
        jsrt::sync::lock(&self.calls).push(json!(["delete", id]));
        jsrt::sync::lock(&self.documents).retain(|(key, _)| key != id);
        Ok(json!({"success": true, "document_id": id}))
    }

    fn operation(&self, id: &str, _: &Signal) -> Result<JsonValue, String> {
        jsrt::sync::lock(&self.calls).push(json!(["operation", id]));
        let status = jsrt::sync::lock(&self.operations)
            .iter()
            .rev()
            .find(|(key, _)| key == id)
            .map_or_else(|| "not_found".into(), |(_, status)| status.clone());
        Ok(json!({"operation_id": id, "status": status}))
    }
}

fn memory_host(_: &Path) -> Made {
    let store = Arc::new(MemoryDocumentStore::default());
    let backend = Arc::new(FakeHindsight::default());
    let service =
        MemoryService::new(store.clone(), backend.clone(), worker_gate()).unwrap();
    Made {
        handler: KernelApis::new(inner(Arc::new(AtomicI64::new(FIXED_NOW)))).with(
            Arc::new(MemoryApi {
                service: Some(service),
            }),
        ),
        env: Vec::new(),
        state: Box::new(move || {
            json!({
                "journal": store.read().unwrap(),
                "backend": *jsrt::sync::lock(&backend.calls),
            })
        }),
    }
}

fn hints_host(_: &Path) -> Made {
    let store = Arc::new(MemoryDocumentStore::default());
    Made {
        handler: KernelApis::new(inner(Arc::new(AtomicI64::new(FIXED_NOW))))
            .with(Arc::new(HintsModule::new(store.clone()))),
        env: Vec::new(),
        state: Box::new(move || store.read().unwrap().unwrap_or(JsonValue::Null)),
    }
}

#[test]
fn skills_cells_match_typescript() {
    assert_area("skills", &skills_host);
}

#[test]
fn memory_cells_match_typescript() {
    assert_area("memory", &memory_host);
}

#[test]
fn hints_cells_match_typescript() {
    assert_area("hints", &hints_host);
}

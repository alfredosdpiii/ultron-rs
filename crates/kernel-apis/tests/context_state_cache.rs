//! `ctx.state`, which the TUI polls every few seconds, reads the main branch again only when the branch changed: an
//! idle session's poll copied its whole transcript each time.

use crate::common::JsonExt;
use kernel_apis::context_control::{
    CONTEXT_NOTE_CUSTOM_TYPE, ContextBranches, ContextControl,
};
use std::sync::{Arc, Mutex};
use ultron_json::JsonValue;

#[derive(Default)]
struct Counted {
    entries: Mutex<Vec<JsonValue>>,
    reads: Mutex<usize>,
}

impl ContextBranches for Counted {
    fn entries(&self, _lane: &str) -> Result<Vec<JsonValue>, String> {
        *jsrt::sync::lock(&self.reads) += 1;
        Ok(jsrt::sync::lock(&self.entries).clone())
    }

    fn append_custom(
        &self,
        _lane: &str,
        _custom_type: &str,
        _data: &JsonValue,
    ) -> Result<String, String> {
        Err("not used".into())
    }

    fn tip_id(&self, _lane: &str) -> Result<Option<String>, String> {
        Ok(jsrt::sync::lock(&self.entries)
            .last()
            .and_then(|e| e.at("id").as_str().map(str::to_string)))
    }
}

fn note(id: &str) -> JsonValue {
    json!({"id": id, "type": "custom", "customType": CONTEXT_NOTE_CUSTOM_TYPE, "data": {"text": id}})
}

#[test]
fn ctx_state_rereads_on_change() {
    let branches = Arc::new(Counted::default());
    jsrt::sync::lock(&branches.entries).push(note("n1"));
    let control = ContextControl::new(branches.clone());

    let first = control.state().unwrap();
    assert_eq!(control.state().unwrap(), first);
    assert_eq!(*jsrt::sync::lock(&branches.reads), 1);
    assert_eq!(first.at("notes").as_i64(), Some(1));

    jsrt::sync::lock(&branches.entries).push(note("n2"));
    assert_eq!(control.state().unwrap().at("notes").as_i64(), Some(2));
    assert_eq!(*jsrt::sync::lock(&branches.reads), 2);
}

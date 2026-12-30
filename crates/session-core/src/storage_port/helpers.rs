//! Port-based helpers for usage totals, working-tree checkpoints, usage ledger, and session names
//! operating strictly over `&dyn SessionStoragePort` and `StorageWriteOp`.

use super::ns::{CHECKPOINTS, MODULE, SESSION_NAME, USAGE};
use super::{SessionStoragePort, StorageWriteOp};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// Usage totals with JavaScript number semantics.
pub mod usage {
    use jsrt::json::number as num;
    use serde_json::{Map, Value, json};

    fn field(value: &Value, key: &str) -> f64 {
        value.get(key).and_then(Value::as_f64).unwrap_or(0.0)
    }

    pub fn empty_usage() -> Value {
        json!({
            "input": 0,
            "output": 0,
            "cacheRead": 0,
            "cacheWrite": 0,
            "totalTokens": 0,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
        })
    }

    pub fn add_usage(left: &Value, right: &Value) -> Value {
        let mut out = Map::new();
        for key in ["input", "output", "cacheRead", "cacheWrite"] {
            out.insert(key.into(), num(field(left, key) + field(right, key)));
        }
        for key in ["cacheWrite1h", "reasoning"] {
            if left.get(key).is_some() || right.get(key).is_some() {
                out.insert(key.into(), num(field(left, key) + field(right, key)));
            }
        }
        out.insert(
            "totalTokens".into(),
            num(field(left, "totalTokens") + field(right, "totalTokens")),
        );
        let (lc, rc) = (&left["cost"], &right["cost"]);
        let mut cost = Map::new();
        for key in ["input", "output", "cacheRead", "cacheWrite", "total"] {
            cost.insert(key.into(), num(field(lc, key) + field(rc, key)));
        }
        out.insert("cost".into(), Value::Object(cost));
        Value::Object(out)
    }
}

/// Working-tree checkpoints over [`SessionStoragePort`].
pub mod checkpoints {
    use super::{CHECKPOINTS, SessionStoragePort, StorageWriteOp, Value};

    pub const RESTORE_PREFIX: &str = "restore:";

    pub fn put(storage: &dyn SessionStoragePort, key: &str, value: Value) -> Result<(), String> {
        storage
            .commit(&[StorageWriteOp::set_value(CHECKPOINTS, key, value)])
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    /// Every checkpoint as `(key, value)`, oldest first by write sequence.
    pub fn list(storage: &dyn SessionStoragePort) -> Vec<(String, Value)> {
        let mut found: Vec<_> = storage
            .scan_values(CHECKPOINTS, "")
            .unwrap_or_default()
            .into_iter()
            .map(|v| (v.seq, v.key, v.value))
            .collect();
        found.sort_by_key(|(seq, ..)| *seq);
        found.into_iter().map(|(_, key, value)| (key, value)).collect()
    }

    /// The newest checkpoint that holds a commit (what an unchanged tree reuses).
    pub fn latest_taken(storage: &dyn SessionStoragePort) -> Option<Value> {
        list(storage)
            .into_iter()
            .rev()
            .map(|(_, value)| value)
            .find(|value| value["commit"].is_string())
    }

    /// The checkpoint attached to `entry_id`, or to the nearest ancestor on its path.
    pub fn for_entry(storage: &dyn SessionStoragePort, entry_id: &str) -> Option<(String, Value)> {
        let all = list(storage);
        let limit = storage.entry_count().unwrap_or(0);
        let mut current = Some(entry_id.to_string());
        for _ in 0..=limit {
            let id = current?;
            if let Some(found) = all.iter().rev().find(|(_, value)| value["entryId"] == id.as_str()) {
                return Some(found.clone());
            }
            current = storage
                .entry(&id)
                .ok()
                .flatten()
                .and_then(|entry| entry["parentId"].as_str().map(str::to_string));
        }
        None
    }
}

/// Usage ledger persistence over [`SessionStoragePort`].
pub mod ledger {
    use super::{BTreeSet, Map, SessionStoragePort, StorageWriteOp, USAGE, Value, json};

    const HEAD: &str = "root";
    const RESERVATIONS_FIELD: &str = "reservations";
    pub const ROOT_PREFIX: &str = "roots/";
    pub const FOLDED_PREFIX: &str = "folded/";
    pub const CALLS_PREFIX: &str = "calls/";

    fn with_calls(root: &Value, calls: Vec<Value>) -> Value {
        let Some(fields) = root.as_object().filter(|fields| !fields.contains_key("calls")) else {
            return root.clone();
        };
        let mut calls = Some(Value::Array(calls));
        let mut whole = Map::new();
        for (name, value) in fields {
            whole.insert(name.clone(), value.clone());
            if name == RESERVATIONS_FIELD {
                whole.extend(calls.take().map(|calls| ("calls".to_string(), calls)));
            }
        }
        whole.extend(calls.map(|calls| ("calls".to_string(), calls)));
        Value::Object(whole)
    }

    fn without_calls(root: &Value) -> Value {
        let mut body = root.clone();
        if let Some(fields) = body.as_object_mut() {
            fields.shift_remove("calls");
        }
        body
    }

    pub fn assemble<'a>(
        head: Option<&Value>,
        keyed: impl IntoIterator<Item = (&'a str, &'a Value)>,
        calls: impl Fn(&str) -> Vec<Value>,
    ) -> Option<Value> {
        let mut keyed: Vec<(&str, &Value)> = keyed.into_iter().collect();
        if head.is_none() && keyed.is_empty() {
            return None;
        }
        keyed.sort_by_key(|(_, stored)| stored["index"].as_u64());
        let mut document = head.cloned().unwrap_or_else(|| json!({"version": 1}));
        let fields = document.as_object_mut()?;
        if !fields.get("roots").is_some_and(Value::is_object) {
            fields.insert("roots".into(), json!({}));
        }
        for (id, stored) in keyed {
            document["roots"][id] = with_calls(&stored["root"], calls(id));
        }
        Some(document)
    }

    fn stored_calls(storage: &dyn SessionStoragePort, id: &str) -> Vec<Value> {
        storage
            .read_list(USAGE, &format!("{CALLS_PREFIX}{id}"), None)
            .unwrap_or_default()
            .into_iter()
            .map(|element| element.value)
            .collect()
    }

    fn read_parts(storage: &dyn SessionStoragePort, prefixes: &[&str]) -> Option<Value> {
        let mut owned: Vec<(String, Value)> = Vec::new();
        for prefix in prefixes {
            for stored in storage.scan_values(USAGE, prefix).unwrap_or_default() {
                if let Some(id) = stored.key.strip_prefix(prefix) {
                    owned.push((id.to_string(), stored.value));
                }
            }
        }
        let head = storage.value(USAGE, HEAD).ok().flatten();
        let keyed: Vec<(&str, &Value)> = owned.iter().map(|(id, val)| (id.as_str(), val)).collect();
        assemble(head.as_ref(), keyed, |id| stored_calls(storage, id))
    }

    pub fn read(storage: &dyn SessionStoragePort) -> Option<Value> {
        read_parts(storage, &[ROOT_PREFIX])
    }

    pub fn read_all(storage: &dyn SessionStoragePort) -> Option<Value> {
        read_parts(storage, &[FOLDED_PREFIX, ROOT_PREFIX])
    }

    pub fn root(storage: &dyn SessionStoragePort, id: &str) -> Option<Value> {
        match storage.value(USAGE, &format!("{ROOT_PREFIX}{id}")).ok().flatten() {
            Some(stored) => Some(stored["root"].clone()),
            None => storage
                .value(USAGE, HEAD)
                .ok()
                .flatten()
                .and_then(|head| head["roots"].get(id).cloned()),
        }
    }

    fn append_folded_writes(
        storage: &dyn SessionStoragePort,
        folded: &BTreeSet<String>,
        old_head: Option<&Map<String, Value>>,
        mint: &mut impl FnMut() -> Value,
        writes: &mut Vec<StorageWriteOp>,
    ) {
        for id in folded {
            let key = format!("{ROOT_PREFIX}{id}");
            let calls_key = format!("{CALLS_PREFIX}{id}");
            let stored_val = storage.value(USAGE, &key).ok().flatten();
            let (index, root) = match (stored_val, old_head.and_then(|roots| roots.get(id))) {
                (Some(stored), _) => {
                    writes.push(StorageWriteOp::delete_value(USAGE, &key));
                    let root = with_calls(&stored["root"], stored_calls(storage, id));
                    (stored["index"].clone(), root)
                }
                (None, Some(root)) => (mint(), root.clone()),
                (None, None) => continue,
            };
            if !storage
                .read_list(USAGE, &calls_key, Some(1))
                .unwrap_or_default()
                .is_empty()
            {
                writes.push(StorageWriteOp::delete_list(USAGE, &calls_key));
            }
            writes.push(StorageWriteOp::set_value(
                USAGE,
                format!("{FOLDED_PREFIX}{id}"),
                json!({"index": index, "root": root}),
            ));
        }
    }

    fn append_root_calls_writes(
        storage: &dyn SessionStoragePort,
        id: &str,
        root: &Value,
        writes: &mut Vec<StorageWriteOp>,
    ) {
        let Some(calls) = root["calls"].as_array() else {
            return;
        };
        let calls_key = format!("{CALLS_PREFIX}{id}");
        let stored = storage.read_list(USAGE, &calls_key, None).unwrap_or_default();
        let kept = stored.len() <= calls.len() && stored.iter().zip(calls).all(|(old, new)| old.value == *new);
        if !kept {
            writes.push(StorageWriteOp::delete_list(USAGE, &calls_key));
        }
        let from = if kept { stored.len() } else { 0 };
        writes.extend(
            calls[from..]
                .iter()
                .map(|call| StorageWriteOp::append_list(USAGE, &calls_key, call.clone())),
        );
    }

    fn append_root_write(
        storage: &dyn SessionStoragePort,
        id: &str,
        root: &Value,
        mint: &mut impl FnMut() -> Value,
        writes: &mut Vec<StorageWriteOp>,
    ) {
        let key = format!("{ROOT_PREFIX}{id}");
        let body = without_calls(root);
        match storage.value(USAGE, &key).ok().flatten() {
            Some(stored) if stored["root"] == body => {}
            Some(stored) => writes.push(StorageWriteOp::set_value(
                USAGE,
                &key,
                json!({"index": stored["index"], "root": body}),
            )),
            None => writes.push(StorageWriteOp::set_value(
                USAGE,
                &key,
                json!({"index": mint(), "root": body}),
            )),
        }
        append_root_calls_writes(storage, id, root, writes);
    }

    pub fn writes(
        storage: &dyn SessionStoragePort,
        document: &Value,
        folded: &BTreeSet<String>,
    ) -> Vec<StorageWriteOp> {
        let Some(fields) = document.as_object() else {
            return vec![StorageWriteOp::set_value(USAGE, HEAD, document.clone())];
        };
        let head: Map<String, Value> = fields
            .iter()
            .map(|(name, value)| (name.clone(), if name == "roots" { json!({}) } else { value.clone() }))
            .collect();
        let head = Value::Object(head);
        let stored_head = storage.value(USAGE, HEAD).ok().flatten();
        let mut writes = Vec::new();
        if stored_head.as_ref() != Some(&head) {
            writes.push(StorageWriteOp::set_value(USAGE, HEAD, head));
        }
        let mut next = [ROOT_PREFIX, FOLDED_PREFIX]
            .iter()
            .flat_map(|prefix| storage.scan_values(USAGE, prefix).unwrap_or_default())
            .filter_map(|stored| stored.value["index"].as_u64())
            .max()
            .map_or(0, |last| last + 1);
        let mut mint = || {
            next += 1;
            json!(next - 1)
        };
        let roots = fields.get("roots").and_then(Value::as_object);
        let old_head = stored_head.as_ref().and_then(|head| head["roots"].as_object());
        append_folded_writes(storage, folded, old_head, &mut mint, &mut writes);
        let inside_head = old_head
            .into_iter()
            .flatten()
            .filter(|(id, _)| !folded.contains(*id) && !roots.is_some_and(|roots| roots.contains_key(*id)));
        for (id, root) in inside_head.chain(roots.into_iter().flatten()) {
            append_root_write(storage, id, root, &mut mint, &mut writes);
        }
        writes
    }

    pub fn root_writes(storage: &dyn SessionStoragePort, id: &str, root: Value) -> Vec<StorageWriteOp> {
        let mut document = match storage.value(USAGE, HEAD).ok().flatten() {
            Some(Value::Object(mut head)) => {
                head.insert("roots".into(), json!({}));
                Value::Object(head)
            }
            _ => json!({"version": 1, "roots": {}}),
        };
        document["roots"][id] = root;
        writes(storage, &document, &BTreeSet::new())
    }
}

/// Session naming helpers over [`SessionStoragePort`].
pub mod names {
    use super::super::journal_adapter::{AUTO_NAME_KEY, auto_name, normalize_session_name};
    use super::{MODULE, SESSION_NAME, SessionStoragePort, StorageWriteOp, Value, json};

    pub use super::super::journal_adapter::{AUTO_NAME_MAX, TITLE_MAX, clean_title};

    fn recorded_automatic(storage: &dyn SessionStoragePort) -> Option<String> {
        storage
            .value(MODULE, AUTO_NAME_KEY)
            .ok()
            .flatten()
            .and_then(|v| v.get("automatic").and_then(Value::as_str).map(str::to_string))
    }

    pub fn is_automatic(storage: &dyn SessionStoragePort) -> bool {
        let name = storage.session_name().ok().flatten();
        name.is_some() && name == recorded_automatic(storage)
    }

    pub fn set_user_name(storage: &dyn SessionStoragePort, name: Option<&str>) -> Result<Option<String>, String> {
        let name = name.and_then(normalize_session_name);
        let mut writes = vec![match &name {
            Some(name) => StorageWriteOp::set_value(SESSION_NAME, "", name.clone().into()),
            None => StorageWriteOp::delete_value(SESSION_NAME, ""),
        }];
        if storage.value(MODULE, AUTO_NAME_KEY).ok().flatten().is_some() {
            writes.push(StorageWriteOp::delete_value(MODULE, AUTO_NAME_KEY));
        }
        storage.commit(&writes).map_err(|err| err.to_string())?;
        Ok(name)
    }

    fn write_automatic(storage: &dyn SessionStoragePort, name: &str) -> Result<(), String> {
        storage
            .commit(&[
                StorageWriteOp::set_value(SESSION_NAME, "", name.into()),
                StorageWriteOp::set_value(MODULE, AUTO_NAME_KEY, json!({"version": 1, "automatic": name})),
            ])
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    pub fn apply_auto_name(storage: &dyn SessionStoragePort, prompt: &str) -> Result<Option<String>, String> {
        if storage.session_name().ok().flatten().is_some()
            || storage
                .entries()
                .unwrap_or_default()
                .iter()
                .any(|e| e["type"] == "message")
        {
            return Ok(None);
        }
        let Some(name) = auto_name(prompt) else {
            return Ok(None);
        };
        write_automatic(storage, &name)?;
        Ok(Some(name))
    }

    pub fn replace_auto_name(storage: &dyn SessionStoragePort, title: &str) -> Result<bool, String> {
        let Some(title) = normalize_session_name(title) else {
            return Ok(false);
        };
        if !is_automatic(storage) {
            return Ok(false);
        }
        write_automatic(storage, &title)?;
        Ok(true)
    }
}

//! The usage ledger as session values. The ledger is one document
//! (`{version, roots: {<rootId>: root}, history}`), kept in parts:
//! - the head at `ultron.usage/root`: every field but the roots;
//! - each root at `ultron.usage/roots/<rootId>` as `{index, root}`;
//! - a root's call records as the list `ultron.usage/calls/<rootId>`, one append per call;
//! - a root the ledger folded into `history` at `ultron.usage/folded/<rootId>`, whole.

use std::collections::BTreeSet;

use ultron_json::{JsonMap as Map, JsonValue as Value, json_object};

use crate::ns::USAGE;
use crate::{Session, Write};

const HEAD: &str = "root";
pub const ROOT_PREFIX: &str = "roots/";
pub const FOLDED_PREFIX: &str = "folded/";
pub const CALLS_PREFIX: &str = "calls/";

fn empty_object() -> Value {
    Value::Object(Map::new())
}

/// `root` with `calls` after its reservations; a root that already has `calls` is returned as is.
fn with_calls(root: &Value, calls: Vec<Value>) -> Value {
    let Some(fields) = root.as_object().filter(|fields| !fields.contains_key("calls")) else {
        return root.clone();
    };
    let mut calls = Some(Value::Array(calls));
    let mut whole = Map::new();
    for (name, value) in fields {
        whole.insert(name.clone(), value.clone());
        if name == "reservations"
            && let Some(c) = calls.take()
        {
            whole.insert("calls".into(), c);
        }
    }
    if let Some(c) = calls {
        whole.insert("calls".into(), c);
    }
    Value::Object(whole)
}

fn without_calls(root: &Value) -> Value {
    let mut body = root.clone();
    if let Some(fields) = body.as_object_mut() {
        fields.remove("calls");
    }
    body
}

/// The ledger document from its stored parts: the head, the keyed roots (`(rootId, {index, root})`)
/// and each root's call records.
pub fn assemble<'a>(
    head: Option<&Value>,
    keyed: impl IntoIterator<Item = (&'a str, &'a Value)>,
    calls: impl Fn(&str) -> Vec<Value>,
) -> Option<Value> {
    let mut keyed: Vec<(&str, &Value)> = keyed.into_iter().collect();
    if head.is_none() && keyed.is_empty() {
        return None;
    }
    keyed.sort_by_key(|(_, stored)| stored.get("index").and_then(Value::as_u64));
    let mut document = head.cloned().unwrap_or_else(|| json_object!("version" => 1));
    let fields = document.as_object_mut()?;
    if !fields.get("roots").is_some_and(Value::is_object) {
        fields.insert("roots".into(), empty_object());
    }
    if let Some(roots) = fields.get_mut("roots").and_then(Value::as_object_mut) {
        for (id, stored) in keyed {
            let root = stored.get("root").unwrap_or(&Value::Null);
            roots.insert(id.into(), with_calls(root, calls(id)));
        }
    }
    Some(document)
}

fn stored_calls(session: &Session, id: &str) -> Vec<Value> {
    session
        .state()
        .list(USAGE, &format!("{CALLS_PREFIX}{id}"))
        .iter()
        .map(|element| element.value.clone())
        .collect()
}

fn read_parts(session: &Session, prefixes: &[&str]) -> Option<Value> {
    let state = session.state();
    let keyed: Vec<(&str, &Value)> = prefixes
        .iter()
        .flat_map(|prefix| {
            state
                .scan_values(USAGE, prefix)
                .into_iter()
                .map(|stored| (&stored.key[prefix.len()..], &stored.value))
        })
        .collect();
    assemble(session.value(USAGE, HEAD), keyed, |id| stored_calls(session, id))
}

/// The ledger document the usage ledger works on: the roots it has not folded.
pub fn read(session: &Session) -> Option<Value> {
    read_parts(session, &[ROOT_PREFIX])
}

/// The ledger document with the folded roots too, as the usage report reads it.
pub fn read_all(session: &Session) -> Option<Value> {
    read_parts(session, &[FOLDED_PREFIX, ROOT_PREFIX])
}

/// One root of the session's ledger, without its call records unless an old head holds it.
pub fn root(session: &Session, id: &str) -> Option<Value> {
    match session.value(USAGE, &format!("{ROOT_PREFIX}{id}")) {
        Some(stored) => Some(stored.get("root").cloned().unwrap_or(Value::Null)),
        None => session.value(USAGE, HEAD)?.get("roots")?.get(id).cloned(),
    }
}

fn append_folded_writes(
    session: &Session,
    folded: &BTreeSet<String>,
    old_head: Option<&Map>,
    mint: &mut impl FnMut() -> Value,
    writes: &mut Vec<Write>,
) {
    let state = session.state();
    for id in folded {
        let key = format!("{ROOT_PREFIX}{id}");
        let calls_key = format!("{CALLS_PREFIX}{id}");
        let stored_pair = (
            state.value(USAGE, &key),
            old_head.and_then(|roots| roots.get(id)),
        );
        let (index, root) = match stored_pair {
            (Some(stored), _) => {
                writes.push(Write::delete(USAGE, &key));
                let stored_root = stored.value.get("root").unwrap_or(&Value::Null);
                let root = with_calls(stored_root, stored_calls(session, id));
                let idx = stored.value.get("index").cloned().unwrap_or(Value::Null);
                (idx, root)
            }
            (None, Some(root)) => (mint(), root.clone()),
            (None, None) => continue,
        };
        if !state.list(USAGE, &calls_key).is_empty() {
            writes.push(Write::delete_list(USAGE, &calls_key));
        }
        writes.push(Write::set(
            USAGE,
            &format!("{FOLDED_PREFIX}{id}"),
            json_object!("index" => index, "root" => root),
        ));
    }
}

fn append_root_calls_writes(session: &Session, id: &str, root: &Value, writes: &mut Vec<Write>) {
    let Some(calls) = root.get("calls").and_then(Value::as_array) else {
        return;
    };
    let calls_key = format!("{CALLS_PREFIX}{id}");
    let stored = session.state().list(USAGE, &calls_key);
    let kept = stored.len() <= calls.len()
        && stored.iter().zip(calls).all(|(old, new)| old.value == *new);
    if !kept {
        writes.push(Write::delete_list(USAGE, &calls_key));
    }
    let from = if kept { stored.len() } else { 0 };
    writes.extend(
        calls[from..]
            .iter()
            .map(|call| Write::append(USAGE, &calls_key, call.clone())),
    );
}

fn append_root_write(
    session: &Session,
    id: &str,
    root: &Value,
    mint: &mut impl FnMut() -> Value,
    writes: &mut Vec<Write>,
) {
    let key = format!("{ROOT_PREFIX}{id}");
    let body = without_calls(root);
    match session.state().value(USAGE, &key) {
        Some(stored) if stored.value.get("root") == Some(&body) => {}
        Some(stored) => {
            let idx = stored.value.get("index").cloned().unwrap_or(Value::Null);
            writes.push(Write::set(USAGE, &key, json_object!("index" => idx, "root" => body)));
        }
        None => {
            let idx = mint();
            writes.push(Write::set(USAGE, &key, json_object!("index" => idx, "root" => body)));
        }
    }
    append_root_calls_writes(session, id, root, writes);
}

/// The writes that store `document`: its head when that changed, each root that differs from the
/// stored one, and the call records a root gained. A stored root the document lacks stays, unless
/// `folded` names it: that one moves to the folded roots.
pub fn writes(session: &Session, document: &Value, folded: &BTreeSet<String>) -> Vec<Write> {
    let Some(fields) = document.as_object() else {
        return vec![Write::set(USAGE, HEAD, document.clone())];
    };
    let head: Map = fields
        .iter()
        .map(|(name, value)| {
            let entry = if name == "roots" { empty_object() } else { value.clone() };
            (name.clone(), entry)
        })
        .collect();
    let head = Value::Object(head);
    let stored_head = session.value(USAGE, HEAD);
    let mut writes = Vec::new();
    if stored_head != Some(&head) {
        writes.push(Write::set(USAGE, HEAD, head));
    }

    let state = session.state();
    let mut next = [ROOT_PREFIX, FOLDED_PREFIX]
        .iter()
        .flat_map(|prefix| state.scan_values(USAGE, prefix))
        .filter_map(|stored| stored.value.get("index").and_then(Value::as_u64))
        .max()
        .map_or(0, |last| last + 1);

    let mut mint = || {
        next += 1;
        Value::from(next - 1)
    };

    let roots = fields.get("roots").and_then(Value::as_object);
    let old_head = stored_head.and_then(|head| head.get("roots")).and_then(Value::as_object);
    append_folded_writes(session, folded, old_head, &mut mint, &mut writes);

    let inside_head = old_head.into_iter().flatten().filter(|(id, _)| {
        !folded.contains(*id) && !roots.is_some_and(|roots| roots.contains_key(id))
    });
    for (id, root) in inside_head.chain(roots.into_iter().flatten()) {
        append_root_write(session, id, root, &mut mint, &mut writes);
    }
    writes
}

/// The writes that store one root, leaving the rest of the ledger as it is.
pub fn root_writes(session: &Session, id: &str, root: Value) -> Vec<Write> {
    let mut document = match session.value(USAGE, HEAD) {
        Some(Value::Object(head)) => {
            let mut head = head.clone();
            head.insert("roots".into(), empty_object());
            Value::Object(head)
        }
        _ => json_object!("version" => 1, "roots" => empty_object()),
    };
    if let Some(roots) = document.get_mut("roots").and_then(Value::as_object_mut) {
        roots.insert(id.into(), root);
    }
    writes(session, &document, &BTreeSet::new())
}

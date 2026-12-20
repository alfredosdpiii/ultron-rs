//! `diffRevisions` (packages/chord/src/state/diff.ts): the compact op batch a replicated state publishes between two
//! revisions.
//!
//! Upstream compares array items by reference for its permutation and shift detection, which only finds moved
//! containers when a draft kept their identity. Rust values have no identity: here only primitives are matched by
//! value in those two searches, and containers always fall back to the per-index diff, as a freshly built revision
//! does upstream. Counting mismatches uses deep equality, which emits the same ops as upstream's identity count.

use crate::tracker::{MAX_DELTA_OPERATIONS, emit_string};
use crate::{Op, Path, RESERVED_SEGMENTS, Seg};
use jsrt::utf16;
use ultron_json::{JsonMap as Map, JsonNumber, JsonValue as Value};

fn emit_set(path: &[Seg], value: &Value, ops: &mut Vec<Op>) {
    if path.is_empty() {
        ops.push(Op::Replace(value.clone()));
    } else {
        ops.push(Op::Set(path.to_vec(), value.clone()));
    }
}

fn is_primitive(value: &Value) -> bool {
    !matches!(value, Value::Array(_) | Value::Object(_))
}

/// Upstream `===` on array items: primitives by value, containers never (see the module docs).
fn same(left: &Value, right: &Value) -> bool {
    is_primitive(left) && left == right
}

fn permutation(before: &[Value], after: &[Value]) -> Option<Vec<usize>> {
    if before.len() != after.len() || !before.iter().chain(after).all(is_primitive) {
        return None;
    }
    let mut used = vec![false; before.len()];
    let mut order = Vec::with_capacity(after.len());
    for item in after {
        let index = (0..before.len()).find(|&i| !used[i] && before[i] == *item)?;
        used[index] = true;
        order.push(index);
    }
    Some(order)
}

fn find_shift_offset(first: &[Value], second: &[Value]) -> Option<usize> {
    let length = first.len();
    let mut candidates = 0;
    for offset in 1..length {
        if candidates >= 16 {
            break;
        }
        if !same(&first[offset], &second[0]) {
            continue;
        }
        candidates += 1;
        if (offset..length).all(|idx| same(&first[idx], &second[idx - offset])) {
            return Some(offset);
        }
    }
    None
}

fn emit_same_length_shift(before: &[Value], after: &[Value], path: &[Seg], ops: &mut Vec<Op>) -> bool {
    let length = before.len();
    if length < 2 {
        return false;
    }
    if let Some(removed) = find_shift_offset(before, after) {
        ops.push(Op::Splice(path.to_vec(), 0, removed, Vec::new()));
        ops.push(Op::Splice(
            path.to_vec(),
            length - removed,
            0,
            after[length - removed..].to_vec(),
        ));
        return true;
    }
    if let Some(inserted) = find_shift_offset(after, before) {
        ops.push(Op::Splice(path.to_vec(), 0, 0, after[..inserted].to_vec()));
        ops.push(Op::Splice(path.to_vec(), length, inserted, Vec::new()));
        return true;
    }
    false
}

fn with(path: &[Seg], segment: Seg) -> Path {
    let mut next = path.to_vec();
    next.push(segment);
    next
}

fn diff_same_length_array(before: &[Value], after: &[Value], path: &[Seg], ops: &mut Vec<Op>) {
    let mismatches = before.iter().zip(after).filter(|(b, a)| b != a).count();
    if mismatches == 0 {
        return;
    }
    if mismatches > 1 {
        if let Some(order) = permutation(before, after) {
            ops.push(Op::Move(path.to_vec(), order));
            return;
        }
        if emit_same_length_shift(before, after, path, ops) {
            return;
        }
    }
    for (index, (b, a)) in before.iter().zip(after).enumerate() {
        if ops.len() > MAX_DELTA_OPERATIONS {
            return;
        }
        diff_value(b, a, &with(path, Seg::Index(index)), ops);
    }
}

fn diff_resized_array(before: &[Value], after: &[Value], path: &[Seg], ops: &mut Vec<Op>) {
    let shortest = before.len().min(after.len());
    let mut prefix = 0;
    while prefix < shortest && before[prefix] == after[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < shortest - prefix && before[before.len() - 1 - suffix] == after[after.len() - 1 - suffix] {
        suffix += 1;
    }
    ops.push(Op::Splice(
        path.to_vec(),
        prefix,
        before.len() - prefix - suffix,
        after[prefix..after.len() - suffix].to_vec(),
    ));
}

fn diff_array(before: &[Value], after: &[Value], path: &[Seg], ops: &mut Vec<Op>) {
    if before.len() == after.len() {
        diff_same_length_array(before, after, path, ops);
    } else {
        diff_resized_array(before, after, path, ops);
    }
}

fn diff_object(before: &Map, after: &Map, path: &[Seg], ops: &mut Vec<Op>) {
    if before
        .keys()
        .chain(after.keys())
        .any(|k| RESERVED_SEGMENTS.contains(&k.as_str()))
    {
        if before != after {
            emit_set(path, &Value::Object(after.clone()), ops);
        }
        return;
    }
    for (key, value) in after {
        if ops.len() > MAX_DELTA_OPERATIONS {
            return;
        }
        let child = with(path, Seg::Key(key.clone()));
        match before.get(key) {
            Some(previous) => diff_value(previous, value, &child, ops),
            None => emit_set(&child, value, ops),
        }
    }
    for key in before.keys() {
        if ops.len() > MAX_DELTA_OPERATIONS {
            return;
        }
        if !after.contains_key(key) {
            ops.push(Op::Delete(with(path, Seg::Key(key.clone()))));
        }
    }
}

fn diff_value(before: &Value, after: &Value, path: &[Seg], ops: &mut Vec<Op>) {
    if ops.len() > MAX_DELTA_OPERATIONS || (is_primitive(before) && before == after) {
        return;
    }
    match (before, after) {
        (Value::String(b), Value::String(a)) if !path.is_empty() => emit_string(ops, path.to_vec(), b, a),
        (Value::Array(b), Value::Array(a)) => diff_array(b, a, path, ops),
        (Value::Object(b), Value::Object(a)) => diff_object(b, a, path, ops),
        _ => emit_set(path, after, ops),
    }
}

fn number_text(value: &JsonNumber) -> usize {
    value.to_string().len()
}

fn json_cost(value: &Value) -> usize {
    match value {
        Value::Null => 4,
        Value::String(s) => utf16::len(s) + 2,
        Value::Number(n) => number_text(n),
        Value::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        Value::Array(items) => {
            let body: usize = items.iter().map(json_cost).sum();
            2 + body + items.len().saturating_sub(1)
        }
        Value::Object(map) => {
            let body: usize = map.iter().map(|(key, val)| utf16::len(key) + 3 + json_cost(val)).sum();
            2 + body + map.len().saturating_sub(1)
        }
    }
}

fn path_cost(path: &[Seg]) -> usize {
    2 + path
        .iter()
        .map(|s| match s {
            Seg::Key(k) => utf16::len(k) + 2,
            Seg::Index(i) => i.to_string().len(),
        })
        .sum::<usize>()
        + path.len().saturating_sub(1)
}

fn op_cost(op: &Op) -> usize {
    match op {
        Op::Replace(value) => 6 + json_cost(value),
        Op::Set(path, value) => 7 + path_cost(path) + json_cost(value),
        Op::Delete(path) => 6 + path_cost(path),
        Op::Append(path, text) => 7 + path_cost(path) + utf16::len(text) + 2,
        Op::Trim(path, count) => 7 + path_cost(path) + count.to_string().len(),
        Op::Splice(path, index, remove, items) => {
            let items_cost = json_cost(&Value::Array(items.clone()));
            10 + path_cost(path) + index.to_string().len() + remove.to_string().len() + items_cost
        }
        Op::Move(path, order) => {
            let perm = Value::Array(order.iter().map(|&idx| Value::from(idx)).collect());
            7 + path_cost(path) + json_cost(&perm)
        }
    }
}

pub fn diff_revisions(before: &Value, after: &Value) -> Vec<Op> {
    let mut ops = Vec::new();
    diff_value(before, after, &[], &mut ops);
    if ops.len() > MAX_DELTA_OPERATIONS {
        return vec![Op::Replace(after.clone())];
    }
    if ops.is_empty() || matches!(ops[0], Op::Replace(_)) {
        return ops;
    }
    let delta_cost = 2 + ops.iter().map(|op| op_cost(op) + 1).sum::<usize>();
    if delta_cost < 65_536 {
        return ops;
    }
    let snapshot_cost = json_cost(after) + 6;
    if delta_cost >= snapshot_cost {
        vec![Op::Replace(after.clone())]
    } else {
        ops
    }
}

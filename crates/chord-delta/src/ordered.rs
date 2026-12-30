//! Ordered row edits and sorted top-level splices (port of `contracts/ordered.ts` and `host/sorted-splices.ts` at `d5c6ac06`).

use crate::Op;
use serde_json::Value;
use std::cmp::Ordering;

/// Direction for all fields of an ordered collection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OrderDirection {
    #[default]
    Asc,
    Desc,
}

impl OrderDirection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

/// Identity and effective sort specification of an ordered collection of JSON object rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderedSpec {
    pub key: Vec<String>,
    /// Effective total order: declared order fields followed by any key fields not already listed.
    pub order: Vec<String>,
    pub direction: OrderDirection,
}

impl OrderedSpec {
    /// Build an `OrderedSpec`, deriving the effective total order (`order` followed by remaining `key` fields).
    pub fn new(key: Vec<String>, order: Vec<String>, direction: OrderDirection) -> Self {
        let mut effective = order;
        for field in &key {
            if !effective.iter().any(|existing| existing == field) {
                effective.push(field.clone());
            }
        }
        Self {
            key,
            order: effective,
            direction,
        }
    }

    pub fn compare(&self, left: &Value, right: &Value) -> Ordering {
        compare_rows(self, left, right)
    }

    pub fn same_key(&self, left: &Value, right: &Value) -> bool {
        same_key(self, left, right)
    }

    pub fn sort_rows(&self, rows: &mut [Value]) {
        rows.sort_by(|a, b| self.compare(a, b));
    }
}

fn compare_scalars(a: Option<&Value>, b: Option<&Value>) -> Ordering {
    match (a, b) {
        (Some(Value::String(x)), Some(Value::String(y))) => x.encode_utf16().cmp(y.encode_utf16()),
        (Some(Value::Number(x)), Some(Value::Number(y))) => {
            x.as_f64().unwrap_or(0.0).total_cmp(&y.as_f64().unwrap_or(0.0))
        }
        (Some(Value::Bool(x)), Some(Value::Bool(y))) => x.cmp(y),
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(x), Some(y)) => x.to_string().encode_utf16().cmp(y.to_string().encode_utf16()),
    }
}

/// Compare two JSON object rows by `spec`'s effective order and direction.
pub fn compare_rows(spec: &OrderedSpec, left: &Value, right: &Value) -> Ordering {
    for field in &spec.order {
        let cmp = compare_scalars(left.get(field), right.get(field));
        if cmp != Ordering::Equal {
            return match spec.direction {
                OrderDirection::Asc => cmp,
                OrderDirection::Desc => cmp.reverse(),
            };
        }
    }
    Ordering::Equal
}

/// Whether two JSON object rows share every key field declared in `spec`.
pub fn same_key(spec: &OrderedSpec, left: &Value, right: &Value) -> bool {
    spec.key.iter().all(|field| left.get(field) == right.get(field))
}

#[derive(Default)]
struct SpliceAcc {
    ops: Vec<Op>,
    open: Option<(usize, usize, Vec<Value>)>,
}

impl SpliceAcc {
    fn flush(&mut self) {
        if let Some((at, removed, rows)) = self.open.take() {
            self.ops.push(Op::Splice(Vec::new(), at, removed, rows));
        }
    }

    fn remove(&mut self, at: usize) {
        self.open.get_or_insert_with(|| (at, 0, Vec::new())).1 += 1;
    }

    fn insert(&mut self, at: usize, row: &Value) {
        self.open.get_or_insert_with(|| (at, 0, Vec::new())).2.push(row.clone());
    }
}

/// Merge-walk `before` and `after` (both sorted by `spec`) to produce ascending top-level `Op::Splice` edits.
///
/// Identical rows at matching keys emit nothing; contiguous inserts, deletes, and in-place row updates coalesce
/// into minimal top-level `["p", [], at, removed, rows]` operations matching `sortedSplices` at `d5c6ac06`.
pub fn sorted_splices(before: &[Value], after: &[Value], spec: &OrderedSpec) -> Vec<Op> {
    let mut acc = SpliceAcc::default();
    let (mut i, mut j) = (0usize, 0usize);
    while i < before.len() || j < after.len() {
        match (before.get(i), after.get(j)) {
            (Some(a), Some(b)) if same_key(spec, a, b) => {
                if a == b {
                    acc.flush();
                } else {
                    acc.remove(j);
                    acc.insert(j, b);
                }
                i += 1;
                j += 1;
            }
            (Some(_), None) => {
                acc.remove(j);
                i += 1;
            }
            (Some(a), Some(b)) if compare_rows(spec, a, b) == Ordering::Less => {
                acc.remove(j);
                i += 1;
            }
            (_, Some(b)) => {
                acc.insert(j, b);
                j += 1;
            }
            (None, None) => break,
        }
    }
    acc.flush();
    acc.ops
}

//! JavaScript semantics only the session format uses: `Array.prototype.join`'s `String`,
//! `??`/`== null`, `new Date(value)` of a JSON value, and V8's comparator sort. The shared
//! primitives are in [`jsrt`].

use ultron_json::JsonValue;

/// `undefined` or `null`, the values `??` and `== null` treat as missing.
pub fn nullish(value: Option<&JsonValue>) -> bool {
    matches!(value, None | Some(JsonValue::Null))
}

/// `String(value)` as `Array.prototype.join` applies it: `null` and `undefined` become "".
pub fn join_string(value: Option<&JsonValue>) -> String {
    match value {
        None | Some(JsonValue::Null) => String::new(),
        Some(JsonValue::Bool(flag)) => flag.to_string(),
        Some(JsonValue::Number(num)) => jsrt::number::json_to_string(num),
        Some(JsonValue::String(text)) => text.clone(),
        Some(JsonValue::Array(items)) => items
            .iter()
            .map(|item| join_string(Some(item)))
            .collect::<Vec<_>>()
            .join(","),
        Some(JsonValue::Object(_)) => "[object Object]".to_string(),
    }
}

/// `new Date(value).getTime()` for a JSON value; `None` is `NaN` (an invalid date).
pub fn date_value(value: Option<&JsonValue>) -> Option<i64> {
    match value? {
        JsonValue::String(text) => jsrt::date::parse_date(text),
        JsonValue::Array(_) | JsonValue::Object(_) => None,
        other => jsrt::date::time_clip(jsrt::value::number(other)),
    }
}

/// A timestamp as a JSON number, or `null` for an invalid date (as `JSON.stringify(NaN)` writes it).
pub fn date_json(value: Option<&JsonValue>) -> JsonValue {
    date_value(value).map_or(JsonValue::Null, JsonValue::from)
}

fn natural_run_len<T>(items: &[T], less: &impl Fn(&T, &T) -> bool) -> (usize, bool) {
    let mut run = 2;
    let descending = less(&items[1], &items[0]);

    while run < items.len() {
        let order_less = less(&items[run], &items[run - 1]);
        if descending != order_less {
            break;
        }
        run += 1;
    }

    (run, descending)
}

fn binary_insert<T>(items: &mut [T], start: usize, less: &impl Fn(&T, &T) -> bool) {
    let (mut left, mut right) = (0, start);

    while left < right {
        let mid = left + (right - left) / 2;
        if less(&items[start], &items[mid]) {
            right = mid;
        } else {
            left = mid + 1;
        }
    }

    items[left..=start].rotate_right(1);
}

/// `Array.prototype.sort` with a comparator, as V8 runs it on arrays under 64 elements (one natural
/// run, then binary insertion). A `NaN` comparison counts as equal. Stable; never panics on an
/// inconsistent comparator.
// ponytail: V8 merges runs for 64+ elements; for consistent comparators any stable sort agrees.
pub fn sort_by<T>(items: &mut [T], compare: impl Fn(&T, &T) -> f64) {
    if items.len() < 2 {
        return;
    }

    let less = |lhs: &T, rhs: &T| compare(lhs, rhs) < 0.0;
    let (run, descending) = natural_run_len(items, &less);

    if descending {
        items[..run].reverse();
    }
    for start in run..items.len() {
        binary_insert(items, start, &less);
    }
}

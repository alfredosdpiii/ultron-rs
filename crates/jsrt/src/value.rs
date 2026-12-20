//! JavaScript coercions of JSON values: truthiness, `String(value)`, and `Number(value)`.

use ultron_json::JsonValue;

/// JavaScript truthiness of a JSON value (`None` represents `undefined`).
pub fn truthy(value: Option<&JsonValue>) -> bool {
    match value {
        None | Some(JsonValue::Null) => false,
        Some(JsonValue::Bool(flag)) => *flag,
        Some(JsonValue::Number(num)) => num.as_f64().is_some_and(|val| val != 0.0 && !val.is_nan()),
        Some(JsonValue::String(text)) => !text.is_empty(),
        Some(JsonValue::Array(_) | JsonValue::Object(_)) => true,
    }
}

/// JavaScript `String(value)` coercion (`None` represents `undefined`).
pub fn string(value: Option<&JsonValue>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(JsonValue::Null) => "null".to_string(),
        Some(JsonValue::Bool(flag)) => flag.to_string(),
        Some(JsonValue::Number(num)) => crate::number::json_to_string(num),
        Some(JsonValue::String(text)) => text.clone(),
        Some(JsonValue::Array(items)) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    string(Some(item))
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(JsonValue::Object(_)) => "[object Object]".to_string(),
    }
}

/// JavaScript `Number(value)` coercion on JSON values.
pub fn number(value: &JsonValue) -> f64 {
    match value {
        JsonValue::Null => 0.0,
        JsonValue::Bool(flag) => f64::from(u8::from(*flag)),
        JsonValue::Number(num) => crate::number::json_value(num),
        JsonValue::String(text) => crate::number::parse(text),
        JsonValue::Array(_) | JsonValue::Object(_) => f64::NAN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truthiness_matches_js() {
        for raw in ["null", "false", "0", "-0.0", "0.0", "\"\"", "-0"] {
            let parsed = ultron_json::parse(raw).unwrap();
            assert!(!truthy(Some(&parsed)), "{raw}");
        }
        for raw in ["true", "1", "-1", "0.5", "\"0\"", "\"false\"", "\" \"", "[]", "{}"] {
            let parsed = ultron_json::parse(raw).unwrap();
            assert!(truthy(Some(&parsed)), "{raw}");
        }
        assert!(!truthy(None));
    }

    #[test]
    fn string_coercion() {
        let nested = ultron_json::parse("[1, null, [2, null], {}]").unwrap();
        assert_eq!(string(Some(&nested)), "1,,2,,[object Object]");
        assert_eq!(string(Some(&JsonValue::Null)), "null");
        assert_eq!(string(Some(&ultron_json::parse("[null]").unwrap())), "");
        assert_eq!(string(Some(&ultron_json::parse("[[null, 1]]").unwrap())), ",1");
        assert_eq!(string(Some(&JsonValue::from(1e21))), "1e+21");
        assert_eq!(string(Some(&JsonValue::from(-0.0))), "0");
        assert_eq!(string(Some(&JsonValue::from(1.0))), "1");
        assert_eq!(string(Some(&JsonValue::Bool(true))), "true");
        assert_eq!(string(None), "undefined");
    }

    #[test]
    fn number_coercion() {
        assert_eq!(number(&JsonValue::Null), 0.0);
        assert_eq!(number(&JsonValue::Bool(true)), 1.0);
        assert_eq!(number(&JsonValue::from(" 0b11 ")), 3.0);
        assert_eq!(number(&JsonValue::from("")), 0.0);
        assert!(number(&JsonValue::from("5s")).is_nan());
        assert!(number(&ultron_json::parse("{}").unwrap()).is_nan());
        assert!(number(&ultron_json::parse("[1]").unwrap()).is_nan());
        let big = ultron_json::parse("9007199254740993").unwrap();
        assert_eq!(number(&big), 9_007_199_254_740_992.0);
    }
}

//! Validation helpers for JSON payloads received by host APIs.

use ultron_json::{JsonMap, JsonValue};

/// Rejects any payload key outside `allowed`, naming the first unknown key in insertion order.
pub fn fields(payload: &JsonMap, allowed: &[&str]) -> Result<(), String> {
    match payload.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => Err(format!("Unknown payload field: {key}")),
        None => Ok(()),
    }
}

/// Validates that `value` is a string non-empty after JavaScript `trim()`, returning it untrimmed.
pub fn nonempty_string(value: Option<&JsonValue>, name: &str) -> Result<String, String> {
    match value.and_then(JsonValue::as_str) {
        Some(text) if !crate::string::trim(text).is_empty() => Ok(text.to_string()),
        _ => Err(format!("{name} must be a nonempty string")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_fields() {
        let parsed = ultron_json::parse(r#"{"name":1,"zeta":2,"alpha":3}"#).unwrap();
        let payload = parsed.as_object().unwrap();
        assert_eq!(
            fields(payload, &["name"]),
            Err("Unknown payload field: zeta".to_string())
        );
        assert_eq!(fields(payload, &["name", "zeta", "alpha"]), Ok(()));
        assert_eq!(fields(&JsonMap::new(), &[]), Ok(()));
    }

    #[test]
    fn validates_nonempty_string() {
        assert_eq!(
            nonempty_string(Some(&JsonValue::from(" a ")), "name"),
            Ok(" a ".to_string())
        );

        let blanks = [
            JsonValue::from(""),
            JsonValue::from(" \u{feff}\n"),
            JsonValue::from(1),
            JsonValue::Null,
        ];
        for blank in blanks {
            assert_eq!(
                nonempty_string(Some(&blank), "name"),
                Err("name must be a nonempty string".to_string())
            );
        }

        assert_eq!(
            nonempty_string(None, "key"),
            Err("key must be a nonempty string".to_string())
        );
    }
}

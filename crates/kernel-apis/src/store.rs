//! Durable module documents: the format version a stored document is read at.

use ultron_json::JsonValue;

/// `readVersioned`: a document without its version field reads as version 1; another version is refused.
pub fn read_versioned(
    namespace: &str,
    saved: Option<JsonValue>,
    field: &str,
) -> Result<Option<JsonValue>, String> {
    let Some(JsonValue::Object(mut document)) = saved else {
        return Ok(saved);
    };

    match document.get(field) {
        None => {
            document.insert(field.to_string(), JsonValue::from(1));
            Ok(Some(JsonValue::Object(document)))
        }
        Some(JsonValue::Number(number)) if number.as_f64() == Some(1.0) => {
            Ok(Some(JsonValue::Object(document)))
        }
        Some(version) => Err(format!(
            concat!(
                "Cannot resume: session value {namespace} has format version {version}, ",
                "but this Ultron reads only format version 1. It was left unchanged; ",
                "open the session with the Ultron version that wrote it, or upgrade."
            ),
            namespace = namespace,
            version = version,
        )),
    }
}

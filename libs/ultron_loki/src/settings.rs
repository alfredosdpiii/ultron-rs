//! Global `loki` settings (`mode`, `hygiene`, `autoInit`, `autoCommit`, `ignoreRepos`).

use ultron_json::{JsonMap, JsonValue};

pub const KEY: &str = "loki";

const VALID_MODES: [&str; 3] = ["on", "advise", "off"];
const VALID_HYGIENE: [&str; 3] = ["on", "all", "off"];

pub fn saved(global: &JsonMap) -> JsonMap {
    let mut out = JsonMap::new();
    let Some(JsonValue::Object(configured)) = global.get(KEY) else {
        return out;
    };

    if let Some(mode) = configured
        .get("mode")
        .and_then(JsonValue::as_str)
        .filter(|value| VALID_MODES.contains(value))
    {
        out.insert("mode".into(), JsonValue::from(mode));
    }

    if let Some(hygiene) = configured
        .get("hygiene")
        .and_then(JsonValue::as_str)
        .filter(|value| VALID_HYGIENE.contains(value))
    {
        out.insert("hygiene".into(), JsonValue::from(hygiene));
    }

    for key in ["autoInit", "autoCommit"] {
        if let Some(JsonValue::Bool(flag)) = configured.get(key) {
            out.insert(key.into(), JsonValue::Bool(*flag));
        }
    }

    if let Some(JsonValue::Array(items)) = configured.get("ignoreRepos") {
        let repos: Vec<JsonValue> = items
            .iter()
            .filter(|item| item.as_str().is_some_and(|text| !text.trim().is_empty()))
            .cloned()
            .collect();
        out.insert("ignoreRepos".into(), JsonValue::Array(repos));
    }

    out
}

pub fn patched(global: &JsonMap, patch: &[(&str, Option<JsonValue>)]) -> JsonValue {
    let mut loki = saved(global);
    for (key, value) in patch {
        match value {
            Some(val) => {
                loki.insert((*key).to_string(), val.clone());
            }
            None => {
                loki.remove(key);
            }
        }
    }
    JsonValue::Object(loki)
}

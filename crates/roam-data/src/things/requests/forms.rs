//! Request form schemas, fingerprinting, default choice extraction (`request-forms.ts`), and built-in types.

use crate::things::requests::contract::{DEFAULT_REQUEST_LIFETIME_MS, RequestError, RequestTallyVisibility};
use crate::things::requests::rules::{CustomRuleFn, RequestRule};
use roam_core::access::Rung;
use roam_core::policy_engine::{ValueFieldSchema, check_value_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub const ASK_ELEVATION_TYPE: &str = "pi.things.elevation";
pub const ASK_ROLE_TYPE: &str = "pi.things.role";
pub const QUESTION_TYPE: &str = "pi.things.question";
pub const THING_REQUEST_TYPE: &str = "pi.things.thing";

/// Object schema for validating request inputs and answers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectFormSchema {
    #[serde(default)]
    pub properties: BTreeMap<String, ValueFieldSchema>,
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub additional_properties: bool,
}

impl ObjectFormSchema {
    pub fn open() -> Self {
        Self {
            properties: BTreeMap::new(),
            required: Vec::new(),
            additional_properties: true,
        }
    }

    pub fn strict(properties: BTreeMap<String, ValueFieldSchema>, required: Vec<String>) -> Self {
        Self {
            properties,
            required,
            additional_properties: false,
        }
    }
}

/// Validates a JSON object against `schema`.
pub fn validate_form_object(schema: &ObjectFormSchema, value: &Value) -> Result<(), RequestError> {
    let Some(map) = value.as_object() else {
        return Err(RequestError::InvalidArgs("form value must be a JSON object".to_owned()));
    };
    for req in &schema.required {
        if !map.contains_key(req) {
            return Err(RequestError::InvalidArgs(format!("missing required field `{req}`")));
        }
    }
    for (key, val) in map {
        if let Some(field_schema) = schema.properties.get(key) {
            check_value_schema(field_schema, val)
                .map_err(|reason| RequestError::InvalidArgs(format!("field `{key}`: {reason}")))?;
        } else if !schema.additional_properties {
            return Err(RequestError::InvalidArgs(format!("unexpected field `{key}`")));
        }
    }
    Ok(())
}

/// Deterministic SHA-256 hex fingerprint of a request type's input + answer schemas.
pub fn form_schema_fingerprint(input: &ObjectFormSchema, answer: &ObjectFormSchema) -> String {
    let mut hasher = Sha256::new();
    let payload = serde_json::json!({ "input": input, "answer": answer }).to_string();
    hasher.update(payload.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// One button option derived for a default form (`Choice` in `request-forms.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceOption {
    pub value: Value,
    pub label: Option<String>,
}

/// Derives default button choices when an answer schema is empty, single-boolean, or single-OneOf (`request-forms.ts`).
pub fn default_choices(answer: &ObjectFormSchema) -> Option<Vec<ChoiceOption>> {
    if answer.additional_properties {
        return None;
    }
    if answer.properties.is_empty() {
        return Some(vec![ChoiceOption {
            value: serde_json::json!({}),
            label: None,
        }]);
    }
    if answer.properties.len() != 1 || answer.required.len() != 1 {
        return None;
    }
    let (name, field) = answer.properties.iter().next()?;
    if answer.required.first().map(String::as_str) != Some(name.as_str()) {
        return None;
    }
    choices_for_field(name, field)
}

fn choices_for_field(name: &str, field: &ValueFieldSchema) -> Option<Vec<ChoiceOption>> {
    match field {
        ValueFieldSchema::Bool => Some(vec![
            ChoiceOption {
                value: serde_json::json!({ name: true }),
                label: Some("true".to_owned()),
            },
            ChoiceOption {
                value: serde_json::json!({ name: false }),
                label: Some("false".to_owned()),
            },
        ]),
        ValueFieldSchema::OneOf { values } if !values.is_empty() => one_of_choices(name, values),
        _ => None,
    }
}

fn one_of_choices(name: &str, values: &[Value]) -> Option<Vec<ChoiceOption>> {
    if values.iter().any(|v| v.is_object() || v.is_array() || v.is_null()) {
        return None;
    }
    let mut unique = Vec::new();
    for v in values {
        if !unique.contains(v) {
            unique.push(v.clone());
        }
    }
    let mut seen = BTreeSet::new();
    let ambiguous = unique
        .iter()
        .any(|v| !seen.insert(v.as_str().map_or_else(|| v.to_string(), str::to_owned)));
    let opts = unique
        .into_iter()
        .map(|v| {
            let label = if ambiguous {
                v.to_string()
            } else {
                v.as_str().map_or_else(|| v.to_string(), str::to_owned)
            };
            ChoiceOption {
                value: serde_json::json!({ name: v }),
                label: Some(label),
            }
        })
        .collect();
    Some(opts)
}

/// Optional domain-level answer validator run after schema validation (e.g., Question choices check).
pub type AnswerValidator = Arc<dyn Fn(&Value, &Value) -> Result<(), RequestError> + Send + Sync>;

/// Declaration of a request type registered in `RequestStore`.
#[derive(Clone)]
pub struct RequestTypeDef {
    pub name: String,
    pub version: u64,
    pub input_schema: ObjectFormSchema,
    pub answer_schema: ObjectFormSchema,
    pub at_least: Rung,
    pub default_rule: RequestRule,
    pub tally: RequestTallyVisibility,
    pub worker_raise: bool,
    pub agents_only: bool,
    pub lifetime_ms: i64,
    pub notice: bool,
    pub validate_answer: Option<AnswerValidator>,
    pub custom_rule: Option<CustomRuleFn>,
}

impl RequestTypeDef {
    pub fn fingerprint(&self) -> String {
        form_schema_fingerprint(&self.input_schema, &self.answer_schema)
    }
}

/// Returns the built-in request types matching `request-builtins.ts` and `request-question.ts`.
pub fn builtin_request_types() -> Vec<RequestTypeDef> {
    vec![elevation_type_def(), question_type_def(), thing_request_type_def()]
}

fn elevation_type_def() -> RequestTypeDef {
    let mut answer_props = BTreeMap::new();
    answer_props.insert(
        "workspace".to_owned(),
        ValueFieldSchema::String {
            min_len: Some(1),
            max_len: Some(128),
        },
    );
    answer_props.insert(
        "until".to_owned(),
        ValueFieldSchema::Int {
            min: Some(0),
            max: None,
        },
    );
    RequestTypeDef {
        name: ASK_ELEVATION_TYPE.to_owned(),
        version: 1,
        input_schema: ObjectFormSchema::open(),
        answer_schema: ObjectFormSchema::strict(answer_props, vec!["workspace".to_owned(), "until".to_owned()]),
        at_least: Rung::Admin,
        default_rule: RequestRule::First,
        tally: RequestTallyVisibility::Hidden,
        worker_raise: true,
        agents_only: true,
        lifetime_ms: DEFAULT_REQUEST_LIFETIME_MS,
        notice: true,
        validate_answer: None,
        custom_rule: None,
    }
}

fn question_type_def() -> RequestTypeDef {
    let mut in_props = BTreeMap::new();
    in_props.insert(
        "question".to_owned(),
        ValueFieldSchema::String {
            min_len: Some(1),
            max_len: None,
        },
    );
    in_props.insert("choices".to_owned(), ValueFieldSchema::Array);
    let mut ans_props = BTreeMap::new();
    ans_props.insert(
        "text".to_owned(),
        ValueFieldSchema::String {
            min_len: Some(1),
            max_len: None,
        },
    );
    let validator: AnswerValidator = Arc::new(|input, answer| {
        let Some(choices) = input.get("choices").and_then(Value::as_array) else {
            return Ok(());
        };
        let text = answer.get("text").and_then(Value::as_str).unwrap_or("");
        if choices.iter().any(|c| c.as_str() == Some(text)) {
            Ok(())
        } else {
            Err(RequestError::InvalidArgs(
                "Choose one of the offered answers.".to_owned(),
            ))
        }
    });
    RequestTypeDef {
        name: QUESTION_TYPE.to_owned(),
        version: 1,
        input_schema: ObjectFormSchema::strict(in_props, vec!["question".to_owned()]),
        answer_schema: ObjectFormSchema::strict(ans_props, vec!["text".to_owned()]),
        at_least: Rung::Participant,
        default_rule: RequestRule::First,
        tally: RequestTallyVisibility::Hidden,
        worker_raise: true,
        agents_only: false,
        lifetime_ms: DEFAULT_REQUEST_LIFETIME_MS,
        notice: true,
        validate_answer: Some(validator),
        custom_rule: None,
    }
}

fn thing_request_type_def() -> RequestTypeDef {
    let mut in_props = BTreeMap::new();
    in_props.insert(
        "kind".to_owned(),
        ValueFieldSchema::String {
            min_len: Some(1),
            max_len: None,
        },
    );
    in_props.insert(
        "category".to_owned(),
        ValueFieldSchema::OneOf {
            values: vec![Value::String("kind".to_owned()), Value::String("interface".to_owned())],
        },
    );
    in_props.insert("prefill".to_owned(), ValueFieldSchema::Object);
    let mut ans_props = BTreeMap::new();
    ans_props.insert(
        "kind".to_owned(),
        ValueFieldSchema::String {
            min_len: Some(1),
            max_len: None,
        },
    );
    ans_props.insert(
        "name".to_owned(),
        ValueFieldSchema::String {
            min_len: Some(1),
            max_len: None,
        },
    );
    ans_props.insert("input".to_owned(), ValueFieldSchema::Any);
    RequestTypeDef {
        name: THING_REQUEST_TYPE.to_owned(),
        version: 1,
        input_schema: ObjectFormSchema::strict(in_props, vec!["kind".to_owned(), "category".to_owned()]),
        answer_schema: ObjectFormSchema::strict(ans_props, vec!["kind".to_owned(), "name".to_owned()]),
        at_least: Rung::Viewer,
        default_rule: RequestRule::First,
        tally: RequestTallyVisibility::Hidden,
        worker_raise: true,
        agents_only: false,
        lifetime_ms: DEFAULT_REQUEST_LIFETIME_MS,
        notice: true,
        validate_answer: None,
        custom_rule: None,
    }
}

//! Questions and answers: what a caller asks (a closed answer set per question), the System One
//! request spec Jev and d1 share, their answers read back, and the JSON schema the chat rung
//! answers through.
//!
//! System One question types: `choice` (`criteria` as `{label: description}`, answered `{choice,
//! confidence, probabilities}`), `noul` (a yes/no answered `{noul: p}`, the probability of yes)
//! and `score` (`criteria` as a list of described levels, answered `{score: 1..=n, confidence}`).
//! `number` (`range`, `step`, answered `{number, confidence}`) and `multiple` choices (`choices`,
//! else every criterion whose probability is at least 0.5) are sent in the same style but were not
//! measured against either service.

use ultron_json::{JsonMap, JsonValue, json_object};

/// The answer set of one question.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// One label (or, with `multiple`, any subset) of `criteria`, `(label, description)` in order.
    Choice {
        criteria: Vec<(String, String)>,
        multiple: bool,
    },
    YesNo,
    /// A level `1..=levels.len()`, each level described.
    Score {
        levels: Vec<String>,
    },
    /// A number in `min..=max`, on `step` when given.
    Number {
        min: f64,
        max: f64,
        step: Option<f64>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub name: String,
    pub instructions: String,
    pub kind: Kind,
}

/// One answer: `value` is a label (a list of labels for a multiple choice), a bool, a level or a
/// number.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub value: JsonValue,
    /// Per label (`yes`/`no` for a yes/no), when the backend reports them.
    pub probabilities: Option<JsonMap>,
    /// How sure the backend is of `value`, 0..=1; a yes/no's is `max(p, 1 - p)`.
    pub confidence: f64,
}

impl Answer {
    pub fn to_json(&self) -> JsonValue {
        let mut out = JsonMap::new();
        out.insert("value".into(), self.value.clone());
        out.insert("confidence".into(), JsonValue::from(self.confidence));
        if let Some(probabilities) = &self.probabilities {
            out.insert("probabilities".into(), JsonValue::Object(probabilities.clone()));
        }
        JsonValue::Object(out)
    }
}

pub const MAX_QUESTIONS: usize = 16;
const MAX_LABELS: usize = 32;

fn require_text(value: Option<&JsonValue>, what: &str) -> Result<String, String> {
    match value.and_then(JsonValue::as_str) {
        Some(text) if !jsrt::string::trim(text).is_empty() => Ok(text.to_string()),
        _ => Err(format!("{what} must be a nonempty string")),
    }
}

fn require_number(value: Option<&JsonValue>, what: &str) -> Result<f64, String> {
    value
        .and_then(JsonValue::as_f64)
        .filter(|num| num.is_finite())
        .ok_or_else(|| format!("{what} must be a finite number"))
}

fn allowed_fields(kind: &str, at_type: &str) -> Result<&'static [&'static str], String> {
    match kind {
        "choice" => Ok(&["type", "instructions", "criteria", "multiple"]),
        "yesno" | "noul" => Ok(&["type", "instructions"]),
        "score" => Ok(&["type", "instructions", "levels"]),
        "number" => Ok(&["type", "instructions", "range", "step"]),
        other => Err(format!(
            "{at_type} must be choice, yesno, score or number, not {other}"
        )),
    }
}

fn parse_choice_kind(spec: &JsonMap, name: &str) -> Result<Kind, String> {
    let field_path = |key: &str| format!("questions.{name}.{key}");
    let criteria_map = spec
        .get("criteria")
        .and_then(JsonValue::as_object)
        .filter(|entries| (2..=MAX_LABELS).contains(&entries.len()))
        .ok_or_else(|| {
            format!(
                "{} must map 2 to {MAX_LABELS} labels to descriptions",
                field_path("criteria")
            )
        })?;

    let criteria = criteria_map
        .iter()
        .map(|(label, description)| {
            let text = require_text(Some(description), &field_path(&format!("criteria.{label}")))?;
            Ok((label.clone(), text))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let multiple = match spec.get("multiple") {
        None | Some(JsonValue::Null) => false,
        Some(JsonValue::Bool(flag)) => *flag,
        Some(_) => return Err(format!("{} must be true or false", field_path("multiple"))),
    };

    Ok(Kind::Choice { criteria, multiple })
}

fn parse_score_kind(spec: &JsonMap, name: &str) -> Result<Kind, String> {
    let field_path = |key: &str| format!("questions.{name}.{key}");
    let raw_levels = spec
        .get("levels")
        .and_then(JsonValue::as_array)
        .filter(|items| (2..=MAX_LABELS).contains(&items.len()))
        .ok_or_else(|| {
            format!(
                "{} must be a list of 2 to {MAX_LABELS} described levels",
                field_path("levels")
            )
        })?;

    let levels = raw_levels
        .iter()
        .enumerate()
        .map(|(idx, level)| require_text(Some(level), &field_path(&format!("levels[{idx}]"))))
        .collect::<Result<Vec<_>, String>>()?;

    Ok(Kind::Score { levels })
}

fn parse_number_kind(spec: &JsonMap, name: &str) -> Result<Kind, String> {
    let field_path = |key: &str| format!("questions.{name}.{key}");
    let range = spec
        .get("range")
        .and_then(JsonValue::as_array)
        .filter(|items| items.len() == 2)
        .ok_or_else(|| format!("{} must be [min, max]", field_path("range")))?;

    let min = require_number(range.first(), &field_path("range"))?;
    let max = require_number(range.get(1), &field_path("range"))?;
    if min >= max {
        return Err(format!("{} must have min below max", field_path("range")));
    }

    let step = match spec.get("step") {
        None | Some(JsonValue::Null) => None,
        raw_step => {
            let parsed = require_number(raw_step, &field_path("step"))?;
            if parsed <= 0.0 {
                return Err(format!("{} must be a positive number", field_path("step")));
            }
            Some(parsed)
        }
    };

    Ok(Kind::Number { min, max, step })
}

fn parse_question_kind(kind: &str, spec: &JsonMap, name: &str) -> Result<Kind, String> {
    match kind {
        "choice" => parse_choice_kind(spec, name),
        "score" => parse_score_kind(spec, name),
        "number" => parse_number_kind(spec, name),
        _ => Ok(Kind::YesNo),
    }
}

/// One question from its spec: `{"type": "choice"|"yesno"|"score"|"number", "instructions", ...}`
/// (`noul` is read as `yesno`, as System One names it).
fn parse_question(name: &str, spec: &JsonValue) -> Result<Question, String> {
    let field_path = |key: &str| format!("questions.{name}.{key}");
    let spec_map = spec
        .as_object()
        .ok_or_else(|| format!("questions.{name} must be an object"))?;

    let kind_name = require_text(spec_map.get("type"), &field_path("type"))?;
    let allowed = allowed_fields(kind_name.as_str(), &field_path("type"))?;
    jsrt::payload::fields(spec_map, allowed).map_err(|err| format!("questions.{name}: {err}"))?;

    let instructions = require_text(spec_map.get("instructions"), &field_path("instructions"))?;
    let kind = parse_question_kind(kind_name.as_str(), spec_map, name)?;

    Ok(Question {
        name: name.to_string(),
        instructions,
        kind,
    })
}

/// The questions of a request: an object of 1 to 16 named question specs.
pub fn parse_questions(value: &JsonValue) -> Result<Vec<Question>, String> {
    let specs = value
        .as_object()
        .filter(|map| (1..=MAX_QUESTIONS).contains(&map.len()))
        .ok_or_else(|| {
            format!("questions must be an object of 1 to {MAX_QUESTIONS} named questions")
        })?;

    specs
        .iter()
        .map(|(name, spec)| parse_question(name, spec))
        .collect()
}

fn wire_choice_spec(instructions: &str, criteria: &[(String, String)], multiple: bool) -> JsonValue {
    let mut criteria_map = JsonMap::new();
    for (label, description) in criteria {
        criteria_map.insert(label.clone(), JsonValue::from(description.as_str()));
    }

    let mut spec = JsonMap::new();
    spec.insert("type".into(), JsonValue::from("choice"));
    spec.insert("instructions".into(), JsonValue::from(instructions));
    spec.insert("criteria".into(), JsonValue::Object(criteria_map));
    if multiple {
        spec.insert("multiple".into(), JsonValue::Bool(true));
    }
    JsonValue::Object(spec)
}

fn wire_number_spec(instructions: &str, min: f64, max: f64, step: Option<f64>) -> JsonValue {
    let mut spec = JsonMap::new();
    spec.insert("type".into(), JsonValue::from("number"));
    spec.insert("instructions".into(), JsonValue::from(instructions));
    spec.insert(
        "range".into(),
        JsonValue::Array(vec![JsonValue::from(min), JsonValue::from(max)]),
    );
    if let Some(step_val) = step {
        spec.insert("step".into(), JsonValue::from(step_val));
    }
    JsonValue::Object(spec)
}

fn wire_question(question: &Question) -> JsonValue {
    match &question.kind {
        Kind::Choice { criteria, multiple } => {
            wire_choice_spec(&question.instructions, criteria, *multiple)
        }
        Kind::YesNo => json_object! {
            "type" => "noul",
            "instructions" => question.instructions.as_str(),
        },
        Kind::Score { levels } => {
            let items: Vec<JsonValue> = levels
                .iter()
                .map(|level| JsonValue::from(level.as_str()))
                .collect();
            json_object! {
                "type" => "score",
                "instructions" => question.instructions.as_str(),
                "criteria" => JsonValue::Array(items),
            }
        }
        Kind::Number { min, max, step } => wire_number_spec(&question.instructions, *min, *max, *step),
    }
}

/// The System One `questions` object.
pub fn wire_questions(questions: &[Question]) -> JsonValue {
    let mut out = JsonMap::new();
    for question in questions {
        out.insert(question.name.clone(), wire_question(question));
    }
    JsonValue::Object(out)
}

fn unit_probability(value: Option<&JsonValue>) -> Option<f64> {
    value
        .and_then(JsonValue::as_f64)
        .filter(|num| (0.0..=1.0).contains(num))
}

fn read_probabilities(answer: &JsonMap) -> Option<JsonMap> {
    let map = answer.get("probabilities")?.as_object()?;
    map.values()
        .all(|prob| unit_probability(Some(prob)).is_some())
        .then(|| map.clone())
}

fn in_range(num: f64, min: f64, max: f64, step: Option<f64>) -> bool {
    let on_step = step.is_none_or(|step_size| {
        let ratio = (num - min) / step_size;
        (ratio - ratio.round()).abs() < 1e-6
    });
    (min..=max).contains(&num) && on_step
}

fn wire_yesno(answer: &JsonMap) -> Option<Answer> {
    let prob = unit_probability(answer.get("noul"))?;
    let mut map = JsonMap::new();
    map.insert("yes".into(), JsonValue::from(prob));
    map.insert("no".into(), JsonValue::from(1.0 - prob));

    Some(Answer {
        value: JsonValue::Bool(prob >= 0.5),
        probabilities: Some(map),
        confidence: prob.max(1.0 - prob),
    })
}

fn wire_single_choice(
    criteria: &[(String, String)],
    answer: &JsonMap,
    probabilities: Option<JsonMap>,
    reported: Option<f64>,
) -> Option<Answer> {
    let choice = answer.get("choice")?.as_str()?;
    criteria.iter().any(|(label, _)| label == choice).then_some(())?;

    let confidence = reported.or_else(|| unit_probability(probabilities.as_ref()?.get(choice)))?;
    Some(Answer {
        value: JsonValue::from(choice),
        probabilities,
        confidence,
    })
}

fn wire_multi_choice(
    criteria: &[(String, String)],
    answer: &JsonMap,
    probabilities: Option<JsonMap>,
    reported: Option<f64>,
) -> Option<Answer> {
    let prob_of = |label: &str| unit_probability(probabilities.as_ref()?.get(label));
    let picked: Vec<String> = match answer.get("choices").and_then(JsonValue::as_array) {
        Some(list) => list
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect::<Option<_>>()?,
        None => criteria
            .iter()
            .filter(|(label, _)| prob_of(label).is_some_and(|prob| prob >= 0.5))
            .map(|(label, _)| label.clone())
            .collect(),
    };

    picked
        .iter()
        .all(|chosen| criteria.iter().any(|(label, _)| label == chosen))
        .then_some(())?;

    let confidence = reported.or_else(|| {
        criteria
            .iter()
            .map(|(label, _)| prob_of(label).map(|prob| prob.max(1.0 - prob)))
            .try_fold(1.0_f64, |least, prob| prob.map(|val| least.min(val)))
    })?;

    let items = picked.into_iter().map(JsonValue::String).collect();
    Some(Answer {
        value: JsonValue::Array(items),
        probabilities,
        confidence,
    })
}

fn wire_score(
    levels: &[String],
    answer: &JsonMap,
    probabilities: Option<JsonMap>,
    reported: Option<f64>,
) -> Option<Answer> {
    let score = answer.get("score")?.as_f64()?;
    let zero_indexed = answer
        .get("legend")
        .and_then(JsonValue::as_object)
        .is_some_and(|legend| legend.contains_key("0"));

    let level = if zero_indexed {
        let max_zero = levels.len().checked_sub(1)? as f64;
        (score.is_finite() && (0.0..=max_zero).contains(&score)).then_some(())?;
        (score.round() as u64) + 1
    } else {
        (score.fract() == 0.0 && score >= 1.0 && score <= levels.len() as f64).then_some(())?;
        score as u64
    };

    Some(Answer {
        value: JsonValue::from(level),
        probabilities,
        confidence: reported?,
    })
}

fn wire_number(
    min: f64,
    max: f64,
    step: Option<f64>,
    answer: &JsonMap,
    probabilities: Option<JsonMap>,
    reported: Option<f64>,
) -> Option<Answer> {
    let num = answer.get("number").or_else(|| answer.get("value"))?.as_f64()?;
    in_range(num, min, max, step).then_some(())?;

    Some(Answer {
        value: JsonValue::from(num),
        probabilities,
        confidence: reported?,
    })
}

/// One System One answer read back for `question`; `None` when it does not answer what was asked.
fn wire_answer(question: &Question, answer: &JsonValue) -> Option<Answer> {
    let answer_map = answer.as_object()?;
    let probabilities = read_probabilities(answer_map);
    let reported = unit_probability(answer_map.get("confidence"));

    match &question.kind {
        Kind::YesNo => wire_yesno(answer_map),
        Kind::Choice {
            criteria,
            multiple: false,
        } => wire_single_choice(criteria, answer_map, probabilities, reported),
        Kind::Choice {
            criteria,
            multiple: true,
        } => wire_multi_choice(criteria, answer_map, probabilities, reported),
        Kind::Score { levels } => wire_score(levels, answer_map, probabilities, reported),
        Kind::Number { min, max, step } => {
            wire_number(*min, *max, *step, answer_map, probabilities, reported)
        }
    }
}

/// The System One `answers` object read back: one valid answer per question asked, else `Err`
/// naming the first question it does not answer.
pub fn wire_answers(questions: &[Question], answers: &JsonValue) -> Result<Vec<Answer>, String> {
    questions
        .iter()
        .map(|question| {
            answers
                .get(&question.name)
                .and_then(|raw| wire_answer(question, raw))
                .ok_or_else(|| format!("no valid answer to {}", question.name))
        })
        .collect()
}

/// The JSON schema of one question's `value` (the chat rung's closed answer set).
fn value_schema(question: &Question) -> JsonValue {
    let labels = |criteria: &[(String, String)]| {
        JsonValue::Array(
            criteria
                .iter()
                .map(|(label, _)| JsonValue::from(label.as_str()))
                .collect(),
        )
    };

    match &question.kind {
        Kind::Choice {
            criteria,
            multiple: false,
        } => json_object! {
            "type" => "string",
            "enum" => labels(criteria),
        },
        Kind::Choice {
            criteria,
            multiple: true,
        } => json_object! {
            "type" => "array",
            "items" => json_object! {
                "type" => "string",
                "enum" => labels(criteria),
            },
        },
        Kind::YesNo => json_object! { "type" => "boolean" },
        Kind::Score { levels } => json_object! {
            "type" => "integer",
            "minimum" => 1_u64,
            "maximum" => levels.len(),
        },
        Kind::Number { min, max, .. } => json_object! {
            "type" => "number",
            "minimum" => *min,
            "maximum" => *max,
        },
    }
}

/// The parameters of the chat rung's `answer` tool: per question, `{value, confidence}`.
pub fn chat_schema(questions: &[Question]) -> JsonValue {
    let mut properties = JsonMap::new();
    for question in questions {
        let entry = json_object! {
            "type" => "object",
            "properties" => json_object! {
                "value" => value_schema(question),
                "confidence" => json_object! {
                    "type" => "number",
                    "minimum" => 0_u64,
                    "maximum" => 1_u64,
                },
            },
            "required" => vec!["value", "confidence"],
            "additionalProperties" => false,
        };
        properties.insert(question.name.clone(), entry);
    }

    let names: Vec<JsonValue> = questions
        .iter()
        .map(|question| JsonValue::from(question.name.as_str()))
        .collect();

    json_object! {
        "type" => "object",
        "properties" => JsonValue::Object(properties),
        "required" => JsonValue::Array(names),
        "additionalProperties" => false,
    }
}

fn format_question_options(kind: &Kind) -> (&'static str, String) {
    match kind {
        Kind::Choice { criteria, multiple } => {
            let kind_label = if *multiple {
                "choose any number"
            } else {
                "choose one"
            };
            let options = criteria
                .iter()
                .map(|(label, description)| format!("    {label}: {description}"))
                .collect::<Vec<_>>()
                .join("\n");
            (kind_label, options)
        }
        Kind::YesNo => ("true or false", String::new()),
        Kind::Score { levels } => {
            let options = levels
                .iter()
                .enumerate()
                .map(|(idx, description)| format!("    {}: {description}", idx + 1))
                .collect::<Vec<_>>()
                .join("\n");
            ("a level", options)
        }
        Kind::Number { min, max, step } => {
            let step_note = step.map_or(String::new(), |size| format!(" in steps of {size}"));
            ("a number", format!("    from {min} to {max}{step_note}"))
        }
    }
}

/// The questions as the chat rung reads them.
pub fn chat_prompt(state: &str, questions: &[Question]) -> String {
    let mut out = format!("STATE:\n{state}\n\nQUESTIONS:\n");
    for question in questions {
        let (kind_label, options) = format_question_options(&question.kind);
        out.push_str(&format!(
            "- {} ({kind_label}): {}\n",
            question.name, question.instructions
        ));
        if !options.is_empty() {
            out.push_str(&options);
            out.push('\n');
        }
    }
    out
}

fn matches_criterion(item: &JsonValue, criteria: &[(String, String)]) -> bool {
    item.as_str()
        .is_some_and(|chosen| criteria.iter().any(|(label, _)| label == chosen))
}

fn valid_chat_value(kind: &Kind, value: &JsonValue) -> bool {
    match kind {
        Kind::Choice {
            criteria,
            multiple: false,
        } => matches_criterion(value, criteria),
        Kind::Choice {
            criteria,
            multiple: true,
        } => value
            .as_array()
            .is_some_and(|items| items.iter().all(|item| matches_criterion(item, criteria))),
        Kind::YesNo => value.is_boolean(),
        Kind::Score { levels } => value
            .as_u64()
            .is_some_and(|level| level >= 1 && level <= levels.len() as u64),
        Kind::Number { min, max, step } => value
            .as_f64()
            .is_some_and(|num| in_range(num, *min, *max, *step)),
    }
}

fn parse_chat_answer(question: &Question, arguments: &JsonValue) -> Result<Answer, String> {
    let answer = arguments.get(&question.name);
    let confidence = unit_probability(answer.and_then(|obj| obj.get("confidence")));
    let value = answer
        .and_then(|obj| obj.get("value"))
        .cloned()
        .unwrap_or(JsonValue::Null);

    match (valid_chat_value(&question.kind, &value), confidence) {
        (true, Some(conf)) => Ok(Answer {
            value,
            probabilities: None,
            confidence: conf,
        }),
        _ => Err(format!("no valid answer to {}", question.name)),
    }
}

/// The chat rung's `answer` arguments read back: every question answered within its set, with a
/// confidence.
pub fn chat_answers(questions: &[Question], arguments: &JsonValue) -> Result<Vec<Answer>, String> {
    questions
        .iter()
        .map(|question| parse_chat_answer(question, arguments))
        .collect()
}

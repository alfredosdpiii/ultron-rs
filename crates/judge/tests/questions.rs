//! Questions: validation, the System One wire shapes (as judgebench's cases.json sends them),
//! answers read back, and the chat rung's closed answer set.

use crate::fakes::parse_json;
use judge::question::{
    Kind, chat_answers, chat_schema, parse_questions, wire_answers, wire_questions,
};
use std::path::Path;
use ultron_json::{JsonValue, json_object};

#[test]
fn judge_questions_are_validated() {
    for (spec_text, error) in [
        (r#"{}"#, "1 to 16"),
        (
            r#"{"q": {"type": "maybe", "instructions": "x"}}"#,
            "choice, yesno, score or number",
        ),
        (r#"{"q": {"type": "yesno"}}"#, "questions.q.instructions"),
        (
            r#"{"q": {"type": "yesno", "instructions": "x", "criteria": {}}}"#,
            "Unknown payload field: criteria",
        ),
        (
            r#"{"q": {"type": "choice", "instructions": "x", "criteria": {"a": "only one"}}}"#,
            "2 to 32 labels",
        ),
        (
            r#"{"q": {"type": "choice", "instructions": "x", "criteria": {"a": "", "b": "y"}}}"#,
            "criteria.a",
        ),
        (
            r#"{"q": {"type": "score", "instructions": "x", "levels": ["one"]}}"#,
            "2 to 32 described levels",
        ),
        (
            r#"{"q": {"type": "number", "instructions": "x", "range": [5, 1]}}"#,
            "min below max",
        ),
        (
            r#"{"q": {"type": "number", "instructions": "x", "range": [0, 1], "step": 0}}"#,
            "positive number",
        ),
    ] {
        let spec = parse_json(spec_text);
        let got = parse_questions(&spec).unwrap_err();
        assert!(got.contains(error), "{spec}: {got}");
    }

    let parsed =
        parse_questions(&parse_json(r#"{"q": {"type": "noul", "instructions": "x"}}"#)).unwrap();
    assert_eq!(parsed[0].kind, Kind::YesNo);
}

#[test]
fn questions_go_out_in_system_one() {
    let questions = parse_questions(&parse_json(
        r#"{
            "memory": {
                "type": "choice",
                "instructions": "Still true?",
                "criteria": {"supported": "s", "stale": "t"}
            },
            "finding": {"type": "yesno", "instructions": "Shown?"},
            "support": {
                "type": "score",
                "instructions": "How strong?",
                "levels": ["none", "weak", "strong"]
            },
            "lines": {
                "type": "number",
                "instructions": "How many?",
                "range": [0, 100],
                "step": 1
            },
            "tags": {
                "type": "choice",
                "instructions": "Which apply?",
                "criteria": {"a": "x", "b": "y"},
                "multiple": true
            }
        }"#,
    ))
    .unwrap();

    let expected_wire = parse_json(
        r#"{
            "memory": {
                "type": "choice",
                "instructions": "Still true?",
                "criteria": {"supported": "s", "stale": "t"}
            },
            "finding": {"type": "noul", "instructions": "Shown?"},
            "support": {
                "type": "score",
                "instructions": "How strong?",
                "criteria": ["none", "weak", "strong"]
            },
            "lines": {
                "type": "number",
                "instructions": "How many?",
                "range": [0.0, 100.0],
                "step": 1.0
            },
            "tags": {
                "type": "choice",
                "instructions": "Which apply?",
                "criteria": {"a": "x", "b": "y"},
                "multiple": true
            }
        }"#,
    );
    assert_eq!(wire_questions(&questions), expected_wire);

    let answers = wire_answers(
        &questions,
        &parse_json(
            r#"{
                "memory": {
                    "choice": "stale",
                    "confidence": 0.44,
                    "probabilities": {"supported": 0.3, "stale": 0.44}
                },
                "finding": {"noul": 0.2},
                "support": {"score": 3, "confidence": 0.7},
                "lines": {"number": 42, "confidence": 0.6},
                "tags": {"probabilities": {"a": 0.9, "b": 0.3}}
            }"#,
        ),
    )
    .unwrap();

    let values: Vec<_> = answers.iter().map(|answer| answer.value.clone()).collect();
    assert_eq!(
        values,
        [
            JsonValue::from("stale"),
            JsonValue::Bool(false),
            JsonValue::from(3_u64),
            JsonValue::from(42.0_f64),
            JsonValue::Array(vec![JsonValue::from("a")]),
        ]
    );

    let confidence: Vec<f64> = answers.iter().map(|answer| answer.confidence).collect();
    assert_eq!(confidence, [0.44, 0.8, 0.7, 0.6, 0.7]);
    assert_eq!(
        answers[1].to_json().get("probabilities"),
        Some(&parse_json(r#"{"yes": 0.2, "no": 0.8}"#))
    );
}

#[test]
fn answers_outside_set_are_refused() {
    let questions = parse_questions(&parse_json(
        r#"{
            "q": {"type": "choice", "instructions": "x", "criteria": {"a": "x", "b": "y"}},
            "n": {"type": "number", "instructions": "x", "range": [0, 10], "step": 2}
        }"#,
    ))
    .unwrap();

    for raw in [
        r#"{"q": {"choice": "c", "confidence": 0.9}, "n": {"number": 4, "confidence": 1}}"#,
        r#"{"q": {"choice": "a"}, "n": {"number": 4, "confidence": 1}}"#,
        r#"{"q": {"choice": "a", "confidence": 0.9}, "n": {"number": 3, "confidence": 1}}"#,
        r#"{"q": {"choice": "a", "confidence": 0.9}, "n": {"number": 12, "confidence": 1}}"#,
        r#"{"q": {"choice": "a", "confidence": 0.9}}"#,
    ] {
        let answers = parse_json(raw);
        assert!(wire_answers(&questions, &answers).is_err(), "{answers}");
    }

    assert!(
        wire_answers(
            &questions,
            &parse_json(
                r#"{"q": {"choice": "a", "probabilities": {"a": 0.9}}, "n": {"value": 4, "confidence": 1}}"#
            )
        )
        .is_ok()
    );
}

fn score_payload(score: JsonValue, confidence: Option<f64>, legend: &JsonValue) -> JsonValue {
    let mut entry = ultron_json::JsonMap::new();
    entry.insert("score".into(), score);
    if let Some(conf) = confidence {
        entry.insert("confidence".into(), JsonValue::from(conf));
    }
    entry.insert("legend".into(), legend.clone());
    json_object! { "support" => JsonValue::Object(entry) }
}

#[test]
fn wire_score_zero_and_one_indexed() {
    let questions = parse_questions(&parse_json(
        r#"{
            "support": {
                "type": "score",
                "instructions": "How strong?",
                "levels": ["none", "weak", "strong"]
            }
        }"#,
    ))
    .unwrap();
    let legend = parse_json(r#"{"0": "none", "1": "weak", "2": "strong"}"#);
    let probs = parse_json(r#"{"0": 0.42, "1": 0.56, "2": 0.02}"#);

    for (raw_score, expected_level) in [(0.6029, 2_u64), (1.86, 3), (0.0, 1), (2.0, 3)] {
        let payload = json_object! {
            "support" => json_object! {
                "score" => raw_score,
                "confidence" => 0.81_f64,
                "legend" => legend.clone(),
                "probabilities" => probs.clone(),
            },
        };
        let answers = wire_answers(&questions, &payload).unwrap();
        assert_eq!(
            answers[0].value,
            JsonValue::from(expected_level),
            "raw_score={raw_score}"
        );
        assert!((answers[0].confidence - 0.81).abs() < 1e-9);
        assert_eq!(answers[0].to_json().get("probabilities"), Some(&probs));
    }

    let legacy = wire_answers(
        &questions,
        &parse_json(r#"{"support": {"score": 2, "confidence": 0.7}}"#),
    )
    .unwrap();
    assert_eq!(legacy[0].value, JsonValue::from(2_u64));

    let invalid = [
        score_payload(JsonValue::from(-0.1_f64), Some(0.8), &legend),
        score_payload(JsonValue::from(3.0_f64), Some(0.8), &legend),
        score_payload(JsonValue::from(0.6029_f64), None, &legend),
        score_payload(JsonValue::from("NaN"), Some(0.8), &legend),
        score_payload(JsonValue::Null, Some(0.8), &legend),
        parse_json(r#"{"support": {"score": 0.6029, "confidence": 0.8}}"#),
        parse_json(r#"{"support": {"score": 0, "confidence": 0.8}}"#),
        parse_json(r#"{"support": {"score": 4, "confidence": 0.8}}"#),
    ];
    for bad in invalid {
        assert!(wire_answers(&questions, &bad).is_err(), "{bad}");
    }
}

#[test]
fn chat_rung_answers_closed_schema() {
    let questions = parse_questions(&parse_json(
        r#"{
            "q": {"type": "choice", "instructions": "x", "criteria": {"reads": "r", "writes": "w"}},
            "ok": {"type": "yesno", "instructions": "y"},
            "s": {"type": "score", "instructions": "z", "levels": ["low", "high"]}
        }"#,
    ))
    .unwrap();

    let schema = chat_schema(&questions);
    assert_eq!(schema.get("required"), Some(&parse_json(r#"["q", "ok", "s"]"#)));
    assert_eq!(schema.get("additionalProperties"), Some(&JsonValue::Bool(false)));
    assert_eq!(
        schema
            .get("properties")
            .and_then(|obj| obj.get("q"))
            .and_then(|obj| obj.get("properties"))
            .and_then(|obj| obj.get("value")),
        Some(&parse_json(r#"{"type": "string", "enum": ["reads", "writes"]}"#))
    );
    assert_eq!(
        schema
            .get("properties")
            .and_then(|obj| obj.get("s"))
            .and_then(|obj| obj.get("properties"))
            .and_then(|obj| obj.get("value")),
        Some(&parse_json(r#"{"type": "integer", "minimum": 1, "maximum": 2}"#))
    );

    let good = parse_json(
        r#"{"q": {"value": "reads", "confidence": 0.9}, "ok": {"value": true, "confidence": 1},
            "s": {"value": 2, "confidence": 0.5}}"#,
    );
    assert_eq!(
        chat_answers(&questions, &good).unwrap()[2].value,
        JsonValue::from(2_u64)
    );

    let bad_answers = [
        concat!(
            r#"{"q": {"value": "mentions", "confidence": 0.9}, "#,
            r#""ok": {"value": true, "confidence": 1}, "s": {"value": 2, "confidence": 0.5}}"#,
        ),
        concat!(
            r#"{"q": {"value": "reads"}, "#,
            r#""ok": {"value": true, "confidence": 1}, "s": {"value": 2, "confidence": 0.5}}"#,
        ),
        concat!(
            r#"{"q": {"value": "reads", "confidence": 0.9}, "#,
            r#""ok": {"value": "yes", "confidence": 1}, "s": {"value": 2, "confidence": 0.5}}"#,
        ),
        concat!(
            r#"{"q": {"value": "reads", "confidence": 0.9}, "#,
            r#""ok": {"value": true, "confidence": 1}, "s": {"value": 3, "confidence": 0.5}}"#,
        ),
    ];
    for raw in bad_answers {
        let bad = parse_json(raw);
        assert!(chat_answers(&questions, &bad).is_err(), "{bad}");
    }
}

/// The REPL client batches as many questions as `judge.decide` takes: its `MAX_QUESTIONS` is the
/// seat's.
#[test]
fn python_client_matches_question_limit() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let local = manifest_dir.join("../../packages/coding-agent/src/ultron/rlm/judge_api.py");
    let path = if local.exists() {
        local
    } else {
        manifest_dir.join("../../../repo/packages/coding-agent/src/ultron/rlm/judge_api.py")
    };
    let client = std::fs::read_to_string(path).unwrap();
    let line = format!("\nMAX_QUESTIONS = {}\n", judge::question::MAX_QUESTIONS);
    assert!(client.contains(&line), "judge_api.py lacks {line:?}");
}

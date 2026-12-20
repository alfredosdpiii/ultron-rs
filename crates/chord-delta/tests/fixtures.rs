//! Replays fixtures generated from the pinned upstream Chord source.

use chord_delta::{
    Decoder, DeltaError, Encoder, Op, Seg, apply, apply_immutable, apply_immutable_batches,
    validate_wire_op,
};
use ultron_json::{JsonMap, JsonValue};

fn fixture() -> JsonValue {
    ultron_json::parse(include_str!("../fixtures/delta.json")).expect("fixture parses")
}

fn error_json(error: &DeltaError) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("name".to_string(), JsonValue::from(error.name()));
    map.insert("message".to_string(), JsonValue::from(error.to_string()));
    JsonValue::Object(map)
}

fn outcome(result: Result<JsonValue, DeltaError>) -> JsonValue {
    let mut map = JsonMap::new();
    match result {
        Ok(value) => {
            map.insert("ok".to_string(), value);
        }
        Err(error) => {
            map.insert("error".to_string(), error_json(&error));
        }
    }
    JsonValue::Object(map)
}

fn parse_ops(ops: &JsonValue) -> Result<Vec<Op>, DeltaError> {
    ops.as_array()
        .expect("ops array")
        .iter()
        .map(Op::from_json)
        .collect()
}

fn replay_stream(stream: &JsonValue) {
    let seed = stream.get("seed").unwrap();
    let base = stream.get("base").unwrap().clone();
    let (mut encoder, mut decoder) = (Encoder::default(), Decoder::default());
    let (mut mutable, mut immutable) = (base.clone(), base.clone());
    let mut all = Vec::new();
    let batches = stream.get("batches").unwrap().as_array().unwrap();

    for (step, batch) in batches.iter().enumerate() {
        let label = format!("seed {seed} batch {step}");
        let ops = parse_ops(batch.get("ops").unwrap()).unwrap_or_else(|e| panic!("{label}: {e}"));
        let wire = batch.get("wire").unwrap().as_array().unwrap();
        assert_eq!(encoder.encode(&ops), *wire, "{label}: encode");
        assert_eq!(
            decoder.decode(wire).unwrap_or_else(|e| panic!("{label}: {e}")),
            ops,
            "{label}: decode"
        );

        let before = immutable.clone();
        let next = apply_immutable(&immutable, &ops).unwrap_or_else(|e| panic!("{label}: {e}"));
        assert_eq!(immutable, before, "{label}: input unchanged");
        immutable = next;
        mutable = apply(mutable, ops.clone()).unwrap_or_else(|e| panic!("{label}: {e}"));
        let expected = batch.get("value").unwrap().to_string();
        assert_eq!(mutable.to_string(), expected, "{label}: apply");
        assert_eq!(immutable.to_string(), expected, "{label}: apply_immutable");
        all.push(ops);
    }

    let last = batches.last().unwrap().get("value").unwrap();
    let replayed = apply_immutable_batches(&base, all.iter().map(Vec::as_slice)).unwrap();
    assert_eq!(&replayed, last, "seed {seed}: apply_immutable_batches");
}

#[test]
fn replays_tracker_streams() {
    let data = fixture();
    for stream in data.get("streams").unwrap().as_array().unwrap() {
        replay_stream(stream);
    }
}

#[test]
fn matches_apply_fixtures() {
    let data = fixture();
    let cases = data.get("apply").unwrap().as_array().unwrap();
    for (index, case) in cases.iter().enumerate() {
        let (mutable, immutable) = match parse_ops(case.get("ops").unwrap()) {
            Err(error) => (outcome(Err(error.clone())), outcome(Err(error))),
            Ok(ops) => {
                let target = case.get("target").unwrap().clone();
                let imm = outcome(apply_immutable(&target, &ops));
                assert_eq!(&target, case.get("target").unwrap(), "case {index}: mutated");
                (outcome(apply(target, ops)), imm)
            }
        };
        assert_eq!(&mutable, case.get("apply").unwrap(), "case {index} apply");
        assert_eq!(
            &immutable,
            case.get("applyImmutable").unwrap(),
            "case {index} applyImmutable"
        );
    }
}

#[test]
fn validates_ops_fixture() {
    let data = fixture();
    for case in data.get("validate").unwrap().as_array().unwrap() {
        let res = outcome(Op::from_json(case.get("op").unwrap()).map(|_| JsonValue::Bool(true)));
        assert_eq!(&res, case.get("result").unwrap(), "op {}", case.get("op").unwrap());
    }
}

#[test]
fn validates_wire_fixture() {
    let data = fixture();
    for case in data.get("validateWire").unwrap().as_array().unwrap() {
        let res = outcome(validate_wire_op(case.get("op").unwrap()).map(|_| JsonValue::Bool(true)));
        assert_eq!(&res, case.get("result").unwrap(), "wire {}", case.get("op").unwrap());
    }
}

#[test]
fn decodes_wire_streams() {
    let data = fixture();
    for case in data.get("decode").unwrap().as_array().unwrap() {
        let mut decoder = Decoder::default();
        let batches = case.get("batches").unwrap().as_array().unwrap();
        let results = case.get("results").unwrap().as_array().unwrap();
        for (batch, expected) in batches.iter().zip(results) {
            let decoded = decoder
                .decode(batch.as_array().unwrap())
                .map(|ops| JsonValue::Array(ops.iter().map(Op::to_json).collect()));
            assert_eq!(&outcome(decoded), expected, "batch {batch}");
        }
    }
}

#[test]
fn rejects_split_surrogate() {
    let target = ultron_json::parse(r#"{"s":"😀b"}"#).unwrap();
    let ops = vec![Op::Trim(vec![Seg::Key("s".to_string())], 1)];
    let error = apply(target, ops).unwrap_err();
    assert_eq!(error.to_string(), r#"trim splits a surrogate pair: ["s"]"#);
}

#[test]
fn formats_js_errors() {
    let msg = |raw: &str| {
        Op::from_json(&ultron_json::parse(raw).unwrap())
            .err()
            .map(|e| e.to_string())
    };
    assert_eq!(msg("[1.0, 0]").as_deref(), Some("unknown op verb: 1"));
    assert_eq!(
        msg("[[1.0, null, 2.5], 0]").as_deref(),
        Some("unknown op verb: 1,,2.5")
    );
    let tiny = ultron_json::parse("[1e-6]").unwrap();
    assert_eq!(
        validate_wire_op(&tiny).map_err(|e| e.to_string()),
        Err("unknown op verb: 0.000001".to_string())
    );
}

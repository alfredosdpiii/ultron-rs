//! CBOR values as JSON, matching JavaScript `JSON.stringify` of decoded values.

use protocol::Value;
use protocol::json::{to_cbor, to_json};
use ultron_json::parse;

#[test]
fn floats_become_js_json_numbers() {
    assert_eq!(to_json(&Value::Float(9e15)).to_string(), "9000000000000000");
    assert_eq!(to_json(&Value::Float(-0.0)).to_string(), "0");
    assert_eq!(to_json(&Value::Float(1.5)).to_string(), "1.5");
    assert_eq!(to_json(&Value::Float(f64::NAN)).to_string(), "null");
}

#[test]
fn byte_strings_become_null() {
    let call = Value::Map(vec![
        ("serviceId".into(), Value::Text("s".into())),
        (
            "args".into(),
            Value::Array(vec![Value::Bytes(vec![1, 2]), Value::Int(3)]),
        ),
    ]);
    let expected = parse(r#"{"serviceId":"s","args":[null,3]}"#).unwrap();
    assert_eq!(to_json(&call), expected);
}

#[test]
fn protocol_json_round_trips_payloads() {
    let payload =
        parse(r#"{"a":[1,-2,1.5,"x",null,true],"b":{"c":9007199254740993}}"#).unwrap();
    assert_eq!(to_json(&to_cbor(&payload)), payload);
}

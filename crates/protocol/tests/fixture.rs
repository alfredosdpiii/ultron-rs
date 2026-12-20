//! Replays `fixtures/protocol.json` and requires identical bytes, values and error messages.

use protocol::{
    CborOptions, ClientMessageDecoder, DEFAULT_MAX_FRAME_LENGTH, FrameDecoder,
    ServerMessageDecoder, Value,
};
use protocol::{
    decode_cbor, encode_cbor, encode_client_message, encode_frame, encode_server_message,
    parse_client_message, parse_server_message,
};
use ultron_json::{JsonNumber, JsonValue as Json, parse};

fn fixture() -> Json {
    parse(include_str!("../fixtures/protocol.json")).expect("fixture parses")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|idx| u8::from_str_radix(&text[idx..idx + 2], 16).expect("hex"))
        .collect()
}

fn from_spec(spec: &Json) -> Value {
    match spec {
        Json::Null => Value::Null,
        Json::Bool(flag) => Value::Bool(*flag),
        Json::Number(number) => match number.as_i64() {
            Some(integer) => Value::Int(integer),
            None => Value::Float(number.as_f64().expect("number")),
        },
        Json::String(text) => Value::text(text.as_str()),
        Json::Array(items) => Value::Array(items.iter().map(from_spec).collect()),
        Json::Object(map) => from_spec_object(map),
    }
}

fn from_spec_object(map: &ultron_json::JsonMap) -> Value {
    if let Some(Json::String(hex_str)) = map.get("$bytes") {
        return Value::Bytes(unhex(hex_str));
    }
    if let Some(Json::String(num_str)) = map.get("$num") {
        let float = match num_str.as_str() {
            "-0" => -0.0,
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            other => panic!("unknown $num {other}"),
        };
        return Value::Float(float);
    }
    Value::Map(
        map.iter()
            .map(|(key, val)| (key.clone(), from_spec(val)))
            .collect(),
    )
}

fn options(spec: Option<&Json>) -> CborOptions {
    let Some(spec) = spec.filter(|val| !val.is_null()) else {
        return CborOptions::default();
    };
    let field = |key: &str| spec.get(key).and_then(Json::as_u64).expect("limit") as usize;
    CborOptions {
        max_byte_length: field("max_byte_length"),
        max_container_length: field("max_container_length"),
        max_depth: field("max_depth"),
    }
}

fn max(spec: Option<&Json>) -> usize {
    spec.and_then(Json::as_u64)
        .map_or(DEFAULT_MAX_FRAME_LENGTH, |limit| limit as usize)
}

fn expected(case: &Json) -> Result<&Json, &str> {
    match case.get("error") {
        Some(error) => Err(error.as_str().expect("error text")),
        None => Ok(case.get("ok").unwrap_or(&Json::Null)),
    }
}

fn is_f64_json(value: &Json) -> bool {
    value.as_number().is_some_and(JsonNumber::is_f64)
}

#[test]
fn cbor_encoding_matches_fixture() {
    let fixture = fixture();
    let cases = fixture.get("cborEncode").and_then(Json::as_array).expect("cases");
    assert!(cases.len() > 60);
    for case in cases {
        let value = from_spec(case.get("value").unwrap_or(&Json::Null));
        let opts = options(case.get("options"));
        let actual = encode_cbor(&value, &opts)
            .map(|bytes| Json::String(hex(&bytes)))
            .map_err(|err| format!("CborError: {err}"));
        match expected(case) {
            Ok(ok) => assert_eq!(actual.as_ref(), Ok(ok), "{case}"),
            Err(error) => assert_eq!(actual.as_ref().map_err(String::as_str), Err(error), "{case}"),
        }
    }
}

#[test]
fn cbor_decoding_matches_fixture() {
    let fixture = fixture();
    let cases = fixture.get("cborDecode").and_then(Json::as_array).expect("cases");
    assert!(cases.len() > 90);
    for case in cases {
        let raw = unhex(case.get("hex").and_then(Json::as_str).expect("hex"));
        let actual = decode_cbor(&raw, &options(case.get("options")));
        match expected(case) {
            Ok(ok) => {
                let value = actual.unwrap_or_else(|err| panic!("{case}: {err}"));
                assert_eq!(value, from_spec(ok), "{case}");
                assert_eq!(
                    matches!(value, Value::Float(_)),
                    is_f64_json(ok) || ok.get("$num").is_some(),
                    "{case}"
                );
            }
            Err(error) => assert_eq!(
                actual.map_err(|err| format!("CborError: {err}")),
                Err(error.to_owned()),
                "{case}"
            ),
        }
    }
}

fn run_frame_script(script: &Json) {
    let results = script.get("results").and_then(Json::as_array).expect("results");
    let first_op = results[0].get("op").and_then(Json::as_str).unwrap_or("");
    if first_op == "encode:aabbcc" {
        let frame = encode_frame(&unhex("aabbcc")).expect("frame");
        let got = Json::Array(vec![Json::String(hex(&frame))]);
        assert_eq!(&got, results[0].get("ok").expect("ok"));
        return;
    }
    if first_op == "new" {
        let error = FrameDecoder::new(max(script.get("max"))).expect_err("rejected limit");
        let want = results[0].get("error").and_then(Json::as_str).expect("error");
        assert_eq!(format!("RangeError: {error}"), want);
        return;
    }
    let mut decoder = FrameDecoder::new(max(script.get("max"))).expect("decoder");
    for result in results {
        let op = result.get("op").and_then(Json::as_str).expect("op");
        let actual = if op == "end" {
            decoder.end().map(|()| Json::Null)
        } else {
            decoder.push(&unhex(op)).map(|frames| {
                let encoded = frames.iter().map(|frame| Json::String(hex(frame))).collect();
                Json::Array(encoded)
            })
        }
        .map_err(|err| format!("FrameError: {err}"));
        match expected(result) {
            Ok(ok) => assert_eq!(actual.as_ref(), Ok(ok), "{script}"),
            Err(error) => assert_eq!(actual.as_ref().map_err(String::as_str), Err(error), "{script}"),
        }
    }
}

#[test]
fn frame_decoder_matches_fixture() {
    let fixture = fixture();
    for script in fixture.get("frames").and_then(Json::as_array).expect("scripts") {
        run_frame_script(script);
    }
}

#[test]
fn message_encoding_matches_fixture() {
    let fixture = fixture();
    let cases = fixture.get("messages").and_then(Json::as_array).expect("cases");
    assert!(cases.len() > 60);
    for case in cases {
        let value = from_spec(case.get("value").unwrap_or(&Json::Null));
        let limit = max(case.get("max"));
        let is_client = case.get("side").and_then(Json::as_str) == Some("client");
        let actual = if is_client {
            parse_client_message(&value).and_then(|msg| encode_client_message(&msg, limit))
        } else {
            parse_server_message(&value).and_then(|msg| encode_server_message(&msg, limit))
        }
        .map(|bytes| Json::String(hex(&bytes)))
        .map_err(|err| format!("ProtocolValidationError: {err}"));
        match expected(case) {
            Ok(ok) => assert_eq!(actual.as_ref(), Ok(ok), "{case}"),
            Err(error) => assert_eq!(actual.as_ref().map_err(String::as_str), Err(error), "{case}"),
        }
    }
}

fn step_decoder(
    is_client: bool,
    op: &str,
    client: &mut ClientMessageDecoder,
    server: &mut ServerMessageDecoder,
) -> Result<Vec<Value>, protocol::ProtocolValidationError> {
    if is_client {
        if op == "end" {
            return client.end().map(|()| Vec::new());
        }
        return client
            .push(&unhex(op))
            .map(|msgs| msgs.iter().map(protocol::ClientMessage::to_value).collect());
    }
    if op == "end" {
        return server.end().map(|()| Vec::new());
    }
    server
        .push(&unhex(op))
        .map(|msgs| msgs.iter().map(protocol::ServerMessage::to_value).collect())
}

fn check_decoder_step(
    actual: Result<Vec<Value>, protocol::ProtocolValidationError>,
    result: &Json,
    script: &Json,
) {
    match expected(result) {
        Ok(Json::Null) => assert_eq!(actual, Ok(Vec::new()), "{script}"),
        Ok(ok) => {
            let items = ok.as_array().expect("messages");
            let want: Vec<Value> = items.iter().map(from_spec).collect();
            assert_eq!(actual, Ok(want), "{script}");
        }
        Err(error) => {
            let got = actual.map_err(|err| format!("ProtocolValidationError: {err}"));
            assert_eq!(got, Err(error.to_owned()));
        }
    }
}

fn run_decoder_script(script: &Json) {
    let limit = max(script.get("max"));
    let is_client = script.get("side").and_then(Json::as_str) == Some("client");
    let mut client = ClientMessageDecoder::new(limit).expect("decoder");
    let mut server = ServerMessageDecoder::new(limit).expect("decoder");

    for result in script.get("results").and_then(Json::as_array).expect("results") {
        let op = result.get("op").and_then(Json::as_str).expect("op");
        let actual = step_decoder(is_client, op, &mut client, &mut server);
        check_decoder_step(actual, result, script);
    }
}

#[test]
fn message_decoder_matches_fixture() {
    let fixture = fixture();
    for script in fixture.get("decoders").and_then(Json::as_array).expect("scripts") {
        run_decoder_script(script);
    }
}

//! RFC 6455 framing tests using RFC 6455 literal vectors and protocol validation cases.

use websocket::{
    ClientHandshake, Message, MessageDecoder, accept_key, encode_frame, encode_message,
};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn accept_key_rfc_vector() {
    assert_eq!(
        accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
}

#[test]
fn encodes_rfc_frames() {
    assert_eq!(
        hex(&encode_message(&Message::Text("Hello".into()), None)),
        "810548656c6c6f"
    );
    assert_eq!(
        hex(&encode_message(
            &Message::Text("Hello".into()),
            Some([0x37, 0xfa, 0x21, 0x3d]),
        )),
        "818537fa213d7f9f4d5158"
    );
    assert_eq!(
        hex(&encode_message(&Message::Ping(b"Hello".to_vec()), None)),
        "890548656c6c6f"
    );

    assert_eq!(&encode_frame(0x2, &[0; 256], None)[..4], &[0x82, 0x7e, 0x01, 0x00]);
    assert_eq!(
        &encode_frame(0x2, &[0; 65536], None)[..10],
        &[0x82, 0x7f, 0, 0, 0, 0, 0, 1, 0, 0]
    );
    assert_eq!(
        hex(&encode_message(&Message::Close(Some(1000), "bye".into()), None)),
        "880503e8627965"
    );
    assert_eq!(
        hex(&encode_message(&Message::Close(None, String::new()), None)),
        "8800"
    );
}

#[test]
fn decodes_fragmented_frames() {
    let mut client = MessageDecoder::client(1 << 20);
    let wire = [
        0x01, 0x03, 0x48, 0x65, 0x6c, 0x89, 0x00, 0x80, 0x02, 0x6c, 0x6f, 0x88, 0x02, 0x03, 0xe8,
    ];
    assert_eq!(client.push(&wire[..4]).unwrap(), vec![]);
    assert_eq!(
        client.push(&wire[4..]).unwrap(),
        vec![
            Message::Ping(vec![]),
            Message::Text("Hello".into()),
            Message::Close(Some(1000), String::new()),
        ]
    );

    let mut server = MessageDecoder::server(1 << 20);
    let masked = encode_message(&Message::Binary(vec![1, 2, 3]), Some([9, 8, 7, 6]));
    assert_eq!(server.push(&masked).unwrap(), vec![Message::Binary(vec![1, 2, 3])]);
}

#[test]
fn rejects_protocol_errors() {
    let push = |mut decoder: MessageDecoder, bytes: &[u8]| decoder.push(bytes).unwrap_err();

    let masked_text = encode_message(&Message::Text("x".into()), Some([1, 2, 3, 4]));
    let plain_text = encode_message(&Message::Text("x".into()), None);
    assert!(push(MessageDecoder::client(64), &masked_text).contains("mask"));
    assert!(push(MessageDecoder::server(64), &plain_text).contains("mask"));

    assert_eq!(
        push(MessageDecoder::client(64), &[0xc1, 0x00]),
        "Reserved bits must be clear"
    );
    assert_eq!(push(MessageDecoder::client(64), &[0x83, 0x00]), "Unknown opcode 3");
    assert_eq!(
        push(MessageDecoder::client(64), &[0x80, 0x00]),
        "Unexpected continuation frame"
    );
    assert_eq!(
        push(MessageDecoder::client(64), &[0x01, 0x00, 0x81, 0x00]),
        "Expected a continuation frame"
    );
    assert_eq!(push(MessageDecoder::client(64), &[0x09, 0x00]), "Invalid control frame");
    assert_eq!(
        push(MessageDecoder::client(4), &[0x82, 0x05, 1, 2, 3, 4, 5]),
        "Message too large"
    );
    assert_eq!(
        push(MessageDecoder::client(64), &[0x88, 0x01, 0x03]),
        "Invalid close payload"
    );
}

fn check_handshake_protocol(protocol: Option<&str>) {
    let handshake = ClientHandshake::new(protocol);
    let headers = handshake.request_headers();
    let key = headers
        .iter()
        .find(|(name, _)| *name == "sec-websocket-key")
        .unwrap()
        .1
        .clone();
    let sent_proto = headers
        .iter()
        .find(|(name, _)| *name == "sec-websocket-protocol")
        .map(|(_, val)| val.as_str());
    assert_eq!(sent_proto, protocol);

    let respond = |status: u16, extra: &[(&str, &str)]| {
        let mut answer = vec![("sec-websocket-accept".to_string(), accept_key(&key))];
        if let Some(proto) = protocol {
            answer.push(("sec-websocket-protocol".to_string(), proto.to_string()));
        }
        for (name, value) in extra {
            answer.retain(|(existing, _)| existing != name);
            answer.push((name.to_string(), value.to_string()));
        }
        handshake.accepted(status, &|name| {
            answer
                .iter()
                .find(|(existing, _)| existing == name)
                .map(|(_, val)| val.clone())
                .filter(|val| !val.is_empty())
        })
    };

    assert!(respond(101, &[]));
    assert!(!respond(200, &[]));
    assert!(!respond(101, &[("sec-websocket-accept", "wrong")]));
    assert!(!respond(101, &[("sec-websocket-extensions", "permessage-deflate")]));
    let wrong_proto = if protocol.is_some() { "" } else { "relay.v1" };
    assert!(!respond(101, &[("sec-websocket-protocol", wrong_proto)]));
}

#[test]
fn validates_client_handshake() {
    check_handshake_protocol(None);
    check_handshake_protocol(Some("relay.v1"));
}

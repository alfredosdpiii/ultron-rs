use roam_core::{
    CHORD_PROTOCOL_VERSION, ConversationId, DURABLE_FORMAT_VERSION, DocumentId, EnvelopeIds, FieldState, ForwardId,
    FrameLimits, IdError, InviteId, KindId, MAX_ID_LEN, MAX_PLUGIN_ID_LEN, MAX_SAFE_JS_INT, MachineId, NullableField,
    PiName, PluginId, PrincipalId, ROAM_API_VERSION, RawWireEnvelope, Revision, SecretId, Sequence, SessionId,
    SubmissionId, TaskId, TerminalId, ThingId, TokenId, WidgetId, WireTag, WireValidationError, WorkspaceId,
    decode_base64_strict, validate_before_dispatch, validate_raw_frame,
};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::PathBuf;
use std::str::FromStr;

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("testdata/wire")
        .join(name);
    fs::read(&path).unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()))
}

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

fn gen_kebab_segment(rng: &mut XorShift64) -> String {
    let len = 2 + rng.next_usize(10);
    let mut out = String::with_capacity(len);
    out.push((b'a' + (rng.next_usize(26) as u8)) as char);
    let mut prev_dash = false;
    for i in 1..len {
        let roll = rng.next_usize(38);
        if roll == 36 && !prev_dash && i + 1 < len {
            out.push('-');
            prev_dash = true;
        } else if roll < 26 {
            out.push((b'a' + (roll as u8)) as char);
            prev_dash = false;
        } else {
            out.push((b'0' + ((roll % 10) as u8)) as char);
            prev_dash = false;
        }
    }
    if matches!(out.as_str(), "pi" | "mcp" | "constructor" | "prototype") {
        out.push('x');
    }
    out
}

fn gen_opaque_id(rng: &mut XorShift64) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-";
    let len = 4 + rng.next_usize(24);
    let mut out = String::with_capacity(len);
    out.push((b'a' + (rng.next_usize(26) as u8)) as char);
    for _ in 1..len {
        out.push(ALPHABET[rng.next_usize(ALPHABET.len())] as char);
    }
    out
}

#[test]
fn branded_id_valid_roundtrips() {
    assert_eq!(
        PiName::from_str("pi.markdown-documents").unwrap().as_str(),
        "pi.markdown-documents"
    );
    assert_eq!(PluginId::from_str("acme.polls-v2").unwrap().as_str(), "acme.polls-v2");
    assert_eq!(
        KindId::from_str("pi.environments.this-device").unwrap().as_str(),
        "pi.environments.this-device"
    );
    assert_eq!(PrincipalId::from_str("server").unwrap().as_str(), "server");
    assert_eq!(
        PrincipalId::from_str("person:0196f8d2-7a4b-7000-8000-000000000002")
            .unwrap()
            .as_str(),
        "person:0196f8d2-7a4b-7000-8000-000000000002"
    );
    assert_eq!(
        PrincipalId::from_str("worker:sess-01").unwrap().as_str(),
        "worker:sess-01"
    );
    assert_eq!(
        WorkspaceId::try_from("ws_01.alpha".to_owned()).unwrap().as_ref(),
        "ws_01.alpha"
    );

    let rev = Revision::new(42).unwrap();
    let seq = Sequence::new(MAX_SAFE_JS_INT).unwrap();
    assert_eq!(rev.next().unwrap().value(), 43);
    assert!(seq.next().is_err());

    let all_ids_json = json!({
        "pi_name": "pi.markdown-documents",
        "workspace_id": "ws_01.alpha",
        "thing_id": "thing-1",
        "kind_id": "pi.environments.this-device",
        "plugin_id": "acme.polls-v2",
        "principal_id": "worker:sess-01",
        "session_id": "sess-1",
        "conversation_id": "1",
        "document_id": "doc-9",
        "task_id": "task-9",
        "submission_id": "sub-9",
        "machine_id": "mac-1",
        "terminal_id": "term-1",
        "forward_id": "fwd-1",
        "secret_id": "sec-1",
        "widget_id": "pi.html-widgets.card-1",
        "invite_id": "inv-1",
        "token_id": "tok-1",
        "revision": 42,
        "sequence": MAX_SAFE_JS_INT
    });
    let ids: EnvelopeIds = serde_json::from_value(all_ids_json.clone()).unwrap();
    let roundtripped: Value = serde_json::to_value(&ids).unwrap();
    assert_eq!(roundtripped, all_ids_json);
    assert_eq!(ids.thing_id, Some(ThingId::from_str("thing-1").unwrap()));
    assert_eq!(ids.session_id, Some(SessionId::from_str("sess-1").unwrap()));
    assert_eq!(ids.conversation_id, Some(ConversationId::from_str("1").unwrap()));
    assert_eq!(ids.document_id, Some(DocumentId::from_str("doc-9").unwrap()));
    assert_eq!(ids.task_id, Some(TaskId::from_str("task-9").unwrap()));
    assert_eq!(ids.submission_id, Some(SubmissionId::from_str("sub-9").unwrap()));
    assert_eq!(ids.machine_id, Some(MachineId::from_str("mac-1").unwrap()));
    assert_eq!(ids.terminal_id, Some(TerminalId::from_str("term-1").unwrap()));
    assert_eq!(ids.forward_id, Some(ForwardId::from_str("fwd-1").unwrap()));
    assert_eq!(ids.secret_id, Some(SecretId::from_str("sec-1").unwrap()));
    assert_eq!(
        ids.widget_id,
        Some(WidgetId::from_str("pi.html-widgets.card-1").unwrap())
    );
    assert_eq!(ids.invite_id, Some(InviteId::from_str("inv-1").unwrap()));
    assert_eq!(ids.token_id, Some(TokenId::from_str("tok-1").unwrap()));
    assert_eq!(ids.revision, Some(rev));
    assert_eq!(ids.sequence, Some(seq));
}

#[test]
fn branded_id_boundary_rejections_cover_every_error_variant() {
    assert_eq!(WorkspaceId::from_str(""), Err(IdError::Empty));
    assert_eq!(WorkspaceId::from_str("   "), Err(IdError::Empty));

    assert_eq!(
        WorkspaceId::try_from("a".repeat(MAX_ID_LEN + 1)),
        Err(IdError::TooLong {
            len: MAX_ID_LEN + 1,
            max: MAX_ID_LEN
        })
    );
    assert_eq!(
        PluginId::try_from("a".repeat(MAX_PLUGIN_ID_LEN + 1)),
        Err(IdError::TooLong {
            len: MAX_PLUGIN_ID_LEN + 1,
            max: MAX_PLUGIN_ID_LEN
        })
    );

    assert!(matches!(
        WorkspaceId::from_str("ws bad"),
        Err(IdError::InvalidChar { ch: ' ', index: 2 })
    ));
    assert!(matches!(
        WorkspaceId::from_str("ws\0id"),
        Err(IdError::NonAsciiControl { codepoint: 0, index: 2 })
    ));
    assert!(matches!(
        WorkspaceId::from_str("ws\nid"),
        Err(IdError::NonAsciiControl {
            codepoint: 0x0a,
            index: 2
        })
    ));
    assert!(matches!(
        WorkspaceId::from_str("ws\u{0085}id"),
        Err(IdError::NonAsciiControl {
            codepoint: 0x85,
            index: 2
        })
    ));

    for bad in [
        "__proto__",
        "constructor",
        "prototype",
        "a.__proto__.b",
        "person:constructor",
    ] {
        assert!(
            matches!(WorkspaceId::from_str(bad), Err(IdError::ReservedSegment { .. })),
            "expected ReservedSegment for {bad:?}"
        );
    }

    for bad in ["..", ".", "../escape", "a/b", r"a\b", "a..b"] {
        assert_eq!(
            WorkspaceId::from_str(bad),
            Err(IdError::PathTraversal),
            "expected PathTraversal for {bad:?}"
        );
    }

    assert_eq!(
        PluginId::from_str("pi"),
        Err(IdError::InvalidPrefix {
            prefix: "pi".to_owned()
        })
    );
    assert_eq!(
        PluginId::from_str("mcp.tools"),
        Err(IdError::InvalidPrefix {
            prefix: "mcp".to_owned()
        })
    );
    assert_eq!(
        KindId::from_str("mcp.tool"),
        Err(IdError::InvalidPrefix {
            prefix: "mcp".to_owned()
        })
    );
    assert_eq!(
        PrincipalId::from_str("admin:1"),
        Err(IdError::InvalidPrefix {
            prefix: "admin".to_owned()
        })
    );
    assert!(matches!(KindId::from_str("single"), Err(IdError::InvalidFormat { .. })));
    assert!(matches!(
        PrincipalId::from_str("person:"),
        Err(IdError::InvalidFormat { .. })
    ));
    assert!(matches!(
        Revision::new(MAX_SAFE_JS_INT + 1),
        Err(IdError::InvalidFormat { .. })
    ));
    assert!(serde_json::from_str::<WorkspaceId>("\"../bad\"").is_err());
    assert!(serde_json::from_str::<PluginId>("\"__proto__\"").is_err());
    assert!(serde_json::from_str::<Revision>(&format!("{}", MAX_SAFE_JS_INT + 1)).is_err());
}

#[test]
fn valid_golden_wire_fixtures_validate_and_roundtrip() {
    let valid_files = [
        (
            "valid_server_declaration.json",
            WireTag::ServerDeclaration,
            ROAM_API_VERSION,
        ),
        ("valid_chord_subscribe.json", WireTag::ChordHold, CHORD_PROTOCOL_VERSION),
        ("valid_chord_delta.json", WireTag::ChordState, CHORD_PROTOCOL_VERSION),
        (
            "valid_chord_presence.json",
            WireTag::ChordPresence,
            CHORD_PROTOCOL_VERSION,
        ),
        ("valid_chord_event.json", WireTag::ChordEvent, CHORD_PROTOCOL_VERSION),
        (
            "valid_durable_record.json",
            WireTag::DurableRecord,
            DURABLE_FORMAT_VERSION,
        ),
        (
            "valid_refusal_error.json",
            WireTag::ChordRefusal,
            CHORD_PROTOCOL_VERSION,
        ),
        (
            "valid_dates_binary_null_order.json",
            WireTag::ChordResult,
            CHORD_PROTOCOL_VERSION,
        ),
    ];

    for (file, expected_tag, expected_version) in valid_files {
        let bytes = fixture_bytes(file);
        let validated = validate_raw_frame(&bytes, FrameLimits::default())
            .unwrap_or_else(|err| panic!("valid fixture {file} failed: {err}"));
        let env = validated.envelope();
        assert_eq!(env.tag, expected_tag, "tag mismatch for {file}");
        assert_eq!(env.version, expected_version, "version mismatch for {file}");

        let reencoded = serde_json::to_vec(env).unwrap();
        let reparsed = validate_raw_frame(&reencoded, FrameLimits::default())
            .unwrap_or_else(|err| panic!("re-encoded fixture {file} failed: {err}"));
        assert_eq!(reparsed.envelope(), env, "round-trip mismatch for {file}");
    }
}

#[test]
fn dates_binary_null_vs_missing_and_order_are_preserved() {
    let env = validate_raw_frame(
        &fixture_bytes("valid_dates_binary_null_order.json"),
        FrameLimits::default(),
    )
    .unwrap()
    .into_envelope();

    assert_eq!(env.frame_length, NullableField::Null);
    assert_eq!(env.field_state("explicitNull"), FieldState::Null);
    assert_eq!(env.field_state("absentKey"), FieldState::Missing);
    assert!(matches!(
        env.field_state("isoDate"),
        FieldState::Present(Value::String(s)) if s == "2026-12-29T01:46:00.125Z"
    ));

    let b64 = env.payload["binary"]["data"].as_str().unwrap();
    assert_eq!(decode_base64_strict(b64).unwrap(), b"hello world");

    let list: Vec<&str> = env.payload["orderedList"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(list, vec!["first", "second", "third", "second"]);

    let obj_keys: Vec<&str> = env.payload["orderedObject"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(obj_keys, vec!["zeta", "alpha", "middle"]);

    let value: Value = serde_json::from_str(&serde_json::to_string(&env).unwrap()).unwrap();
    assert!(value.get("frame_length").is_some_and(Value::is_null));
    assert!(value["payload"].get("explicitNull").is_some_and(Value::is_null));
    assert!(value["payload"].get("absentKey").is_none());
}

#[test]
fn invalid_golden_wire_fixtures_reject_before_dispatch_effect() {
    #[derive(Default)]
    struct DispatchState {
        dispatched: usize,
        effects: Vec<WireTag>,
    }

    type ErrorCheck = fn(&WireValidationError) -> bool;
    let cases: [(&str, ErrorCheck); 5] = [
        (
            "invalid_unknown_tag.json",
            |e| matches!(e, WireValidationError::UnknownTag(t) if t == "chord_teleport"),
        ),
        ("invalid_unsupported_version.json", |e| {
            matches!(
                e,
                WireValidationError::UnsupportedVersion {
                    version: 99,
                    expected: 6,
                    ..
                }
            )
        }),
        ("invalid_malformed_length.json", |e| {
            matches!(e, WireValidationError::MalformedLength { declared: 4096, .. })
        }),
        (
            "invalid_reserved_segment.json",
            |e| matches!(e, WireValidationError::ReservedSegment { segment, .. } if segment == "__proto__"),
        ),
        ("invalid_id.json", |e| {
            matches!(e, WireValidationError::InvalidId { .. })
        }),
    ];

    for (file, check) in cases {
        let bytes = fixture_bytes(file);
        let mut state = DispatchState::default();
        let res = validate_before_dispatch(&bytes, FrameLimits::default(), &mut state, |env, st| {
            st.dispatched += 1;
            st.effects.push(env.envelope().tag);
        });
        let err = res.expect_err(&format!("expected {file} to fail validation"));
        assert!(check(&err), "unexpected error for {file}: {err:?}");
        assert_eq!(state.dispatched, 0, "state mutated on rejected {file}");
        assert!(state.effects.is_empty(), "effects emitted on rejected {file}");
    }
}

#[derive(Default)]
struct FuzzModel {
    dispatched: usize,
    rejected: usize,
    last_tag: Option<WireTag>,
}

const VALID_TAGS: [(&str, u32); 8] = [
    ("server_declaration", ROAM_API_VERSION),
    ("chord_hello", CHORD_PROTOCOL_VERSION),
    ("chord_hold", CHORD_PROTOCOL_VERSION),
    ("chord_state", CHORD_PROTOCOL_VERSION),
    ("chord_presence", CHORD_PROTOCOL_VERSION),
    ("chord_event", CHORD_PROTOCOL_VERSION),
    ("chord_refusal", CHORD_PROTOCOL_VERSION),
    ("durable_record", DURABLE_FORMAT_VERSION),
];

const RESERVED_SEGS: [&str; 3] = ["__proto__", "constructor", "prototype"];

fn build_valid_fuzz_frame(rng: &mut XorShift64) -> (Vec<u8>, bool) {
    let (tag_name, version) = VALID_TAGS[rng.next_usize(VALID_TAGS.len())];
    let rev = rng.next_u64() % 10_000;
    let include_null = rng.next_usize(2) == 0;
    let mut payload = Map::new();
    payload.insert("seq".to_owned(), json!(rev));
    payload.insert("order".to_owned(), json!(["z", "a", "m"]));
    if include_null {
        payload.insert("nullable".to_owned(), Value::Null);
    }
    let payload_val = Value::Object(payload);
    let mut root = Map::new();
    root.insert("version".to_owned(), json!(version));
    root.insert("tag".to_owned(), json!(tag_name));
    if rng.next_usize(2) == 0 {
        let len = serde_json::to_vec(&payload_val).unwrap().len() as u64;
        root.insert("frame_length".to_owned(), json!(len));
    } else if include_null {
        root.insert("frame_length".to_owned(), Value::Null);
    }
    root.insert(
        "ids".to_owned(),
        json!({
            "workspace_id": gen_opaque_id(rng),
            "plugin_id": format!("{}.{}", gen_kebab_segment(rng), gen_kebab_segment(rng)),
            "revision": rev,
        }),
    );
    root.insert("payload".to_owned(), payload_val);
    (serde_json::to_vec(&Value::Object(root)).unwrap(), include_null)
}

fn fuzz_valid_roundtrip(rng: &mut XorShift64, model: &mut FuzzModel) {
    let (raw, include_null) = build_valid_fuzz_frame(rng);
    let before = model.dispatched;
    let env = validate_before_dispatch(&raw, FrameLimits::default(), model, |validated, st| {
        st.dispatched += 1;
        st.last_tag = Some(validated.envelope().tag);
        validated.envelope().clone()
    })
    .expect("generated valid frame must pass");

    assert_eq!(model.dispatched, before + 1);
    let expected_state = if include_null {
        FieldState::Null
    } else {
        FieldState::Missing
    };
    assert_eq!(env.field_state("nullable"), expected_state);
    let roundtrip = RawWireEnvelope::parse_and_validate(&serde_json::to_vec(&env).unwrap(), FrameLimits::default())
        .expect("serialized envelope must re-validate");
    assert_eq!(roundtrip, env);
}

fn assert_rejected_without_effect(
    raw: &[u8],
    limits: FrameLimits,
    model: &mut FuzzModel,
    check: impl FnOnce(&WireValidationError) -> bool,
) {
    let before = model.dispatched;
    let res = validate_before_dispatch(raw, limits, model, |_, st| {
        st.dispatched += 1;
    });
    let err = res.expect_err("mutated frame must be rejected");
    assert!(check(&err), "unexpected error variant: {err:?}");
    assert_eq!(model.dispatched, before, "rejected frame must not mutate state");
    model.rejected += 1;
}

fn fuzz_mutated_frame(rng: &mut XorShift64, model: &mut FuzzModel, op_kind: usize) {
    match op_kind {
        3 => {
            let raw = serde_json::to_vec(&json!({
                "version": 6,
                "tag": format!("unknown_tag_{}", rng.next_u64() % 1000),
                "payload": {}
            }))
            .unwrap();
            assert_rejected_without_effect(&raw, FrameLimits::default(), model, |e| {
                matches!(e, WireValidationError::UnknownTag(_))
            });
        }
        4 => {
            let (tag_name, version) = VALID_TAGS[rng.next_usize(VALID_TAGS.len())];
            let raw = serde_json::to_vec(&json!({
                "version": version + 1 + (rng.next_u64() as u32 % 50),
                "tag": tag_name,
                "payload": {}
            }))
            .unwrap();
            assert_rejected_without_effect(&raw, FrameLimits::default(), model, |e| {
                matches!(e, WireValidationError::UnsupportedVersion { .. })
            });
        }
        5 => {
            let seg = RESERVED_SEGS[rng.next_usize(RESERVED_SEGS.len())];
            let payload = if rng.next_usize(2) == 0 {
                json!({ seg: 1 })
            } else {
                json!({ "ops": [["s", [seg, "x"], 1]] })
            };
            let raw = serde_json::to_vec(&json!({
                "version": 6,
                "tag": "chord_state",
                "payload": payload
            }))
            .unwrap();
            assert_rejected_without_effect(&raw, FrameLimits::default(), model, |e| {
                matches!(e, WireValidationError::ReservedSegment { .. })
            });
        }
        6 => {
            let bad_id = match rng.next_usize(7) {
                0 => String::new(),
                1 => "   ".to_owned(),
                2 => "../escape".to_owned(),
                3 => format!("bad\0{}", rng.next_u64() % 99),
                4 => RESERVED_SEGS[rng.next_usize(3)].to_owned(),
                5 => "a".repeat(MAX_ID_LEN + 1),
                _ => "bad space".to_owned(),
            };
            assert!(WorkspaceId::try_from(bad_id.clone()).is_err());
            let raw = serde_json::to_vec(&json!({
                "version": 1,
                "tag": "server_declaration",
                "ids": { "workspace_id": bad_id },
                "payload": {}
            }))
            .unwrap();
            assert_rejected_without_effect(&raw, FrameLimits::default(), model, |e| {
                matches!(e, WireValidationError::InvalidId { .. })
            });
        }
        7 => {
            let payload = json!({ "k": rng.next_u64() });
            let wrong = serde_json::to_vec(&payload).unwrap().len() as u64 + 1 + (rng.next_u64() % 128);
            let raw = serde_json::to_vec(&json!({
                "version": 6,
                "tag": "chord_event",
                "frame_length": wrong,
                "payload": payload
            }))
            .unwrap();
            assert_rejected_without_effect(&raw, FrameLimits::default(), model, |e| {
                matches!(e, WireValidationError::MalformedLength { .. })
            });
        }
        8 => {
            let raw = serde_json::to_vec(&json!({
                "version": 6,
                "tag": "chord_result",
                "payload": { "blob": { "encoding": "base64", "data": "not!valid!b64" } }
            }))
            .unwrap();
            assert_rejected_without_effect(&raw, FrameLimits::default(), model, |e| {
                matches!(e, WireValidationError::InvalidBase64 { .. })
            });
        }
        _ => {
            let tight = FrameLimits {
                max_frame_bytes: 32,
                max_nesting_depth: 8,
            };
            let raw = serde_json::to_vec(&json!({
                "version": 6,
                "tag": "chord_hold",
                "payload": { "pad": "x".repeat(64) }
            }))
            .unwrap();
            assert_rejected_without_effect(&raw, tight, model, |e| {
                matches!(e, WireValidationError::FrameTooLarge { .. })
            });
        }
    }
}

#[test]
fn deterministic_stateful_property_fuzzer_12500_ops_across_50_seeds() {
    let mut total_ops = 0usize;
    let mut total_accepted = 0usize;
    let mut total_rejected = 0usize;

    for seed in 1u64..=50 {
        let mut rng = XorShift64::new(seed);
        let mut model = FuzzModel::default();

        for _ in 0..250 {
            total_ops += 1;
            let op_kind = rng.next_usize(10);
            if op_kind <= 2 {
                fuzz_valid_roundtrip(&mut rng, &mut model);
            } else {
                fuzz_mutated_frame(&mut rng, &mut model, op_kind);
            }
        }
        assert_eq!(model.dispatched + model.rejected, 250);
        total_accepted += model.dispatched;
        total_rejected += model.rejected;
    }

    assert_eq!(total_ops, 12_500);
    assert!(total_accepted > 3_000);
    assert!(total_rejected > 8_000);
}

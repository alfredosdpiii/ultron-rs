use roam_core::id::{ConversationId, Sequence, SubmissionId, ThingId};
use roam_core::ports::{
    BatchReceipt, CHORD_MIGRATION_CHUNK_SIZE, CHORD_SQLITE_SCHEMA_VERSION, CapabilityDescriptor, ChordStoreConfig,
    CommitBatch, CommitResult, CompatibilityHistory, ConfigTrustPolicy, DURABLE_SQLITE_SCHEMA_VERSION,
    DurableStoragePort, DurableSubmissionRecord, DurableTaskRecord, LINUX_SUN_PATH_MAX, LocalSocketConfig,
    MAX_SECRET_VALUE_BYTES, MAX_SYMLINK_HOPS, PRIVATE_DIR_MODE, Role, Sealed, SubmissionType, TaskSignalWait,
    TaskState, check_secret_value_size, validate_durable_plain_text,
};
use roam_core::wire::{
    BRIDGE_CHANNEL, BridgeMessage, ChordError, ChordErrorCode, ChordErrorReason, ChordFrame, ChordMessage, ERROR_MAX,
    ErrorKind, FrameAnswer, HelloPayload, PROTOCOL_VERSION, PartLimits, WirePart, decode_frame, decode_hex,
    download_name, encode_frame, encode_hex, parse_bridge_message, validate_segment_refs,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn testdata_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join("wire")
        .join(name)
}

fn read_json(name: &str) -> Value {
    let raw = std::fs::read_to_string(testdata_path(name)).expect("read testdata file");
    serde_json::from_str(&raw).expect("parse testdata JSON")
}

#[test]
fn all_27_gate_b_chord_v6_vectors_round_trip_byte_exact() {
    let doc = read_json("gate_b_chord_v6_vectors.json");
    let wire = &doc["chord_wire_v6"];
    assert_eq!(wire["protocol_version"].as_u64(), Some(u64::from(PROTOCOL_VERSION)));
    let vectors = wire["vectors"].as_array().expect("vectors array");
    assert_eq!(vectors.len(), 27, "expected all 27 Gate B Chord v6 vectors");

    for entry in vectors {
        let name = entry["name"].as_str().expect("vector name");
        let kind = entry["kind"].as_str().expect("vector kind");
        let hex = entry["hex"].as_str().expect("vector hex");
        let expected_len = entry["byte_length"].as_u64().expect("byte_length") as usize;

        let raw = decode_hex(hex).unwrap_or_else(|e| panic!("hex decode failed for {name}: {e}"));
        assert_eq!(raw.len(), expected_len, "byte length mismatch on {name}");

        let frame = decode_frame(&raw).unwrap_or_else(|e| panic!("decode_frame failed for {name}: {e}"));
        assert_eq!(frame.message.kind_name(), kind, "decoded kind mismatch on {name}");

        let reencoded = encode_frame(&frame).unwrap_or_else(|e| panic!("encode_frame failed for {name}: {e}"));
        assert_eq!(
            encode_hex(&reencoded),
            hex,
            "byte-exact re-encode mismatch for vector {name}"
        );

        let frame_json = serde_json::to_string(&frame).expect("serialize ChordFrame JSON");
        let frame_from_json: ChordFrame = serde_json::from_str(&frame_json).expect("deserialize ChordFrame JSON");
        assert_eq!(frame_from_json, frame, "JSON round-trip mismatch on {name}");
        assert_eq!(
            encode_frame(&frame_from_json).expect("re-encode from JSON"),
            raw,
            "JSON-roundtripped binary mismatch on {name}"
        );

        verify_vector_payload_details(name, &frame);
    }
}

fn verify_vector_payload_details(name: &str, frame: &ChordFrame) {
    if name == "bound_with_deflated_part" {
        let ChordMessage::Bound { holds } = &frame.message else {
            panic!("expected Bound for {name}");
        };
        assert_eq!(holds.len(), 1);
        assert_eq!(holds[0].follows, Some(2));
        let deflated_part = &holds[0].members[1].value;
        assert!(deflated_part.is_deflated(), "member 1 must be deflated");
        let opened = deflated_part
            .open_json(PartLimits::default())
            .expect("inflate deflated part");
        assert!(opened.is_object(), "inflated part must decode to JSON object");
    }
    if let ChordMessage::Call(call) = &frame.message
        && let (Some(part), Some(segs)) = (&call.args, &call.segments)
    {
        let payload = part.open_json(PartLimits::default()).expect("open call args");
        validate_segment_refs(&payload, segs.len()).expect("valid $bytes refs in call");
    }
    if let ChordMessage::Result(res) = &frame.message
        && let (Some(part), Some(segs)) = (&res.value, &res.segments)
    {
        let payload = part.open_json(PartLimits::default()).expect("open result value");
        validate_segment_refs(&payload, segs.len()).expect("valid $bytes refs in result");
    }
}

#[test]
fn chord_error_codes_and_reasons_match_gate_b_table() {
    let doc = read_json("gate_b_chord_v6_vectors.json");
    let table = doc["chord_wire_v6"]["error_reasons"]
        .as_object()
        .expect("error_reasons object");
    assert_eq!(table.len(), ChordErrorCode::ALL.len());

    for (code_str, reasons_val) in table {
        let code = ChordErrorCode::parse(code_str).unwrap_or_else(|| panic!("missing code {code_str}"));
        let expected: Vec<String> = reasons_val
            .as_array()
            .expect("reasons array")
            .iter()
            .map(|v| v.as_str().expect("reason string").to_owned())
            .collect();
        let actual: Vec<String> = code.allowed_reasons().iter().map(|r| r.as_str().to_owned()).collect();
        assert_eq!(actual, expected, "reasons mismatch for code {code_str}");

        for r_str in &expected {
            let reason = ChordErrorReason::parse(r_str).expect("parse reason");
            assert!(ChordError::new(code, Some(reason), "ok").is_ok());
        }
        if code == ChordErrorCode::Invalid {
            assert!(ChordError::new(code, None, "missing reason").is_err());
        } else {
            assert!(ChordError::new(code, None, "optional reason").is_ok());
        }
    }
    assert!(ChordError::new(ChordErrorCode::Gone, Some(ChordErrorReason::Args), "bad").is_err());
    assert!(ChordError::new(ChordErrorCode::TooLarge, Some(ChordErrorReason::Busy), "bad").is_err());
}

#[test]
fn version_fencing_and_corrupt_frames_reject_before_dispatch() {
    for bad_ver in [0u8, 5u8, 7u8, 99u8] {
        let mut bytes = vec![0x00, bad_ver];
        bytes.extend_from_slice(&[0u8; 16]);
        bytes.push(0x00);
        let err = decode_frame(&bytes).expect_err("must reject wrong protocol version");
        assert_eq!(err.code, ChordErrorCode::ContractMismatch);
        assert_eq!(err.kind, "unsupported_protocol_version");
    }

    for (label, raw, expected_kind) in [
        ("empty", vec![], "truncated_frame"),
        ("unknown_kind", vec![0x1f], "unknown_kind"),
        ("invalid_old_flag_on_ping", vec![0x2f], "unknown_kind"),
        ("trailing_byte_on_ping", vec![0x0f, 0x00], "trailing_bytes"),
        ("origin_on_ping", vec![0x8f, 0x01], "invalid_schema"),
        ("closed_without_origin", vec![0x0e], "invalid_schema"),
        ("closed_origin_zero", vec![0x8e, 0x00], "invalid_schema"),
        ("retry_zero_hops", vec![0x0b, 0x01, 0x00], "invalid_schema"),
        ("retry_too_many_hops", vec![0x0b, 0x01, 0x11], "invalid_schema"),
        (
            "overlong_varint",
            vec![0x02, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01],
            "malformed_varint",
        ),
    ] {
        let err = decode_frame(&raw).unwrap_err();
        assert_eq!(err.kind, expected_kind, "wrong error kind on case {label}: {err}");
    }
}

#[test]
fn golden_capability_descriptors_and_compatibility_history_round_trip() {
    let caps: Vec<CapabilityDescriptor> =
        serde_json::from_value(read_json("capability_descriptors.json")).expect("parse capabilities");
    assert_eq!(caps.len(), 4);
    let cap_roundtrip: Vec<CapabilityDescriptor> =
        serde_json::from_str(&serde_json::to_string(&caps).expect("ser caps")).expect("de caps");
    assert_eq!(cap_roundtrip, caps);

    let histories: Vec<CompatibilityHistory> =
        serde_json::from_value(read_json("compatibility_history.json")).expect("parse history");
    assert_eq!(histories.len(), 2);
    assert_eq!(histories[0].current_version, 3);
    assert_eq!(histories[0].versions.len(), 3);
    let hist_roundtrip: Vec<CompatibilityHistory> =
        serde_json::from_str(&serde_json::to_string(&histories).expect("ser hist")).expect("de hist");
    assert_eq!(hist_roundtrip, histories);
}

#[test]
fn golden_bridge_messages_and_download_name_sanitization() {
    let fixture = read_json("bridge_messages.json");
    for case in fixture["valid"].as_array().expect("valid bridge cases") {
        let name = case["name"].as_str().expect("name");
        let parsed =
            parse_bridge_message(&case["input"]).unwrap_or_else(|e| panic!("valid bridge case {name} failed: {e}"));
        let serialized = serde_json::to_value(&parsed).expect("serialize BridgeMessage");
        assert_eq!(
            serialized["kind"].as_str(),
            case["expected_kind"].as_str(),
            "kind mismatch on {name}"
        );
        if let Some(expected_dl) = case["expected_download_name"].as_str() {
            let BridgeMessage::Download { name: dl_name, .. } = parsed else {
                panic!("expected Download on {name}");
            };
            assert_eq!(dl_name, expected_dl, "sanitized download name mismatch on {name}");
        }
    }

    for case in fixture["invalid"].as_array().expect("invalid bridge cases") {
        let name = case["name"].as_str().expect("name");
        let err = parse_bridge_message(&case["input"]).unwrap_err();
        assert_eq!(
            err.code.as_str(),
            case["expected_code"].as_str().expect("expected_code"),
            "wrong error code on invalid bridge case {name}"
        );
    }

    // Over-bound error text truncates to ERROR_MAX; over-bound answer becomes FrameAnswer::Err
    let long_err = "x".repeat(ERROR_MAX + 50);
    let parsed_err = parse_bridge_message(&json!({
        "channel": BRIDGE_CHANNEL,
        "kind": "error",
        "source": "blocked",
        "text": long_err
    }))
    .expect("long error should truncate");
    assert_eq!(
        parsed_err,
        BridgeMessage::Error {
            report: roam_core::wire::ErrorReport {
                kind: ErrorKind::Blocked,
                text: "x".repeat(ERROR_MAX),
            }
        }
    );

    let huge_answer = parse_bridge_message(&json!({
        "channel": BRIDGE_CHANNEL,
        "kind": "answer",
        "id": "ask_big",
        "ok": true,
        "json": "a".repeat(1024 * 1024 + 1)
    }))
    .expect("oversized answer converts to ok:false");
    assert!(matches!(
        huge_answer,
        BridgeMessage::Answer {
            answer: FrameAnswer::Err { ok: false, .. }
        }
    ));

    assert_eq!(download_name("...   ..."), "download");
    assert_eq!(download_name("  a\t\n\rb/c:d.txt  "), "a b_c_d.txt");
}

struct MockDurableStore;

impl DurableStoragePort for MockDurableStore {
    fn schema_version(&self) -> u32 {
        DURABLE_SQLITE_SCHEMA_VERSION
    }

    fn commit(
        &self,
        batches: &[CommitBatch],
        on_receipt: &mut dyn FnMut(BatchReceipt),
    ) -> Result<CommitResult, ChordError> {
        for (idx, batch) in batches.iter().enumerate() {
            if batch.commands.is_empty() {
                return Ok(CommitResult::Refused {
                    stored: idx,
                    refused_message: "empty batch refused".to_owned(),
                });
            }
            on_receipt(BatchReceipt {
                seq: Sequence::new(idx as u64).expect("valid seq"),
            });
        }
        Ok(CommitResult::Stored { stored: batches.len() })
    }

    fn list_sleeping_tasks(
        &self,
        _conversation: Option<&ConversationId>,
    ) -> Result<Vec<DurableTaskRecord>, ChordError> {
        Ok(vec![])
    }

    fn read_submission(&self, _id: &SubmissionId) -> Result<Option<DurableSubmissionRecord>, ChordError> {
        Ok(None)
    }
}

#[test]
fn frozen_port_contracts_invariants_and_object_safety() {
    let cfg = ChordStoreConfig::default();
    assert_eq!(cfg.journal_mode, "WAL");
    assert_eq!(cfg.synchronous, "NORMAL");
    assert_eq!(cfg.schema_version, CHORD_SQLITE_SCHEMA_VERSION);
    assert_eq!(cfg.migration_chunk_size, CHORD_MIGRATION_CHUNK_SIZE);

    let store: Box<dyn DurableStoragePort> = Box::new(MockDurableStore);
    assert_eq!(store.schema_version(), 3);
    assert!(store.list_sleeping_tasks(None).expect("sleeping").is_empty());
    let sub_id = SubmissionId::try_from("sub_1".to_owned()).expect("sub id");
    assert!(store.read_submission(&sub_id).expect("sub").is_none());
    let mut receipts = Vec::new();
    let res = store
        .commit(
            &[
                CommitBatch {
                    commands: vec![json!({"op":"a"})],
                },
                CommitBatch {
                    commands: vec![json!({"op":"b"})],
                },
                CommitBatch { commands: vec![] },
            ],
            &mut |r| receipts.push(r.seq.value()),
        )
        .expect("commit result");
    assert_eq!(receipts, vec![0, 1]);
    assert_eq!(
        res,
        CommitResult::Refused {
            stored: 2,
            refused_message: "empty batch refused".to_owned()
        }
    );

    let sleeping = TaskState::Sleeping {
        checkpoint: json!({"phase": "gate"}),
        until: Some(1_798_495_000_000),
        signals: vec![TaskSignalWait {
            signal: "acme.tally.big-count".to_owned(),
            key: "t_001:150".to_owned(),
        }],
    };
    assert_eq!(serde_json::to_value(&sleeping).expect("ser")["status"], "sleeping");
    assert_eq!(serde_json::to_value(SubmissionType::Continue).expect("ser"), "continue");
    assert!(validate_durable_plain_text("hello world").is_ok());
    assert!(validate_durable_plain_text("bad\0nul").is_err());

    let short = LocalSocketConfig::platform_default(PathBuf::from("/run/user/1000/pi/s.sock"), None);
    assert!(!short.needs_short_link());
    assert_eq!(short.required_dir_mode, PRIVATE_DIR_MODE);
    let long = LocalSocketConfig::platform_default(
        PathBuf::from(format!("/{}/s.sock", "a".repeat(LINUX_SUN_PATH_MAX))),
        None,
    );
    assert!(long.needs_short_link());

    let policy = ConfigTrustPolicy::for_owners(vec![0, 1000]);
    assert_eq!(policy.max_symlink_hops, MAX_SYMLINK_HOPS);
    assert!(policy.allow_sticky_traversed);
    assert!(!policy.allow_sticky_listing);

    assert!(
        Role::None < Role::Viewer
            && Role::Viewer < Role::Participant
            && Role::Participant < Role::Editor
            && Role::Editor < Role::Admin
    );

    let sealed = Sealed {
        vault: ThingId::try_from("th_vault_1".to_owned()).expect("thing id"),
        fingerprint: "a".repeat(64),
        nonce: "bm9uY2U=".to_owned(),
        ciphertext: "Y2lwaGVy".to_owned(),
        tag: "dGFn".to_owned(),
    };
    assert!(sealed.validate().is_ok());
    assert!(check_secret_value_size(&vec![0u8; MAX_SECRET_VALUE_BYTES]).is_ok());
    assert!(check_secret_value_size(&vec![0u8; MAX_SECRET_VALUE_BYTES + 1]).is_err());
}

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

#[derive(Clone, Debug)]
enum FuzzOp {
    RoundTripValidVector {
        vector_idx: usize,
    },
    MutateValidVector {
        vector_idx: usize,
        byte_pos: usize,
        xor_mask: u8,
    },
    TruncateValidVector {
        vector_idx: usize,
        keep_len: usize,
    },
    AppendGarbage {
        vector_idx: usize,
        extra: Vec<u8>,
    },
    WrongProtocolHello {
        protocol: u64,
    },
    DeflateInflatePart {
        payload_len: usize,
        seed_byte: u8,
    },
    BridgeRoundTrip {
        kind_idx: usize,
        text_len: usize,
    },
    RandomArbitraryBytes {
        bytes: Vec<u8>,
    },
}

fn check_idempotent_if_accepted(bytes: &[u8]) -> Result<(), String> {
    if let Ok(frame) = decode_frame(bytes) {
        if let ChordMessage::Hello(h) = &frame.message
            && h.protocol != u64::from(PROTOCOL_VERSION)
        {
            return Err(format!("accepted wrong protocol version {}", h.protocol));
        }
        let re = encode_frame(&frame).map_err(|e| format!("accepted frame failed re-encode: {e}"))?;
        let frame2 = decode_frame(&re).map_err(|e| format!("re-encoded frame failed decode: {e}"))?;
        if frame2 != frame {
            return Err("frame diverged across encode/decode".to_owned());
        }
    }
    Ok(())
}

fn check_fuzz_op(op: &FuzzOp, valid_hexes: &[Vec<u8>]) -> Result<(), String> {
    match op {
        FuzzOp::RoundTripValidVector { vector_idx } => {
            let raw = &valid_hexes[*vector_idx % valid_hexes.len()];
            let frame = decode_frame(raw).map_err(|e| format!("valid vector decode failed: {e}"))?;
            let re = encode_frame(&frame).map_err(|e| format!("valid vector re-encode failed: {e}"))?;
            if &re != raw {
                return Err(format!(
                    "non-exact roundtrip on vector {}",
                    *vector_idx % valid_hexes.len()
                ));
            }
            Ok(())
        }
        FuzzOp::MutateValidVector {
            vector_idx,
            byte_pos,
            xor_mask,
        } => {
            let mut raw = valid_hexes[*vector_idx % valid_hexes.len()].clone();
            let idx = *byte_pos % raw.len();
            raw[idx] ^= *xor_mask;
            check_idempotent_if_accepted(&raw)
        }
        FuzzOp::TruncateValidVector { vector_idx, keep_len } => {
            let raw = &valid_hexes[*vector_idx % valid_hexes.len()];
            let len = *keep_len % raw.len();
            check_idempotent_if_accepted(&raw[..len])
        }
        FuzzOp::AppendGarbage { vector_idx, extra } => {
            let mut raw = valid_hexes[*vector_idx % valid_hexes.len()].clone();
            raw.extend_from_slice(extra);
            if !extra.is_empty() {
                let res = decode_frame(&raw);
                if res.is_ok() {
                    return Err("accepted frame with trailing garbage bytes".to_owned());
                }
            }
            Ok(())
        }
        FuzzOp::WrongProtocolHello { protocol } => {
            if *protocol == u64::from(PROTOCOL_VERSION) {
                return Ok(());
            }
            let frame = ChordFrame::new(ChordMessage::Hello(HelloPayload {
                protocol: *protocol,
                incarnation: "0194b45c-7e20-7000-8000-000000000001".to_owned(),
                calls: None,
            }));
            if encode_frame(&frame).is_ok() {
                return Err(format!("encode_frame accepted wrong protocol {protocol}"));
            }
            Ok(())
        }
        FuzzOp::DeflateInflatePart { payload_len, seed_byte } => {
            let text =
                std::iter::repeat_n((b'a' + (*seed_byte % 26)) as char, (*payload_len % 512) + 1).collect::<String>();
            let val = json!({"payload": text});
            let plain = WirePart::from_json_value(&val, false).map_err(|e| e.to_string())?;
            let deflated = WirePart::Deflated(
                roam_core::wire::deflate_raw(&plain.open_bytes(PartLimits::default()).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?,
            );
            let reopened = deflated.open_json(PartLimits::default()).map_err(|e| e.to_string())?;
            if reopened != val {
                return Err("deflated part JSON roundtrip mismatch".to_owned());
            }
            Ok(())
        }
        FuzzOp::BridgeRoundTrip { kind_idx, text_len } => {
            let len = (*text_len % 80) + 1;
            let text = "k".repeat(len);
            let raw = match *kind_idx % 4 {
                0 => json!({"channel": BRIDGE_CHANNEL, "kind": "ready"}),
                1 => {
                    json!({"channel": BRIDGE_CHANNEL, "kind": "send", "id": "id_1", "json": format!("{{\"s\":\"{text}\"}}")})
                }
                2 => {
                    json!({"channel": BRIDGE_CHANNEL, "kind": "presence-set", "json": format!("{{\"p\":\"{text}\"}}")})
                }
                _ => json!({"channel": "wrong.channel", "kind": "ready"}),
            };
            let res = parse_bridge_message(&raw);
            if *kind_idx % 4 == 3 && res.is_ok() {
                return Err("accepted wrong bridge channel".to_owned());
            }
            if *kind_idx % 4 != 3 && res.is_err() {
                return Err(format!("rejected valid bridge message: {:?}", res.err()));
            }
            Ok(())
        }
        FuzzOp::RandomArbitraryBytes { bytes } => check_idempotent_if_accepted(bytes),
    }
}

fn shrink_failing_sequence(ops: &[FuzzOp], valid_hexes: &[Vec<u8>]) -> Vec<FuzzOp> {
    let mut minimal = ops.to_vec();
    let mut idx = 0;
    while idx < minimal.len() {
        let mut candidate = minimal.clone();
        candidate.remove(idx);
        let still_fails = candidate.iter().any(|op| check_fuzz_op(op, valid_hexes).is_err());
        if still_fails {
            minimal = candidate;
        } else {
            idx += 1;
        }
    }
    minimal
}

#[test]
fn deterministic_stateful_property_fuzzer_13000_ops_across_50_seeds() {
    let doc = read_json("gate_b_chord_v6_vectors.json");
    let valid_hexes: Vec<Vec<u8>> = doc["chord_wire_v6"]["vectors"]
        .as_array()
        .expect("vectors")
        .iter()
        .map(|v| decode_hex(v["hex"].as_str().expect("hex")).expect("decode hex"))
        .collect();

    const SEEDS: u64 = 50;
    const OPS_PER_SEED: usize = 260;
    let mut total_ops = 0usize;
    let mut accepted_mutated = 0usize;

    for seed in 1..=SEEDS {
        let mut rng = XorShift64(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0xd1b5_4a32_d192_ed03);
        let mut ops = Vec::with_capacity(OPS_PER_SEED);
        for _ in 0..OPS_PER_SEED {
            let op = match rng.next_usize(8) {
                0 => FuzzOp::RoundTripValidVector {
                    vector_idx: rng.next_usize(valid_hexes.len()),
                },
                1 => FuzzOp::MutateValidVector {
                    vector_idx: rng.next_usize(valid_hexes.len()),
                    byte_pos: rng.next_usize(256),
                    xor_mask: (rng.next_u64() as u8) | 1,
                },
                2 => FuzzOp::TruncateValidVector {
                    vector_idx: rng.next_usize(valid_hexes.len()),
                    keep_len: rng.next_usize(200),
                },
                3 => FuzzOp::AppendGarbage {
                    vector_idx: rng.next_usize(valid_hexes.len()),
                    extra: vec![(rng.next_u64() as u8), (rng.next_u64() >> 8) as u8],
                },
                4 => FuzzOp::WrongProtocolHello {
                    protocol: match rng.next_usize(5) {
                        0 => 0,
                        1 => 5,
                        2 => 7,
                        3 => 99,
                        _ => 1_000_000,
                    },
                },
                5 => FuzzOp::DeflateInflatePart {
                    payload_len: rng.next_usize(512),
                    seed_byte: rng.next_u64() as u8,
                },
                6 => FuzzOp::BridgeRoundTrip {
                    kind_idx: rng.next_usize(4),
                    text_len: rng.next_usize(128),
                },
                _ => {
                    let len = rng.next_usize(48);
                    let mut bytes = Vec::with_capacity(len);
                    for _ in 0..len {
                        bytes.push(rng.next_u64() as u8);
                    }
                    FuzzOp::RandomArbitraryBytes { bytes }
                }
            };
            if let FuzzOp::MutateValidVector {
                vector_idx,
                byte_pos,
                xor_mask,
            } = &op
            {
                let mut raw = valid_hexes[*vector_idx % valid_hexes.len()].clone();
                let i = *byte_pos % raw.len();
                raw[i] ^= *xor_mask;
                if decode_frame(&raw).is_ok() {
                    accepted_mutated += 1;
                }
            }
            if let Err(err) = check_fuzz_op(&op, &valid_hexes) {
                ops.push(op);
                let shrunk = shrink_failing_sequence(&ops, &valid_hexes);
                panic!(
                    "fuzz invariant violated on seed {seed}: {err}; shrunk path ({} op): {shrunk:?}",
                    shrunk.len()
                );
            }
            ops.push(op);
            total_ops += 1;
        }
    }

    assert_eq!(total_ops, (SEEDS as usize) * OPS_PER_SEED);
    assert!(total_ops >= 12_500);
    // Keep trace carrier determinism tested as well
    let mut trace = BTreeMap::new();
    trace.insert(
        "traceparent".to_owned(),
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".to_owned(),
    );
    let call_frame = ChordFrame {
        origin: Some(3),
        trace: Some(trace),
        message: ChordMessage::Call(roam_core::wire::CallPayload {
            call: 1,
            hold: 1,
            method: 0,
            args: None,
            segments: None,
            old: false,
        }),
    };
    let encoded = encode_frame(&call_frame).expect("encode traced call");
    assert_eq!(decode_frame(&encoded).expect("decode traced call"), call_frame);
    let _ = accepted_mutated;
}

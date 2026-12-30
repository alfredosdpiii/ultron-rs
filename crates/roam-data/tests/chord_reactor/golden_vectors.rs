//! Golden `d5c6ac06` TypeScript vector verification for fingerprints, `validate_wire_op`, ordered edits,
//! `PendingOps`, and raw-deflate compression bounds.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chord_delta::{
    Op, OrderDirection, OrderedSpec, PendingOps, PendingTake, Seg, apply_immutable, sorted_splices, validate_wire_op,
};
use roam_core::wire::{ChordErrorCode, PartLimits, WirePart};
use roam_data::link::compression::{
    Compression, Inflated, RawDeflateCompression, open_part_bytes, open_part_json, origin_part_value,
};
use roam_data::reactor::{ContractDeclaration, ContractKind};
use roam_data::schema::hash64;
use serde_json::{Value, json};

const VECTORS_JSON: &str = include_str!("../../testdata/chord_d5c6ac06_vectors.json");

pub fn verify_d5c6ac06_golden_vectors() {
    let root: Value = serde_json::from_str(VECTORS_JSON).expect("valid golden JSON");
    assert_eq!(root["sourceCommit"].as_str(), Some("d5c6ac06"));
    assert_eq!(root["normalFormVersion"].as_u64(), Some(2));
    assert_eq!(hash64("hello"), root["hash64Hello"].as_str().expect("hash64Hello"));

    verify_fingerprints(root["fingerprints"].as_array().expect("fingerprints array"));
    verify_validate_wire_ops(root["validateWire"].as_array().expect("validateWire array"));
    verify_ordered_splices(root["orderedCases"].as_array().expect("orderedCases array"));
    verify_pending_ops(&root["pending"]);
    verify_compression_vectors(&root["compression"]);
}

fn verify_fingerprints(cases: &[Value]) {
    assert_eq!(cases.len(), 4);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let version = case["version"].as_u64().expect("version");
        let params = case["paramsNormal"].clone();
        let mut decl = match case["kind"].as_str().expect("kind") {
            "remote" => ContractDeclaration::remote(name, version, params),
            "local" => ContractDeclaration::local(name, version, params),
            other => panic!("unexpected contract kind {other}"),
        };
        if let Some(states) = case["stateSchemas"].as_object() {
            for (m, info) in states {
                let schema = info["normal"].clone();
                if info["followed"].as_bool().unwrap_or(false) {
                    decl = decl.with_followed_state(m, schema, Value::Null);
                } else {
                    decl = decl.with_state(m, schema, Value::Null);
                }
            }
        }
        if let Some(methods) = case["methodSchemas"].as_object() {
            for (m, info) in methods {
                decl = decl.with_method(m, info["args"].clone(), info["result"].clone());
            }
        }
        if let Some(events) = case["eventSchemas"].as_object() {
            for (m, schema) in events {
                decl = decl.with_event(m, schema.clone());
            }
        }
        if let Some(ordered_map) = case["orderedSchemas"].as_object() {
            for (m, info) in ordered_map {
                let key = to_strings(info["key"].as_array().expect("key"));
                let order = to_strings(info["order"].as_array().expect("order"));
                let dir = match info["direction"].as_str().expect("direction") {
                    "asc" => OrderDirection::Asc,
                    "desc" => OrderDirection::Desc,
                    other => panic!("unexpected dir {other}"),
                };
                decl = decl.with_ordered(m, info["item"].clone(), OrderedSpec::new(key, order, dir), vec![]);
            }
        }
        if let Some(ticks) = case["ticks"].as_array() {
            for tick in ticks {
                let tname = tick["name"].as_str().expect("tick name");
                let gives = to_strings(tick["gives"].as_array().expect("gives"));
                decl = decl.with_tick(tname, gives);
            }
        }
        let expected_fp = case["fingerprint"].as_str().expect("fingerprint");
        assert_eq!(
            decl.fingerprint(),
            expected_fp,
            "contract {name} fingerprint must match d5c6ac06 golden vector (kind={:?})",
            ContractKind::Remote
        );
    }
}

fn verify_validate_wire_ops(cases: &[Value]) {
    assert!(cases.len() >= 30);
    for case in cases {
        let op = &case["op"];
        let want_ok = case["ok"].as_bool().expect("ok");
        let res = validate_wire_op(op);
        assert_eq!(res.is_ok(), want_ok, "validate_wire_op({op}) mismatch: {res:?}");
        if let Err(err) = res {
            let want_name = case["errorName"].as_str().expect("errorName");
            assert_eq!(err.name(), want_name, "error name mismatch for {op}: {err}");
        }
    }
}

fn verify_ordered_splices(cases: &[Value]) {
    assert_eq!(cases.len(), 4);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let key = to_strings(case["key"].as_array().expect("key"));
        let order = to_strings(case["order"].as_array().expect("order"));
        let dir = if case["direction"].as_str() == Some("desc") {
            OrderDirection::Desc
        } else {
            OrderDirection::Asc
        };
        let spec = OrderedSpec::new(key, order, dir);
        let before = case["before"].as_array().expect("before");
        let after = case["after"].as_array().expect("after");
        let ops = sorted_splices(before, after, &spec);
        let ops_json: Vec<Value> = ops.iter().map(Op::to_json).collect();
        assert_eq!(
            Value::Array(ops_json),
            case["expectedOps"],
            "sorted_splices ops mismatch for {name}"
        );
        let replayed = apply_immutable(&Value::Array(before.clone()), &ops).expect("apply sorted_splices");
        assert_eq!(replayed, case["expectedReplayed"], "replay mismatch for {name}");
    }
}

fn verify_pending_ops(pending: &Value) {
    let mut p1 = PendingOps::new();
    p1.push(&[Op::Append(vec![Seg::Key("log".into())], "hello ".into())]);
    p1.push(&[Op::Append(vec![Seg::Key("log".into())], "world".into())]);
    p1.push(&[Op::Set(vec![Seg::Key("count".into())], json!(1))]);
    p1.push(&[Op::Set(vec![Seg::Key("count".into())], json!(2))]);
    let PendingTake::Ops(folded) = p1.take() else {
        panic!("expected folded ops");
    };
    let folded_json: Vec<Value> = folded.iter().map(Op::to_json).collect();
    assert_eq!(Value::Array(folded_json), pending["fold"]["ops"]);

    let mut p2 = PendingOps::new();
    p2.push(&[Op::Set(vec![Seg::Key("title".into())], json!("hi"))]);
    p2.push(&[Op::Append(vec![Seg::Key("title".into())], "!".into())]);
    let PendingTake::Ops(sa) = p2.take() else {
        panic!("expected set+append folded");
    };
    let sa_json: Vec<Value> = sa.iter().map(Op::to_json).collect();
    assert_eq!(Value::Array(sa_json), pending["setAppend"]["ops"]);

    let mut p3 = PendingOps::new();
    for i in 0..10_005 {
        p3.push(&[Op::Set(vec![Seg::Key(format!("k{i}"))], json!(i))]);
    }
    assert_eq!(p3.take(), PendingTake::Replace);
    assert_eq!(pending["overflow"]["kind"].as_str(), Some("replace"));
}

fn verify_compression_vectors(comp_vec: &Value) {
    let comp = RawDeflateCompression;
    let plain = comp_vec["plainText"].as_str().expect("plainText");
    let ts_deflated = BASE64_STANDARD
        .decode(comp_vec["deflatedBase64"].as_str().expect("deflatedBase64"))
        .expect("base64");

    // Rust inflates Node d5c6ac06 raw-deflate payload losslessly.
    let inflated = comp.inflate_raw(&ts_deflated, plain.len() + 64);
    assert_eq!(inflated, Inflated::Bytes(plain.as_bytes().to_vec()));

    // Bounded inflate rejects deflate bombs without allocating unbounded output.
    let too_large = comp.inflate_raw(&ts_deflated, 128);
    assert_eq!(too_large, Inflated::TooLarge);
    let err = open_part_bytes(
        &WirePart::Deflated(ts_deflated),
        PartLimits {
            wire: 1024 * 1024,
            decoded: 128,
        },
        &comp,
    )
    .expect_err("must reject decoded overflow");
    assert_eq!(err.code, ChordErrorCode::TooLarge);

    // Corrupt raw-deflate bytes return Inflated::Corrupt and ChordErrorCode::Invalid.
    let corrupt_bytes = vec![0xff, 0x00, 0xab, 0xcd, 0xef];
    assert!(matches!(comp.inflate_raw(&corrupt_bytes, 1024), Inflated::Corrupt(_)));
    let corrupt_err = open_part_json(&WirePart::Deflated(corrupt_bytes), PartLimits::default(), &comp)
        .expect_err("corrupt deflate must fail");
    assert_eq!(corrupt_err.code, ChordErrorCode::Invalid);

    // origin_part_value compresses payloads > 16 KiB and roundtrips through open_part_json.
    let val: Value = serde_json::from_str(plain).expect("json");
    let part = origin_part_value(&val, Some(&comp)).expect("origin_part_value");
    assert!(part.is_deflated(), "payload > 16 KiB should compress");
    assert_eq!(open_part_json(&part, PartLimits::default(), &comp).expect("open"), val);
}

fn to_strings(arr: &[Value]) -> Vec<String> {
    arr.iter().map(|v| v.as_str().expect("string").to_owned()).collect()
}

//! Replays `fixtures/daemon.json` (recorded by `fixtures/generate.mjs` from the TypeScript sources).

use crate::common::JsonExt;
use chord_delta::{Encoder, Op};
use ultron_json::JsonValue as Value;
use std::path::Path;

fn fixture() -> Value {
    ultron_json::parse(include_str!("../fixtures/daemon.json")).unwrap()
}

#[test]
fn daemon_diff_revisions_matches_chord() {
    for case in fixture().at("diffs").as_array().unwrap() {
        let name = case.at("name").as_str().unwrap();
        let ops = chord_delta::diff_revisions(case.at("before"), case.at("after"));
        let json: Vec<Value> = ops.iter().map(Op::to_json).collect();
        assert_eq!(&Value::Array(json), case.at("ops"), "{name} ops");
        let wire = Encoder::default().encode(&ops);
        assert_eq!(&Value::Array(wire), case.at("wire"), "{name} wire");
        let applied = chord_delta::apply(case.at("before").clone(), ops).unwrap();
        assert_eq!(&applied, case.at("after"), "{name} applies");
    }
}

#[test]
fn daemon_fallback_server_id_matches_typescript() {
    for case in fixture().at("fallbacks").as_array().unwrap() {
        let id = case.at("id").as_str().unwrap();
        let fallback = daemon::paths::fallback_server_id(id);
        assert_eq!(fallback, case.at("fallback").as_str().unwrap(), "{id}");
        assert!(protocol::is_server_id(&fallback));
    }
}

#[test]
fn daemon_control_lines_match_encode_control_line() {
    for case in fixture().at("control").as_array().unwrap() {
        let line = daemon::control::encode_control_line(case.at("message")).unwrap();
        assert_eq!(line, case.at("line").as_str().unwrap());
    }
}

#[test]
fn daemon_project_instance_directories_follow_the_naming_rule() {
    for case in fixture().at("projects").as_array().unwrap() {
        let root = case.at("root").as_str().unwrap();
        let dir = daemon::instance::project_dir(Path::new("/home/u"), Path::new(root));
        assert_eq!(dir.display().to_string(), case.at("dir").as_str().unwrap(), "{root}");
    }
}

#[test]
fn daemon_wire_encoder_resets_on_snapshot_and_interns_paths() {
    // The server encodes each subscription's snapshot then its updates with one encoder per state member.
    let mut encoder = daemon::chord::WireEncoder::default();
    let snapshot = json!({"serviceId": "s", "mode": "singleton", "instances": [{"members": [
        {"name": "m", "kind": "method"}, {"name": "state", "kind": "state", "sequence": 1, "ops": [["r", {"a": {"b": 1}}]]}]}]});
    assert_eq!(encoder.encode_snapshot(&snapshot).unwrap(), snapshot);
    let update = |ops: Value| json!({"type": "state", "member": "state", "sequence": 2, "ops": ops});
    let first = encoder
        .encode_update(&update(json!([["s", ["a", "b"], 2]])))
        .unwrap();
    assert_eq!(first.at("ops"), &json!([["s", ["a", "b"], 2]]));
    let second = encoder
        .encode_update(&update(json!([["s", ["a", "b"], 3]])))
        .unwrap();
    assert_eq!(second.at("ops"), &json!([["#", 0, ["a", "b"]], ["s", 0, 3]]));
}

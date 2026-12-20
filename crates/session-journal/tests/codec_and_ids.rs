//! The JavaScript semantics the journal shares with the workspace through `jsrt`.

use crate::common::TempDir;
use session_journal::codec::parse_transaction;
use session_journal::{Clock, SystemClock};
use ultron_json::{JsonValue as Value, json_object};

#[test]
fn ids_share_process_uuidv7_sequence() {
    let mut ids = Vec::new();
    for _ in 0..64 {
        ids.push(jsrt::random::uuid_v7(jsrt::date::now_ms()));
        ids.push(SystemClock.next_id());
    }
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "{ids:?}");
}

#[test]
fn write_kind_errors_print_js_string() {
    let error = |kind: Value| {
        let line = json_object!("seq" => 1, "kind" => kind).to_string();
        parse_transaction(&line).unwrap_err()
    };
    assert_eq!(
        error(Value::Array(vec![Value::from(1), Value::from(2)])),
        "Invalid JSONL write kind: 1,2"
    );
    assert_eq!(
        error(Value::Array(vec![Value::from(1), Value::Null])),
        "Invalid JSONL write kind: 1,"
    );
    assert_eq!(error(Value::from(1.5)), "Invalid JSONL write kind: 1.5");
}

#[test]
fn mtime_ms_negative_before_epoch() {
    let dir = TempDir::new("mtime-neg");
    let path = dir.path().join("old.jsonl");
    std::fs::write(&path, "").unwrap();
    let at = std::time::UNIX_EPOCH - std::time::Duration::from_millis(1500);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(at)
        .unwrap();
    assert_eq!(session_journal::io::mtime_ms(&path), Some(-1500.0));
}

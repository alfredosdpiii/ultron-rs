//! Payload checks that follow JavaScript's number rules.

use crate::common::{field, json_obj, tempdir};
use host::{AllowAll, Host};
use kernel::{HostHandler, Signal};
use ultron_json::JsonValue;

fn call(host: &Host, kind: &str, payload: JsonValue) -> Result<JsonValue, String> {
    let JsonValue::Object(payload) = payload else {
        unreachable!()
    };
    host.handle(kind, payload, &Signal::new())
}

#[test]
fn shell_read_cursor_safe_integer() {
    let tmp = tempdir();
    let dir = std::fs::canonicalize(tmp.path()).unwrap();
    let host = Host::new(&dir, dir.join(".jobs"), &dir, Box::new(AllowAll));
    let started = call(
        &host,
        "shell.run",
        json_obj([
            ("command", JsonValue::from("true")),
            ("yield_after", JsonValue::from(0)),
        ]),
    )
    .unwrap();
    let id = field(&started, "id").clone();
    for cursor in [JsonValue::from(1u64 << 60), JsonValue::from(u64::MAX)] {
        let read = call(
            &host,
            "shell.read",
            json_obj([("id", id.clone()), ("cursor", cursor)]),
        );
        assert_eq!(read, Err("cursor must be a non-negative integer".into()));
    }
    assert!(call(
        &host,
        "shell.read",
        json_obj([("id", id), ("cursor", JsonValue::from(0))])
    )
    .is_ok());
}

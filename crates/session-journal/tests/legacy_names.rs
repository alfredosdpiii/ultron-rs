//! Sessions written with `pi.*` namespaces and durable kinds open unchanged and read as `ultron.*`.

use crate::common::TempDir;
use session_journal::codec::rename_legacy;
use session_journal::{SessionRepo, TestClock, Write};
use ultron_json::{JsonValue as Value, json_object};

#[test]
fn reads_pi_named_session_as_ultron() {
    let dir = TempDir::new("legacy-names");
    let repo = SessionRepo::new(dir.path(), TestClock::shared(1_790_000_000_000, 1));
    let mut session = repo.create("/work", None, None).unwrap();
    session
        .commit(&[Write::set("ultron.session.name", "", Value::from("old work"))])
        .unwrap();
    let metadata = session.metadata().clone();
    drop(session);
    let old = std::fs::read_to_string(&metadata.path)
        .unwrap()
        .replace("\"ultron.", "\"pi.");
    assert!(old.contains("\"pi.session.name\""));
    std::fs::write(&metadata.path, &old).unwrap();

    let reopened = repo.open(&metadata).unwrap();
    assert_eq!(
        reopened.value("ultron.session.name", ""),
        Some(&Value::from("old work"))
    );
    assert_eq!(reopened.name().as_deref(), Some("old work"));
    assert_eq!(
        std::fs::read_to_string(&metadata.path).unwrap(),
        old,
        "the file was rewritten"
    );
}

#[test]
fn renames_durable_entry_and_doc_kinds() {
    let mut write = json_object!(
        "kind" => "list",
        "namespace" => "ultron.module",
        "key" => "durable",
        "value" => json_object!(
            "writes" => Value::Array(vec![
                json_object!("type" => "entry", "value" => json_object!("kind" => "pi.assistant")),
                json_object!("type" => "document.create", "record" => json_object!("kind" => "pi.live")),
                json_object!("type" => "entry", "value" => json_object!("kind" => "test.other")),
            ]),
        ),
    );
    rename_legacy(&mut write);
    let writes = write.get("value").unwrap().get("writes").unwrap();
    assert_eq!(
        writes.get_index(0).unwrap().get("value").unwrap().get("kind"),
        Some(&Value::from("ultron.assistant"))
    );
    assert_eq!(
        writes.get_index(1).unwrap().get("record").unwrap().get("kind"),
        Some(&Value::from("ultron.live"))
    );
    assert_eq!(
        writes.get_index(2).unwrap().get("value").unwrap().get("kind"),
        Some(&Value::from("test.other"))
    );
}

//! Verifies `kernel::ops::OPS` matches every `bridge.request(...)` call in Python clients.

use std::collections::BTreeSet;
use std::path::Path;

use ultron_json::{JsonMap, JsonValue};

use crate::common::rlm_dir;

fn clients() -> JsonMap {
    let rlm = rlm_dir();
    let mut sources: Vec<_> = std::fs::read_dir(&rlm)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "py"))
        .collect();
    sources.sort();

    let python = kernel::env::python(|name| std::env::var(name).ok());
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ops_clients.py");
    let output = std::process::Command::new(python)
        .args(["-I", "-W", "ignore"])
        .arg(script)
        .args(&sources)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    ultron_json::parse(&text)
        .unwrap()
        .as_object()
        .unwrap()
        .clone()
}

fn names(value: Option<&JsonValue>) -> BTreeSet<String> {
    value
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .map(|key| key.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn ops_table_covers_python_clients() {
    let clients = clients();
    let mut problems = Vec::new();
    for (name, sent) in &clients {
        let sites = sent.get("sites").unwrap();
        let Some(op) = kernel::ops::find(name) else {
            problems.push(format!("{name} ({sites}) is not in kernel::ops::OPS"));
            continue;
        };
        let payload: BTreeSet<String> = op.payload.iter().map(|s| (*s).to_string()).collect();
        let extra_in: Vec<String> = names(sent.get("payload"))
            .difference(&payload)
            .cloned()
            .collect();
        if !extra_in.is_empty() {
            problems.push(format!(
                "{name} ({sites}) sends payload keys outside its row: {extra_in:?}"
            ));
        }
        let reply: BTreeSet<String> = op.reply.iter().map(|s| (*s).to_string()).collect();
        let extra_out: Vec<String> = names(sent.get("reply"))
            .difference(&reply)
            .cloned()
            .collect();
        if !extra_out.is_empty() {
            problems.push(format!(
                "{name} ({sites}) reads reply keys outside its row: {extra_out:?}"
            ));
        }
    }
    for op in kernel::ops::OPS {
        if !clients.contains_key(op.name) {
            problems.push(format!("{} ({}) has no Python client", op.name, op.owner));
        }
    }
    let mut seen = BTreeSet::new();
    for op in kernel::ops::OPS {
        if !seen.insert(op.name) {
            problems.push(format!("{} is in kernel::ops::OPS twice", op.name));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

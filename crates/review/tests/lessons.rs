//! `HindsightLessons` replayed against the fake Hindsight server: the requests autoreview's lessons make must equal
//! TypeScript's (the `lessons` section of crates/hindsight/fixtures/exchanges.json, recorded by its generate.mjs).

use crate::common::JsonIndexExt;
use crate::hindsight_common::{FakeHindsight, Normalizer, closed_port, fill, fixture, strings};
use review::ledger::{Fate, Lesson};
use review::lessons::HindsightLessons;
use std::path::Path;
use std::process::Command;

#[test]
fn review_lessons_match_typescript() {
    let fixture = fixture();
    let expected = &fixture.k("lessons");
    let transport = strings(&fixture.k("transportHeaders"));
    let server = FakeHindsight::start();
    let closed = closed_port();
    server.reset();
    let normalizer = Normalizer::new(server.port, closed);
    let fates: Vec<Fate> = ultron_json::JsonDecode::from_json(expected.get("fates").unwrap()).unwrap();
    let lessons: Vec<Lesson> = expected.k("lessons")
        .as_array()
        .unwrap()
        .iter()
        .map(|l| Lesson {
            category: l.k("category").as_str().unwrap().into(),
            kind: l.k("kind").as_str().unwrap().into(),
            accepted: l.k("accepted").as_u64().unwrap() as u32,
            rejected: l.k("rejected").as_u64().unwrap() as u32,
            lowered: l.k("lowered").as_bool().unwrap(),
        })
        .collect();
    let mut cases = Vec::new();
    for case in expected.k("cases").as_array().unwrap() {
        let base = fill(&case.k("baseUrl"), &server.base(), closed);
        let memory = HindsightLessons::new(base.as_str().unwrap(), Box::new(|| 1_760_000_000_000), None).unwrap();
        let mut record = json!({"name": case.k("name"), "baseUrl": case.k("baseUrl"), "repo": case.k("repo")});
        if let Err(error) = memory.retain(case.k("repo").as_str().unwrap(), &fates, &lessons) {
            use crate::common::JsonIndexExt;
            record.set("error", json!(error.code.as_str()));
            // What the reviewer logs: the error's message.
            assert_eq!(
                error.to_string(),
                format!("Memory operation did not complete ({})", error.code)
            );
        }
        cases.push(record);
    }
    let record = normalizer.apply(&json!({"cases": cases, "requests": server.requests(&transport)}));
    assert_eq!(record.k("cases"), expected.k("cases"));
    assert_eq!(record.k("requests"), expected.k("requests"));
}

/// Review recall reads project memory through `memory.prepare`, whatever backend serves it, and its block names no
/// backend: a memory-log profile must not be told its recall came from memorantado.
#[test]
fn review_recalled_project_memory_names_no_backend() {
    let rlm = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../repo/packages/coding-agent/src/ultron/rlm");
    let script = format!(
        "import sys, json, asyncio\nsys.path.insert(0, {rlm:?})\n\
         import review_api_inventories as inv\nfrom review_api_types import FileDiff\n\
         class Rlm:\n    async def host_request(self, kind, payload):\n\
         \x20       assert kind == 'memory.prepare', kind\n\
         \x20       return {{'results': [{{'text': 'Bracket the pkill pattern'}}]}}\n\
         files = [FileDiff(path='scripts/run.sh')]\n\
         items = asyncio.run(inv.recall_project_memory_items(Rlm(), files))\n\
         block = asyncio.run(inv.recall_project_memory(Rlm(), files))\n\
         print(json.dumps({{'items': items, 'block': block, 'old': [hasattr(inv, n) for n in ('recall_memorantado', 'recall_memorantado_items')]}}))",
        rlm = rlm.display().to_string(),
    );
    let python = kernel::env::python(|name| std::env::var(name).ok());
    let output = Command::new(python)
        .arg("-I")
        .arg("-c")
        .arg(script)
        .output()
        .expect("python runs");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let got: ultron_json::JsonValue = ultron_json::parse(&String::from_utf8_lossy(&output.stdout)).expect("json");
    assert_eq!(
        got,
        json!({
            "items": ["Bracket the pkill pattern"],
            "block": "Project memory recalled (pitfalls, invariants, conventions):\n- Bracket the pkill pattern",
            "old": [false, false],
        })
    );
}

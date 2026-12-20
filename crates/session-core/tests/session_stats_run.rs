//! Replays fixtures/session_stats_run.json (fixtures/generate-session-stats-run.mjs, the TypeScript session worker in
//! RPC mode): one root turn whose cells print, run a shell command that writes a file, raise, mask a secret and
//! write through `write()` leaves the same runtime counters in the session file (`ultron.module/stats`): cells, the
//! APIs they name, the kernels' host requests, masked secrets and Loki's checks (times zeroed on both sides).

use crate::common::JsonExt;
use crate::p_session_support;

use p_session_support::{Setup, actor, in_order, text, tool, tool_results};
use ultron_json::JsonValue as Value;
use std::sync::LazyLock;

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| ultron_json::from_json_str(include_str!("../fixtures/session_stats_run.json")).expect("fixture parses"));

/// The last stored stats document, normalized as the generator normalizes it.
fn stored_stats(writes: &[Value]) -> Value {
    let mut stats = writes
        .iter()
        .rev()
        .find(|w| w.at("kind").as_str() == Some("value") && w.at("namespace").as_str() == Some("ultron.module") && w.at("key").as_str() == Some("stats") && w.at("op").as_str() == Some("set"))
        .map(|w| w.at("value").clone())
        .expect("the session file holds the counters");
    stats.set("since", 0.into());
    stats.set("updatedAt", 0.into());
    for (_, guard) in stats.get_mut("guards").unwrap().as_object_mut().unwrap().iter_mut() {
        guard.set("ms", 0.into());
    }
    stats
}

#[test]
fn session_core_session_stats_of_a_run_match_typescript() {
    let cells: Vec<&str> = FIXTURE.at("cells")
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    let mut replies: Vec<String> = cells
        .iter()
        .enumerate()
        .map(|(i, code)| tool(&format!("toolu_{}", i + 1), code))
        .collect();
    replies.push(text("done"));
    let a = actor(in_order(replies), Setup::default());
    let end = a.prompt("count");
    assert!(end.at("error").is_null(), "{end}");
    // The cells did what the recorded ones did.
    let requests = a.requests();
    assert_eq!(
        Value::Array(tool_results(requests.last().unwrap())),
        *FIXTURE.at("toolResults")
    );
    assert_eq!(&stored_stats(&a.writes()), FIXTURE.at("stats"));
}

//! Guard statistics in `rlm.pool` (session-worker.ts `poolStats`: `guards: fileHooks.stats()`): TypeScript has one
//! set of file hooks for the whole session, so a worktree subagent's checks count with the root's. In Rust each
//! worktree subagent has a host (and file hooks) of its own; the pool reports the sum, also after the subagent's
//! lane is gone, and a cell's own `rlm.pool` request carries the same guards as the inspected pool.

use crate::common::JsonExt;
use crate::p_session_support;

use p_session_support::{Setup, actor, text, tool};
use ultron_json::{JsonValue as Value};
use session_core::core::Op;
use std::sync::{Arc, Mutex};

const POOL_CELL: &str =
    "p = await rlm.host_request('rlm.pool', {})\nprint([(g['name'], g['checks'], g['blocked']) for g in p['guards']])";

/// The first user text that is not a clock line (root and subagent lanes open with one, clock-context.ts).
fn first_user_text(body: &Value) -> String {
    body.at("messages")
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| match m.at("content") {
            Value::String(text) => text.clone(),
            content => content.idx(0).at("text").as_str().unwrap_or_default().to_string(),
        })
        .find(|text| !text.starts_with("[clock] "))
        .unwrap_or_default()
}

fn git(cwd: &std::path::Path, home: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn tool_result(body: &Value, id: &str) -> Option<String> {
    body.at("messages").as_array()?.iter().find_map(|m| {
        m.at("content").as_array()?.iter().find_map(|b| {
            (b.at("type").as_str() == Some("tool_result") && b.at("tool_use_id").as_str() == Some(id)).then(|| match b.at("content") {
                Value::String(text) => text.clone(),
                other => other.idx(0).at("text").as_str().unwrap_or_default().to_string(),
            })
        })
    })
}

fn init_repo(cwd: &std::path::Path, home: &std::path::Path) {
    git(cwd, home, &["init", "-q"]);
    std::fs::write(cwd.join("README.md"), "repo\n").unwrap();
    git(cwd, home, &["add", "README.md"]);
    git(
        cwd,
        home,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );
}

fn script_pair(parent: Vec<String>, child: Vec<String>) -> p_session_support::Script {
    let counters = Arc::new(Mutex::new((0usize, 0usize)));
    Box::new(move |body: &Value, _| {
        let mut counters = counters.lock().unwrap();
        if first_user_text(body).contains("look around") {
            counters.1 += 1;
            child.get(counters.1 - 1).cloned().unwrap_or_else(|| text("(no more)"))
        } else {
            counters.0 += 1;
            parent.get(counters.0 - 1).cloned().unwrap_or_else(|| text("(no more)"))
        }
    })
}

#[test]
fn session_core_pool_guards_add_worktree_subagents_and_reach_the_cell() {
    let parent = vec![
        tool("toolu_root_write", "print(await write('root.md', 'root'))"),
        tool(
            "toolu_spawn",
            "h = await rlm.spawn('look around', name='scout', worktree=True)\nprint('spawned')",
        ),
        text("waiting"),
        tool("toolu_pool", POOL_CELL),
        tool(
            "toolu_merge",
            "print([r['status'] for r in (await rlm.merge([h]))['results']])",
        ),
        text("parent done"),
    ];
    let child = vec![
        tool("toolu_child_write", "print(await write('child.md', 'child'))"),
        text("child done"),
    ];
    let a = actor(script_pair(parent, child), Setup::default());
    init_repo(&a.cwd, &a.root);
    let end = a.prompt("go");
    assert!(end.at("error").is_null(), "{end}");
    // The subagent's end re-invokes the root, whose next turn asks for the pool from its cell.
    let asked = a.requests.wait("the root's pool cell", |requests| {
        requests.iter().find_map(|r| tool_result(r, "toolu_pool"))
    });
    // Each write was checked by Loki: the root's in the session's host, the subagent's in its worktree's.
    assert_eq!(asked, "[('Loki', 2, 0)]");
    let inspected = a
        .call(Op::Inspect {
            request: "rlm.pool".into(),
            payload: json!({}),
        })
        .unwrap()
        .unwrap();
    let guards = inspected.at("guards").as_array().expect("the inspected pool has guards");
    assert_eq!(guards.len(), 1, "{inspected}");
    assert_eq!(
        (guards[0].at("name"), guards[0].at("checks"), guards[0].at("blocked")),
        (&json!("Loki"), &json!(2), &json!(0))
    );
    // The merge and the subagent's model are in the session's counters (`onMerge`, `childModel`).
    let merged = a.requests.wait("the root's merge", |requests| {
        requests.iter().find_map(|r| tool_result(r, "toolu_merge"))
    });
    assert_eq!(merged, "['merged']");
    a.call(Op::Describe).unwrap();
    let stats = a
        .writes()
        .iter()
        .rev()
        .find(|w| w.at("namespace").as_str() == Some("ultron.module") && w.at("key").as_str() == Some("stats") && w.at("op").as_str() == Some("set"))
        .map(|w| w.at("value").clone())
        .unwrap();
    let values = |key: &str| stats.at(key).as_object().unwrap().values().cloned().collect::<Vec<_>>();
    assert_eq!(values("merges"), [json!("merged")], "{stats}");
    assert_eq!(values("childModels"), [json!("anthropic/claude-sonnet-4-5")], "{stats}");
    assert_eq!(
        stats.at("merges").as_object().unwrap().keys().collect::<Vec<_>>(),
        stats.at("childModels").as_object().unwrap().keys().collect::<Vec<_>>()
    );
    assert_eq!(stats.at("guards").at("Loki").at("checks").as_u64(), Some(2), "{stats}");
    assert_eq!(stats.at("cells").at("subagents").at("count").as_u64(), Some(1), "{stats}");
}

#[test]
fn session_core_pool_guards_merge_loki_by_name_when_orchestrator_is_enabled() {
    let parent = vec![
        tool(
            "toolu_root_write",
            "print(await write('.ultron/workstream/plan.md', 'plan'))",
        ),
        tool(
            "toolu_spawn",
            "h = await rlm.spawn('look around', name='scout', worktree=True)\nprint('spawned')",
        ),
        text("waiting"),
        tool("toolu_pool", POOL_CELL),
        text("parent done"),
    ];
    let child = vec![
        tool("toolu_child_write", "print(await write('child.md', 'child'))"),
        text("child done"),
    ];
    let a = actor(
        script_pair(parent, child),
        Setup {
            settings: Some(json!({ "orchestrator": true })),
            ..Setup::default()
        },
    );
    init_repo(&a.cwd, &a.root);
    let end = a.prompt("go");
    assert!(end.at("error").is_null(), "{end}");
    let asked = a.requests.wait("the root's pool cell", |requests| {
        requests.iter().find_map(|r| tool_result(r, "toolu_pool"))
    });
    assert_eq!(asked, "[('Orchestrator', 1, 0), ('Loki', 2, 0)]");
    let inspected = a
        .call(Op::Inspect {
            request: "rlm.pool".into(),
            payload: json!({}),
        })
        .unwrap()
        .unwrap();
    let guards = inspected.at("guards").as_array().expect("the inspected pool has guards");
    assert_eq!(guards.len(), 2, "{inspected}");
    assert_eq!(
        (guards[0].at("name"), guards[0].at("checks"), guards[0].at("blocked")),
        (&json!("Orchestrator"), &json!(1), &json!(0))
    );
    assert_eq!(
        (guards[1].at("name"), guards[1].at("checks"), guards[1].at("blocked")),
        (&json!("Loki"), &json!(2), &json!(0))
    );
}

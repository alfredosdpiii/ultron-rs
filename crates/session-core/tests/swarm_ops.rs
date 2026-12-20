//! The REPL's shared world (`swarm_api.py`: `swarm`, `board`, `notes`, `rlm.spawn(..., keep=True)`, `rlm.ask`) works
//! in the product's session: the root's cells reach the durable runtime's records (`harness::chat::host_ops`) as the
//! root conversation (`root`), and a persistent child answers its first prompt, then a follow-up through its inbox.

use crate::common::JsonExt;
use crate::p_session_support;

use p_session_support::{Script, Setup, actor, text, tool};
use ultron_json::{JsonValue as Value};

fn run_prompt_output(prompt: &str, script: Script) -> String {
    let a = actor(script, Setup::default());
    let ended = a.prompt(prompt);
    assert_eq!(ended.at("error"), &Value::Null, "{ended}");
    a.requests()
        .iter()
        .flat_map(p_session_support::tool_results)
        .map(|r| match r {
            Value::String(text) => text,
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn line_json(output: &str, prefix: &str) -> Value {
    let found = output
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{prefix} ")))
        .unwrap_or_else(|| panic!("no {prefix} line in {output}"));
    ultron_json::from_json_str(found).unwrap()
}

fn root_and_child_script(
    root_prompt: &'static str,
    root_code: String,
    root_done: &'static str,
    child_reply: impl Fn(&str) -> String + Send + 'static,
) -> Script {
    Box::new(move |body: &Value, _| {
        let messages = body.at("messages").to_string();
        if messages.contains(root_prompt) {
            if messages.contains("tool_result") {
                text(root_done)
            } else {
                tool("toolu_root", &root_code)
            }
        } else {
            child_reply(&messages)
        }
    })
}

#[test]
fn session_core_swarm_board_notes_and_persistent_children_work_from_the_root_repl() {
    let code = [
        "import json",
        "print('append', json.dumps(await notes.append('first line')))",
        "print('read', json.dumps(await notes.read()))",
        "t = await board.add('task one')",
        "print('claim', json.dumps(await board.claim(t['id'])))",
        "print('list', json.dumps([(x['title'], x['status'], x.get('owner')) for x in await board.list()]))",
        "print('agents', json.dumps(sorted(await swarm.agents())))",
        "print('send', json.dumps(await swarm.send('root', 'hello me')))",
        "print('inbox', json.dumps([(m['from'], m['text']) for m in await swarm.inbox()]))",
        "h = await rlm.spawn('KEEP-CHILD: remember 42', name='keeper', keep=True)",
        "print('collect', json.dumps([r['result'] for r in await rlm.collect([h])]))",
        "print('ask', json.dumps(await rlm.ask(h, 'KEEP-QUESTION: what number?')))",
        "print('registered', json.dumps(sorted(await swarm.agents())))",
    ]
    .join("\n");
    let script = root_and_child_script("swarm test", code, "root done", |messages| {
        if messages.contains("KEEP-QUESTION") {
            text("The number is 42")
        } else {
            text("Remembered 42")
        }
    });
    let output = run_prompt_output("swarm test", script);
    let line = |prefix: &str| line_json(&output, prefix);
    assert_eq!(
        line("read"),
        json!({"text": "[root] first line\n", "version": 1}),
        "{output}"
    );
    assert_eq!(line("claim").at("owner").as_str(), Some("root"), "{output}");
    assert_eq!(line("list"), json!([["task one", "claimed", "root"]]), "{output}");
    assert_eq!(line("inbox"), json!([["root", "hello me"]]), "{output}");
    assert_eq!(
        line("collect"),
        json!([{"status": "succeeded", "verification": "unverified", "value": "Remembered 42"}]),
        "{output}"
    );
    let asked = line("ask");
    assert_eq!(
        (asked.at("status"), asked.at("value")),
        (&json!("succeeded"), &json!("The number is 42")),
        "{output}"
    );
    assert_eq!(line("agents"), json!([]), "{output}");
    assert!(
        line("registered").as_array().unwrap().iter().any(|a| a.as_str() == Some("keeper")),
        "{output}"
    );
}

#[test]
fn session_core_persistent_child_appears_in_unfiltered_results_progress_and_list() {
    let inspect_and_collect = [
        "import json, os",
        "os.mkfifo('builder.gate')",
        "h = await rlm.spawn('BUILDER: compose shader', name='builder', keep=True)",
        "print('bid', json.dumps(h.rlm_child_id))",
        "print('res_run', json.dumps(await rlm.results()))",
        "print('prog_all', json.dumps(await rlm.progress()))",
        "print('prog_one', json.dumps(await rlm.progress([h])))",
        "print('listed', json.dumps(await rlm.list_subagents()))",
        "with open('builder.gate', 'w') as f: f.write('go')",
        "print('collected', json.dumps(await rlm.collect()))",
        "print('res_done', json.dumps(await rlm.results()))",
    ]
    .join("\n");
    let builder_wait = "with open('builder.gate') as f: print('got', f.read())";
    let script = root_and_child_script(
        "inspect persistent",
        inspect_and_collect,
        "all checked",
        move |messages| {
            if messages.contains("tool_result") {
                text("shader complete")
            } else {
                tool("toolu_builder", builder_wait)
            }
        },
    );
    let output = run_prompt_output("inspect persistent", script);
    let line = |prefix: &str| line_json(&output, prefix);
    let bid = line("bid").as_str().unwrap().to_string();
    assert_eq!(line("res_run"), json!({"results": [], "running": [bid]}), "{output}");
    let prog_all = line("prog_all");
    assert_eq!(prog_all.as_array().unwrap().len(), 1, "{output}");
    assert_eq!(
        (prog_all.idx(0).at("id"), prog_all.idx(0).at("name")),
        (&json!(bid), &json!("builder"))
    );
    assert_eq!(*(line("prog_one").idx(0).at("id")), json!(bid), "{output}");
    assert!(
        line("listed")
            .as_array()
            .unwrap()
            .iter()
            .any(|s| *s.at("id") == json!(bid) && *s.at("name") == json!("builder") && *s.at("keep") == json!(true)),
        "{output}"
    );
    assert_eq!(*(line("collected").idx(0).at("result").at("value")), json!("shader complete"),
        "{output}"
    );
    assert_eq!(*(line("res_done").at("running")), json!([]), "{output}");
    assert_eq!(*(line("res_done").at("results").idx(0).at("id")), json!(bid), "{output}");
}

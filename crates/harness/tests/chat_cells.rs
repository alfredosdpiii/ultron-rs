//! The durable REPL cell (`ultron.tool` for the model's one tool): port of upstream Pi Durable
//! `test/harness-tools-recovery.test.ts` and the resolution cases of `test/harness-tools.test.ts` (spec §8.4). A
//! cell's intent (its code, lane and replay policy) is committed before it runs; a cell interrupted after intent is
//! never run again unless both the recorded and the current policy are replay-safe, and the model gets an
//! `interrupted` result with the committed partial output instead. Not ported: environment/cwd reruns, `beforeTool`
//! hooks, and the `afterTools` hook rerun case (no tool hooks in the RLM runtime).

use crate::chat_support;
use crate::support;
use crate::support::JsonAt;

use chat_support::*;
use durable::{EntryRecord, SubmissionStatus, TaskId};
use harness::chat::faux::{message, rlm_call, text_message, tool_call};
use harness::chat::{Replay, SubmissionDraft};
use support::*;
use ultron_json::JsonValue as Value;

const DONE: &str = "done";

fn results(entries: &[EntryRecord]) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| entry.kind == "ultron.tool-result")
        .map(|entry| entry.model.as_ref().unwrap()[0].clone())
        .collect()
}

/// Text items of a result joined with `|` (upstream `text()`).
fn text(result: &Value) -> String {
    result
        .at("content")
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.at("text").as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>()
        .join("|")
}

fn cell_task(chat: &harness::chat::ChatHarness, root: &harness::chat::Conversation) -> TaskId {
    let mut id = None;
    eventually(|| {
        id = live(chat, root.id).at("tools").idx(0).at("taskId").as_u64();
        id.is_some()
    });
    TaskId(id.unwrap())
}

/// Wait until the blocking cell's first output is durable in its slot.
fn started(chat: &harness::chat::ChatHarness, root: &harness::chat::Conversation) {
    eventually(|| live(chat, root.id).at("tools").idx(0).at("details") == &json!({ "run": 1 }));
}

fn blocking(setup: &Setup, code: &str) {
    setup.cells.script(
        code,
        Script {
            blocking: 1,
            ..Script::default()
        },
    );
}

#[test]
fn unsafe_cell_interrupt_returns_partial() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let setup = Setup::new();
        blocking(&setup, "work");
        setup.faux.set_responses(vec![
            rlm_call("work", "c1").into(),
            text_message(DONE).into(),
        ]);
        let (chat, root) = open_chat(storage.clone(), &setup);
        let id = root.submit(SubmissionDraft::input("go")).unwrap().id;
        started(&chat, &root);
        let task = cell_task(&chat, &root);
        chat.close().unwrap();

        let (chat, root) = open_chat(storage.reopen(), &setup);
        assert_matches(
            &js(&chat.get_task(task).unwrap().unwrap().state),
            json!({
                "checkpoint": {
                    "phase": "execute",
                    "arguments": { "code": "work" },
                    "replay": "unsafe"
                }
            }),
        );
        assert_eq!(
            chat.submission(id)
                .unwrap()
                .unwrap()
                .wait(&bg())
                .unwrap()
                .status,
            SubmissionStatus::Done
        );
        assert_eq!(setup.cells.runs(), ["work"]);
        let result = &results(&root.entries().unwrap())[0];
        assert_matches(result, json!({ "isError": true, "details": { "run": 1 } }));
        let restart_msg = concat!(
            "Tool rlm was interrupted by a restart; effect unknown: ",
            "it may have partially run and was not replayed. ",
            "Check what it changed before you run it again"
        );
        assert_eq!(
            text(result),
            format!("run 1\n|<harness>\n[error] {restart_msg}\n</harness>")
        );
        assert_eq!(live(&chat, root.id), json!({}));
        let outcome = js(&chat.get_task(task).unwrap().unwrap().state)
            .at("outcome")
            .clone();
        assert_matches(
            &outcome,
            json!({
                "status": "failed",
                "error": { "message": restart_msg }
            }),
        );
        chat.close().unwrap();
    }
}

#[test]
fn rerun_cell_only_when_replay_safe() {
    let cases = [
        (Replay::Safe, Replay::Safe, true),
        (Replay::Safe, Replay::Unsafe, false),
        (Replay::Unsafe, Replay::Safe, false),
    ];
    {
        let backend = Backend::Replay;
        for (stored, current, reruns) in cases {
            let storage = Controlled::new(backend);
            let setup = Setup::new();
            blocking(&setup, "work");
            setup.cells.set_replay("work", stored);
            setup.faux.set_responses(vec![
                rlm_call("work", "c1").into(),
                text_message(DONE).into(),
            ]);
            let (chat, root) = open_chat(storage.clone(), &setup);
            let id = root.submit(SubmissionDraft::input("go")).unwrap().id;
            started(&chat, &root);
            chat.close().unwrap();

            setup.cells.set_replay("work", current);
            let (chat, root) = open_chat(storage.reopen(), &setup);
            assert_eq!(
                chat.submission(id)
                    .unwrap()
                    .unwrap()
                    .wait(&bg())
                    .unwrap()
                    .status,
                SubmissionStatus::Done
            );
            let result = &results(&root.entries().unwrap())[0];
            assert_eq!(setup.cells.runs().len(), if reruns { 2 } else { 1 });
            assert_eq!(result.at("isError"), &json!(!reruns));
            if reruns {
                assert_eq!(text(result), "run 2\n");
            }
            chat.close().unwrap();
        }
    }
}

#[test]
fn aborted_cell_returns_partial_output() {
    each_backend(|backend| {
        let setup = Setup::new();
        blocking(&setup, "work");
        setup.faux.set_responses(vec![
            rlm_call("work", "c1").into(),
            text_message(DONE).into(),
        ]);
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        let submission = root.submit(SubmissionDraft::input("go")).unwrap();
        started(&chat, &root);
        let task = cell_task(&chat, &root);
        assert_eq!(
            chat.abort_task(task, &bg()).unwrap(),
            harness::scheduler::AbortResult::Marked
        );
        let outcome = js(&chat.wait_for_task(task, &bg()).unwrap().state)
            .at("outcome")
            .clone();
        assert_eq!(outcome.at("status").as_str(), Some("aborted"));
        assert!(outcome.at("result").at("entryId").is_number());
        assert_eq!(
            submission.wait(&bg()).unwrap().status,
            SubmissionStatus::Done
        );
        let result = &results(&root.entries().unwrap())[0];
        assert_eq!(
            text(result),
            "run 1\n|<harness>\n[error] Tool rlm was aborted\n</harness>"
        );
        chat.close().unwrap();
    });
}

#[test]
fn faulted_cell_answered_by_context() {
    each_backend(|backend| {
        let setup = Setup::new();
        setup.cells.script(
            "bad",
            Script {
                panic: true,
                ..Script::default()
            },
        );
        let requests: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let sink = requests.clone();
        setup.faux.set_responses(vec![
            rlm_call("bad", "c1").into(),
            harness::chat::faux::FauxStep::factory(move |context, _, _| {
                let result = context
                    .messages
                    .iter()
                    .find(|message| matches!(message, ai_types::Message::ToolResult(_)))
                    .map_or_else(|| "none".into(), |message| text(&js(message)));
                sink.lock().unwrap().push(result);
                Ok(text_message(DONE))
            }),
        ]);
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        let settled = root
            .submit(SubmissionDraft::input("go"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        assert_eq!(settled.status, SubmissionStatus::Done);
        assert!(results(&root.entries().unwrap()).is_empty());
        assert_eq!(
            *requests.lock().unwrap(),
            ["Tool result unavailable: history ends before this call completed."]
        );
        let query = durable::TaskQuery {
            conversation_id: Some(root.id),
            ..durable::TaskQuery::default()
        };
        let tasks = chat
            .commit(|tx| Ok(tx.scan_tasks(&query, 20, None)?.items))
            .unwrap();
        let faulted = tasks
            .iter()
            .find(|task| task.kind == "ultron.tool")
            .unwrap();
        assert_matches(
            &js(&faulted.state),
            json!({ "status": "terminal", "outcome": { "status": "faulted" } }),
        );
        chat.close().unwrap();
    });
}

#[test]
fn safe_rerun_clears_attempt_progress() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let setup = Setup::new();
        setup.cells.script(
            "work",
            Script {
                blocking: 2,
                ..Script::default()
            },
        );
        setup.cells.set_replay("work", Replay::Safe);
        setup.faux.set_responses(vec![
            rlm_call("work", "c1").into(),
            text_message(DONE).into(),
        ]);
        let (chat, root) = open_chat(storage.clone(), &setup);
        root.submit(SubmissionDraft::input("go")).unwrap();
        started(&chat, &root);
        chat.close().unwrap();

        let (chat, root) = open_chat(storage.reopen(), &setup);
        chat.resume().unwrap();
        eventually(|| {
            live(&chat, root.id).at("tools").idx(0).at("details") == &json!({ "run": 2 })
        });
        let slot = live(&chat, root.id).at("tools").idx(0).clone();
        assert_eq!(slot.at("output").as_str(), Some("run 2\n"));
        assert_eq!(slot.at("status").as_str(), Some("running"));
        chat.close().unwrap();
    }
}

#[test]
fn unavailable_tool_and_invalid_args() {
    each_backend(|backend| {
        let setup = Setup::new();
        let calls = message(
            vec![
                tool_call("bash", json!({ "command": "ls" }), "c1"),
                tool_call("rlm", json!({ "source": "print(1)" }), "c2"),
                tool_call("rlm", json!({ "code": "ok" }), "c3"),
            ],
            ai_types::StopReason::ToolUse,
        );
        setup
            .faux
            .set_responses(vec![calls.into(), text_message(DONE).into()]);
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        let settled = root
            .submit(SubmissionDraft::input("go"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        assert_eq!(settled.status, SubmissionStatus::Done);
        let results = results(&root.entries().unwrap());
        let by_call = |id: &str| {
            results
                .iter()
                .find(|result| result.at("toolCallId").as_str() == Some(id))
                .unwrap()
                .clone()
        };
        assert_eq!(
            text(&by_call("c1")),
            "<harness>\n[error] Tool bash is not available\n</harness>"
        );
        assert_eq!(by_call("c1").at("isError").as_bool(), Some(true));
        assert_eq!(
            text(&by_call("c2")),
            "<harness>\n[error] rlm needs a `code` string\n</harness>"
        );
        assert_eq!(text(&by_call("c3")), "ran ok");
        assert_eq!(by_call("c3").at("isError").as_bool(), Some(false));
        // Only the valid call ran.
        assert_eq!(setup.cells.runs(), ["ok"]);
        chat.close().unwrap();
    });
}

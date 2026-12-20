//! Slash commands that become prompts. `/review` typed into any client is expanded where the client's text enters the
//! session (agent-controller-provider.ts `toTextPrompt`): the agent controller's `prompt`, `steer`, `followUp` and
//! `nextRun`, and the Rust session-ops `op` the TUI and RPC clients send. Through the real server and session worker;
//! the expected texts are the TypeScript controller's (crates/session-core/fixtures/review_command.json). Messages
//! queued while the session is idle reach the next prompt's request before the prompt, in the order they were queued
//! (lane.ts `selectAcceptedInbox`). A prompt template's `/name args` is expanded in the session itself.

use crate::json_ext::JsonExt;
use crate::daemon_common as common;

use cli::client::runtime::Connection;
use common::{HANG_GUARD, Home, SERVER_ID, assert_no_processes, provider, start_server, text_reply};
use ultron_json::JsonValue as Value;
use std::time::{Duration, Instant};

fn user_texts(body: &Value) -> Vec<String> {
    body.at("messages")
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m.at("role") == "user")
        .flat_map(|m| m.at("content").as_array().cloned().unwrap_or_default())
        .filter_map(|c| c.at("text").as_str().map(str::to_string))
        .filter(|t| !t.starts_with("[clock]"))
        .collect()
}

/// The message the TypeScript controller's `operation` hands its lane for `text`.
fn typescript(operation: &str, text: &str) -> String {
    let fixture: Value = ultron_json::from_json_str(include_str!("../../session-core/fixtures/review_command.json")).unwrap();
    fixture.at("cases")
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c.at("operation") == operation && c.at("text") == text)
        .unwrap().at("message")
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn cli_daemon_review_command_expands_for_every_client_entry_like_typescript() {
    let provider = provider(vec![text_reply("reviewed")], Duration::ZERO);
    let home = Home::new(provider.port);
    let server = start_server(&home, SERVER_ID);
    let connection = Connection::connect(&server.socket, SERVER_ID).unwrap();
    let created = connection
        .call(
            connection.server_target(),
            protocol::names::SESSION_MANAGEMENT,
            "create",
            json!([{}]),
        )
        .unwrap()
        .unwrap();
    let id = created.at("sessionId").as_str().unwrap().to_string();
    connection
        .call(
            connection.server_target(),
            protocol::names::SESSION_MANAGEMENT,
            "attach",
            json!([id]),
        )
        .unwrap();
    connection
        .wait_attachment(|a| a.is_some_and(|a| a.session_id == id))
        .unwrap();
    let session = connection.session_target().unwrap();
    let controller = |member: &str, text: &str| {
        connection
            .call(
                session.clone(),
                protocol::names::AGENT_CONTROLLER,
                member,
                json!([{"message": text, "images": null}]),
            )
            .unwrap()
            .unwrap()
    };

    assert_eq!(controller("steer", "/review main").at("accepted"), true);
    assert_eq!(controller("followUp", "plain text").at("accepted"), true);
    // The TUI's and RPC clients' command set.
    connection
        .call(
            session.clone(),
            protocol::names::SESSION_OPS,
            "op",
            json!([{"op": "enqueue", "kind": "nextRun", "message": "/review 12 --post"}]),
        )
        .unwrap();
    let answered = controller("prompt", "/review");
    assert_eq!(answered.at("accepted"), true, "{answered}");
    let deadline = Instant::now() + HANG_GUARD;
    while provider.requests.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "no request");
        std::thread::sleep(Duration::from_millis(20));
    }
    let requests = provider.requests.lock().unwrap().clone();
    assert_eq!(
        user_texts(&requests[0]),
        [
            typescript("steer", "/review main"),
            typescript("followUp", "plain text"),
            typescript("nextRun", "/review 12 --post"),
            typescript("prompt", "/review"),
        ]
    );
    connection.disconnect();
    drop(server);
    assert_no_processes(&home.root, HANG_GUARD);
}

/// A prompt template's `/name args` (agent-session.ts `expandPromptTemplate`) is expanded in the session for prompts
/// and queued messages alike: the model gets the template's text with the arguments substituted, never the command
/// as typed. Text that names no template, or does not start with `/`, is sent as it is.
#[test]
fn cli_daemon_prompt_templates_expand_for_prompts_and_queued_messages() {
    let provider = provider(vec![text_reply("fixed")], Duration::ZERO);
    let home = Home::new(provider.port);
    std::fs::create_dir_all(home.agent().join("prompts")).unwrap();
    std::fs::write(home.agent().join("prompts/fix.md"), "Fix the $1 bug. Context: $@").unwrap();
    let server = start_server(&home, SERVER_ID);
    let connection = Connection::connect(&server.socket, SERVER_ID).unwrap();
    let created = connection
        .call(
            connection.server_target(),
            protocol::names::SESSION_MANAGEMENT,
            "create",
            json!([{}]),
        )
        .unwrap()
        .unwrap();
    let id = created.at("sessionId").as_str().unwrap().to_string();
    connection
        .call(
            connection.server_target(),
            protocol::names::SESSION_MANAGEMENT,
            "attach",
            json!([id]),
        )
        .unwrap();
    connection
        .wait_attachment(|a| a.is_some_and(|a| a.session_id == id))
        .unwrap();
    let session = connection.session_target().unwrap();
    let controller = |member: &str, text: &str| {
        connection
            .call(
                session.clone(),
                protocol::names::AGENT_CONTROLLER,
                member,
                json!([{"message": text, "images": null}]),
            )
            .unwrap()
            .unwrap()
    };

    assert_eq!(controller("steer", "/fix cache \"in lru.rs\"").at("accepted"), true);
    assert_eq!(controller("followUp", "/nofix keep me").at("accepted"), true);
    assert_eq!(controller("followUp", "please /fix this").at("accepted"), true);
    let answered = controller("prompt", "/fix parser in lexer.rs");
    assert_eq!(answered.at("accepted"), true, "{answered}");
    let deadline = Instant::now() + HANG_GUARD;
    while provider.requests.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "no request");
        std::thread::sleep(Duration::from_millis(20));
    }
    let requests = provider.requests.lock().unwrap().clone();
    assert_eq!(
        user_texts(&requests[0]),
        [
            "Fix the cache bug. Context: cache in lru.rs",
            "/nofix keep me",
            "please /fix this",
            "Fix the parser bug. Context: parser in lexer.rs",
        ]
    );
    connection.disconnect();
    drop(server);
    assert_no_processes(&home.root, HANG_GUARD);
}

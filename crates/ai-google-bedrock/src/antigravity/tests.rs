use std::collections::HashSet;
use std::time::Duration;

use ai_types::env::ProviderEnv;
use ai_types::options::SimpleStreamOptions;
use ai_types::types::{
    AssistantContent, AssistantMessage, Message, Model, StopReason, TranscriptContext, Usage,
};
use ultron_async::block_on;
use ultron_json::{JsonDecode, JsonMap, JsonValue, parse};

use super::client::{
    Agy, Step, TempDir, WorkspaceDir, normalize_usage, permitted, quota_banner_error,
};
use super::prompt::{delta_prompt, prompt, prompt_blocks};
use super::{sessions, stream_simple};
use crate::provider::{antigravity_model, json_object};

fn tempdir() -> TempDir {
    TempDir::new_in(&jsrt::fs::temp_dir()).expect("tempdir")
}

fn message(value: JsonValue) -> Message {
    Message::from_json(&value).unwrap()
}

fn user_text_msg(text: &str, timestamp: i64) -> Message {
    message(json_object([
        ("role", JsonValue::String("user".into())),
        ("content", JsonValue::String(text.to_string())),
        ("timestamp", JsonValue::from(timestamp)),
    ]))
}

#[test]
fn prompt_keeps_final_with_huge_system() {
    let big = "x".repeat(500_000);
    let mut messages = vec![message(json_object([
        ("role", JsonValue::String("system".into())),
        ("content", JsonValue::String(big)),
        ("timestamp", JsonValue::from(0i64)),
    ]))];
    for idx in 0..200 {
        messages.push(user_text_msg(&format!("old {idx} {}", "y".repeat(2_000)), 0));
    }
    messages.push(user_text_msg("THE REQUEST", 0));
    let text = prompt(&messages, 150_000).unwrap();
    assert!(text.len() < 151_000, "{}", text.len());
    assert!(text.contains("THE REQUEST"));
    assert!(text.contains("[system text cut to fit]"));
    assert!(text.contains("oldest messages were left out"));
}

#[test]
fn prompt_is_whole_when_it_fits() {
    let messages = vec![
        message(json_object([
            ("role", JsonValue::String("system".into())),
            ("content", JsonValue::String("be brief".into())),
            ("timestamp", JsonValue::from(0i64)),
        ])),
        user_text_msg("hi", 0),
    ];
    let text = prompt(&messages, 150_000).unwrap();
    assert!(text.contains("be brief") && text.contains("hi"));
    assert!(!text.contains("cut to fit") && !text.contains("left out"));
}

#[test]
fn prompt_refuses_oversized_final() {
    let messages = vec![user_text_msg(&"z".repeat(200_000), 0)];
    let error = prompt(&messages, 150_000)
        .map(|text| text.len())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("final message") && error.contains("150000"),
        "{error}"
    );
}

fn fake_agy_options() -> SimpleStreamOptions {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/fake-agy");
    let env = [
        ("PATH".to_string(), format!("{fixture}:/usr/bin:/bin")),
        ("ULTRON_AGY_SESSIONS".to_string(), "0".to_string()),
        ("NO_PROXY".to_string(), "127.0.0.1,localhost".to_string()),
        ("no_proxy".to_string(), "127.0.0.1,localhost".to_string()),
    ]
    .into_iter()
    .collect();
    let mut options = SimpleStreamOptions::default();
    options.base.env = Some(env);
    options
}

fn session_test_options() -> (TempDir, SimpleStreamOptions) {
    let home = tempdir();
    std::fs::create_dir_all(home.path().join(".gemini/config")).unwrap();
    let config = r#"{"mcpServers":{"ultron":{"command":"python3"}}}"#;
    std::fs::write(home.path().join(".gemini/config/mcp_config.json"), config).unwrap();
    let mut options = fake_agy_options();
    let env = options.base.env.as_mut().unwrap();
    env.insert("ULTRON_AGY_SESSIONS".into(), "1".into());
    env.insert("HOME".into(), home.path().display().to_string());
    (home, options)
}

async fn step_tool_call(
    model: &Model,
    messages: &mut Vec<Message>,
    options: &SimpleStreamOptions,
    output: &str,
) -> AssistantMessage {
    let reply = stream_simple(
        model,
        &TranscriptContext {
            messages: messages.clone(),
        },
        options,
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(
        reply.stop_reason,
        StopReason::ToolUse,
        "{:?}",
        reply.error_message
    );
    let AssistantContent::ToolCall(call) = &reply.content[0] else {
        panic!("expected tool call")
    };
    messages.push(Message::Assistant(reply.clone()));
    messages.push(message(json_object([
        ("role", JsonValue::String("toolResult".into())),
        ("toolCallId", JsonValue::String(call.id.clone())),
        ("toolName", JsonValue::String("rlm".into())),
        (
            "content",
            JsonValue::Array(vec![json_object([
                ("type", JsonValue::String("text".into())),
                ("text", JsonValue::String(output.to_string())),
            ])]),
        ),
        ("isError", JsonValue::Bool(false)),
        ("timestamp", JsonValue::from(0i64)),
    ])));
    reply
}

fn tool_result(text: &str) -> Message {
    message(json_object([
        ("role", JsonValue::String("toolResult".into())),
        ("toolCallId", JsonValue::String("c".into())),
        ("toolName", JsonValue::String("rlm".into())),
        (
            "content",
            JsonValue::Array(vec![json_object([
                ("type", JsonValue::String("text".into())),
                ("text", JsonValue::String(text.to_string())),
            ])]),
        ),
        ("isError", JsonValue::Bool(false)),
        ("timestamp", JsonValue::from(0i64)),
    ]))
}

#[test]
fn stream_simple_records_agy_usage() {
    block_on(async {
        let model = antigravity_model("offline-test").unwrap();
        let context = TranscriptContext {
            messages: vec![tool_result("one"), tool_result("two")],
        };
        let reply = stream_simple(&model, &context, &fake_agy_options(), &mut |_| {})
            .await
            .unwrap();
        assert_eq!(reply.stop_reason, StopReason::Stop, "{:?}", reply.error_message);
        let usage = &reply.usage;
        assert_eq!((usage.input, usage.output, usage.reasoning), (12000, 47, Some(7)));
        assert_eq!(
            (usage.cache_read, usage.cache_write, usage.total_tokens),
            (9000, 100, 12047)
        );
    });
}

#[test]
fn turn_errors_carry_agy_stderr() {
    block_on(async {
        let model = antigravity_model("offline-logged-out").unwrap();
        let context = TranscriptContext {
            messages: vec![tool_result("one")],
        };
        let reply = stream_simple(&model, &context, &fake_agy_options(), &mut |_| {})
            .await
            .unwrap();
        let error = reply.error_message.unwrap_or_default();
        assert!(error.contains("agy login"), "{error}");
    });
}

fn system(tools: JsonValue) -> Message {
    message(json_object([
        ("role", JsonValue::String("system".into())),
        ("content", JsonValue::String("SYSTEM RULES".into())),
        ("toolsAdded", tools),
        ("timestamp", JsonValue::from(0i64)),
    ]))
}

fn rlm_tool() -> JsonValue {
    JsonValue::Array(vec![json_object([
        ("name", JsonValue::String("rlm".into())),
        ("description", JsonValue::String("run a cell".into())),
        (
            "parameters",
            json_object([("type", JsonValue::String("object".into()))]),
        ),
    ])])
}

fn reply_text(message: &AssistantMessage) -> JsonValue {
    match &message.content[..] {
        [AssistantContent::Text(text)] => parse(&text.text).unwrap(),
        other => panic!("{other:?} {:?}", message.error_message),
    }
}

#[test]
fn permissions_cover_both_agy_forms() {
    let names: HashSet<String> = ["rlm".to_string(), "read".to_string()].into();
    let allowed = [
        json_object([("name", JsonValue::String("mcp_ultron_read".into()))]),
        json_object([("title", JsonValue::String("Run mcp_ultron_rlm".into()))]),
        json_object([
            ("name", JsonValue::String("call_mcp_tool".into())),
            (
                "args",
                json_object([
                    ("ServerName", JsonValue::String("ultron".into())),
                    ("ToolName", JsonValue::String("read".into())),
                    ("Arguments", JsonValue::Object(JsonMap::new())),
                ]),
            ),
        ]),
    ];
    let refused = [
        json_object([("name", JsonValue::String("mcp_ultron_write".into()))]),
        json_object([("name", JsonValue::String("mcp_other_rlm".into()))]),
        json_object([
            ("name", JsonValue::String("run_command".into())),
            ("title", JsonValue::String("Run rlm".into())),
        ]),
        json_object([
            ("name", JsonValue::String("call_mcp_tool".into())),
            (
                "args",
                json_object([
                    ("ServerName", JsonValue::String("other".into())),
                    ("ToolName", JsonValue::String("rlm".into())),
                ]),
            ),
        ]),
        json_object([
            ("name", JsonValue::String("call_mcp_tool".into())),
            (
                "args",
                json_object([
                    ("ServerName", JsonValue::String("ultron".into())),
                    ("ToolName", JsonValue::String("write".into())),
                ]),
            ),
        ]),
    ];
    assert!(allowed.iter().all(|tool| permitted(tool, &names)));
    assert!(refused.iter().all(|tool| !permitted(tool, &names)));
}

#[test]
fn oversized_tool_schemas_are_an_error() {
    block_on(async {
        let model = antigravity_model("offline-test").unwrap();
        let big = JsonValue::Array(vec![json_object([
            ("name", JsonValue::String("rlm".into())),
            ("description", JsonValue::String("d".repeat(60_000))),
            (
                "parameters",
                json_object([("type", JsonValue::String("object".into()))]),
            ),
        ])]);
        let context = TranscriptContext {
            messages: vec![system(big), user_text_msg("hi", 0)],
        };
        let reply = stream_simple(&model, &context, &fake_agy_options(), &mut |_| {})
            .await
            .unwrap();
        let error = reply.error_message.unwrap_or_default();
        assert!(
            error.contains("tool schemas") && error.contains("48000"),
            "{error}"
        );
    });
}

#[test]
fn system_prompt_uses_append() {
    block_on(async {
        let model = antigravity_model("offline-test").unwrap();
        let context = TranscriptContext {
            messages: vec![system(JsonValue::Array(Vec::new())), user_text_msg("hi", 0)],
        };
        let reply = stream_simple(&model, &context, &fake_agy_options(), &mut |_| {})
            .await
            .unwrap();
        let report = reply_text(&reply);
        assert_eq!(report.get("append"), Some(&JsonValue::String("SYSTEM RULES".into())));
        assert_eq!(report.get("system"), Some(&JsonValue::Bool(false)));
    });
}

#[test]
fn sessions_write_only_ultron_config() {
    let home = tempdir();
    let config = home.path().join(".gemini/config");
    std::fs::create_dir_all(&config).unwrap();
    let mine = r#"{"mcpServers":{"other":{"serverUrl":"http://x"}},"keep":1}"#;
    std::fs::write(config.join("mcp_config.json"), mine).unwrap();
    let env: ProviderEnv = [
        ("HOME".to_string(), home.path().display().to_string()),
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
    ]
    .into();

    assert!(sessions::enabled(Some(&env)));
    let written = parse(&std::fs::read_to_string(config.join("mcp_config.json")).unwrap()).unwrap();
    assert_eq!(written.get("keep"), Some(&JsonValue::from(1i64)));

    let servers = written.get("mcpServers").unwrap();
    assert_eq!(
        servers.get("other").and_then(|val| val.get("serverUrl")),
        Some(&JsonValue::String("http://x".into()))
    );

    let ultron = servers.get("ultron").unwrap();
    assert_eq!(ultron.get("timeoutSeconds"), Some(&JsonValue::from(-1i64)));
    assert_eq!(
        ultron.get("tools"),
        Some(&json_object([(
            "rlm",
            json_object([
                ("eager", JsonValue::Bool(true)),
                ("background", JsonValue::String("off".into())),
            ]),
        )]))
    );
    let script = config.join("ultron-mcp-relay.py");
    assert_eq!(
        ultron.get("args"),
        Some(&JsonValue::Array(vec![JsonValue::String(
            script.display().to_string()
        )]))
    );
    assert!(
        std::fs::read_to_string(&script)
            .unwrap()
            .contains("ULTRON_AGY_BRIDGE_URL")
    );
    let mut off = env.clone();
    off.insert("ULTRON_AGY_SESSIONS".into(), "0".into());
    assert!(!sessions::enabled(Some(&off)));
    std::fs::write(config.join("mcp_config.json"), "[1]").unwrap();
    assert!(
        !sessions::enabled(Some(&env)),
        "a config Ultron cannot extend leaves session mode off"
    );
    assert_eq!(
        std::fs::read_to_string(config.join("mcp_config.json")).unwrap(),
        "[1]"
    );
}

#[test]
fn sessions_replay_after_held_timeout() {
    block_on(async {
        let (home, mut options) = session_test_options();
        let flag = home.path().join("cancelled-once");
        options
            .base
            .env
            .as_mut()
            .unwrap()
            .insert("FAKE_AGY_CANCEL".into(), flag.display().to_string());
        let model = antigravity_model("offline-test").unwrap();
        let mut messages = vec![system(rlm_tool()), user_text_msg("cancel case", 0)];
        for output in ["32", "olleh"] {
            step_tool_call(&model, &mut messages, &options, output).await;
            if output == "32" {
                assert!(flag.exists(), "agy timed out the first held call");
                ultron_async::sleep(Duration::from_millis(500)).await;
            }
        }
        let last = stream_simple(&model, &TranscriptContext { messages }, &options, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(last.stop_reason, StopReason::Stop, "{:?}", last.error_message);
        let expected = JsonValue::Array(vec![json_object([
            ("type", JsonValue::String("text".into())),
            ("text", JsonValue::String("olleh".into())),
        ])]);
        assert_eq!(reply_text(&last).get("echo"), Some(&expected));
    });
}

#[test]
fn sessions_reuse_agy_across_calls() {
    block_on(async {
        let (_home, options) = session_test_options();
        let model = antigravity_model("offline-test").unwrap();
        let mut messages = vec![system(rlm_tool()), user_text_msg("go", 0)];
        for output in ["32", "olleh"] {
            let reply = step_tool_call(&model, &mut messages, &options, output).await;
            assert_eq!(
                reply.usage.input, 11000,
                "a tool-call step reports agy's context size"
            );
        }
        let first = stream_simple(
            &model,
            &TranscriptContext {
                messages: messages.clone(),
            },
            &options,
            &mut |_| {},
        )
        .await
        .unwrap();
        let report = reply_text(&first);
        let expected_echo = JsonValue::Array(vec![json_object([
            ("type", JsonValue::String("text".into())),
            ("text", JsonValue::String("olleh".into())),
        ])]);
        assert_eq!(report.get("echo"), Some(&expected_echo));
        assert_eq!(
            (
                report.get("append").and_then(JsonValue::as_str),
                report.get("system").and_then(JsonValue::as_bool),
                report.get("prompts").and_then(JsonValue::as_u64),
            ),
            (Some("SYSTEM RULES"), Some(false), Some(1))
        );
        assert_eq!(first.usage.input, 12000);
        messages.push(Message::Assistant(first));
        messages.push(user_text_msg("again", 0));
        let second = stream_simple(
            &model,
            &TranscriptContext {
                messages: messages.clone(),
            },
            &options,
            &mut |_| {},
        )
        .await
        .unwrap();
        let again = reply_text(&second);
        assert_eq!(
            (
                again.get("pid").cloned(),
                again.get("prompts").and_then(JsonValue::as_u64),
                again.get("delta").and_then(JsonValue::as_u64),
            ),
            (report.get("pid").cloned(), Some(2), Some(1))
        );
        messages.insert(2, user_text_msg("edited history", 0));
        let fresh = stream_simple(&model, &TranscriptContext { messages }, &options, &mut |_| {})
            .await
            .unwrap();
        assert_ne!(reply_text(&fresh).get("pid"), report.get("pid"));
    });
}

#[test]
fn sessions_keep_live_on_mid_tool_event() {
    block_on(async {
        let (_home, options) = session_test_options();
        let model = antigravity_model("offline-test").unwrap();
        let mut messages = vec![system(rlm_tool()), user_text_msg("go", 0)];
        for (idx, output) in ["32", "olleh"].into_iter().enumerate() {
            step_tool_call(&model, &mut messages, &options, output).await;
            if idx == 1 {
                messages.push(user_text_msg(
                    "<runtime_event kind=\"cell_done\" id=\"cell-1\"/>",
                    0,
                ));
            }
        }
        let done = stream_simple(
            &model,
            &TranscriptContext {
                messages: messages.clone(),
            },
            &options,
            &mut |_| {},
        )
        .await
        .unwrap();
        let report = reply_text(&done);
        assert_eq!(
            report.get("prompts").and_then(JsonValue::as_u64),
            Some(1),
            "agy must stay in one live turn"
        );
        let notice = "[Message received while tool ran]\n\
            <runtime_event kind=\"cell_done\" id=\"cell-1\"/>";
        let expected = JsonValue::Array(vec![
            json_object([
                ("type", JsonValue::String("text".into())),
                ("text", JsonValue::String("olleh".into())),
            ]),
            json_object([
                ("type", JsonValue::String("text".into())),
                ("text", JsonValue::String(notice.into())),
            ]),
        ]);
        assert_eq!(report.get("echo"), Some(&expected));
    });
}

#[test]
fn session_load_ignores_replay_chunks() {
    block_on(async {
        let model = antigravity_model("offline-test").unwrap();
        let options = fake_agy_options();
        let messages = vec![system(rlm_tool()), user_text_msg("follow up", 0)];
        let mut agy = Agy::resume(
            &model,
            &messages,
            options.base.env.as_ref(),
            None,
            "offline".into(),
            WorkspaceDir::Temp(tempdir()),
        )
        .await
        .unwrap();
        let prompt = delta_prompt(&messages[1..]).unwrap();
        let (content, _) = agy.advance(Step::Prompt(prompt), None).await.unwrap();
        let [AssistantContent::Text(text)] = &content[..] else {
            panic!("{content:?}");
        };
        assert!(!text.text.contains("HISTORICAL-REPLAY"), "{}", text.text);
        let report = parse(&text.text).unwrap();
        assert_eq!(report.get("loaded"), Some(&JsonValue::Bool(true)));
        assert_eq!(report.get("delta"), Some(&JsonValue::from(1i64)));
    });
}

#[test]
fn prompt_blocks_extracts_images() {
    let text_part = json_object([
        ("type", JsonValue::String("text".into())),
        ("text", JsonValue::String("describe this".into())),
    ]);
    let image_part = json_object([
        ("type", JsonValue::String("image".into())),
        ("data", JsonValue::String("QUJD".into())),
        ("mimeType", JsonValue::String("image/png".into())),
    ]);

    let messages = vec![message(json_object([
        ("role", JsonValue::String("user".into())),
        ("content", JsonValue::Array(vec![text_part, image_part])),
        ("timestamp", JsonValue::from(0i64)),
    ]))];

    let blocks = prompt_blocks(&messages, 150_000).unwrap();
    assert_eq!(blocks.len(), 2);
    let text = blocks[0].get("text").and_then(JsonValue::as_str).unwrap();
    assert!(text.contains("[attached image #1]"));
    assert!(text.contains("An MCP timeout or dropped tool wait does not mean"));
    assert!(!text.contains("QUJD"));
    assert_eq!(
        blocks[1],
        json_object([
            ("type", JsonValue::String("image".into())),
            ("data", JsonValue::String("QUJD".into())),
            ("mimeType", JsonValue::String("image/png".into())),
        ])
    );
}

#[test]
fn prompt_blocks_strips_mime_params() {
    let messages = vec![message(json_object([
        ("role", JsonValue::String("user".into())),
        (
            "content",
            JsonValue::Array(vec![json_object([
                ("type", JsonValue::String("image".into())),
                ("data", JsonValue::String("QUJD".into())),
                (
                    "mimeType",
                    JsonValue::String(" image/png ; charset=binary".into()),
                ),
            ])]),
        ),
        ("timestamp", JsonValue::from(0i64)),
    ]))];
    let blocks = prompt_blocks(&messages, 150_000).unwrap();
    assert_eq!(
        blocks[1],
        json_object([
            ("type", JsonValue::String("image".into())),
            ("data", JsonValue::String("QUJD".into())),
            ("mimeType", JsonValue::String("image/png".into())),
        ])
    );
}

#[test]
fn normalize_usage_totals_and_fallback() {
    let missing_total = normalize_usage(
        &json_object([(
            "usage",
            json_object([
                ("inputTokens", JsonValue::from(500u64)),
                ("outputTokens", JsonValue::from(25u64)),
            ]),
        )]),
        999,
    );
    assert_eq!(
        (
            missing_total.input,
            missing_total.output,
            missing_total.total_tokens
        ),
        (500, 25, 525)
    );

    let fallback = normalize_usage(
        &json_object([(
            "usage",
            json_object([("outputTokens", JsonValue::from(10u64))]),
        )]),
        4200,
    );
    assert_eq!(
        (fallback.input, fallback.output, fallback.total_tokens),
        (4200, 10, 4210)
    );

    let cumulative = normalize_usage(
        &json_object([(
            "usage",
            json_object([
                ("inputTokens", JsonValue::from(21_093u64)),
                ("cachedReadTokens", JsonValue::from(494_396u64)),
                ("outputTokens", JsonValue::from(29_442u64)),
                ("totalTokens", JsonValue::from(544_931u64)),
            ]),
        )]),
        161_267,
    );
    assert_eq!(
        (
            cumulative.input,
            cumulative.cache_read,
            cumulative.output,
            cumulative.total_tokens
        ),
        (6_599, 154_668, 29_442, 161_267)
    );
    assert_eq!(cumulative.input + cumulative.cache_read, 161_267);
}

#[test]
fn session_resume_preferred() {
    block_on(async {
        let model = antigravity_model("offline-test").unwrap();
        let mut options = fake_agy_options();
        options
            .base
            .env
            .as_mut()
            .unwrap()
            .insert("FAKE_AGY_RESUME".into(), "1".into());
        let messages = vec![system(rlm_tool()), user_text_msg("follow up", 0)];
        let mut agy = Agy::resume(
            &model,
            &messages,
            options.base.env.as_ref(),
            None,
            "offline".into(),
            WorkspaceDir::Temp(tempdir()),
        )
        .await
        .unwrap();
        let prompt = delta_prompt(&messages[1..]).unwrap();
        let (content, _) = agy.advance(Step::Prompt(prompt), None).await.unwrap();
        let [AssistantContent::Text(text)] = &content[..] else {
            panic!("{content:?}");
        };
        let report = parse(&text.text).unwrap();
        assert_eq!(report.get("resumed"), Some(&JsonValue::Bool(true)));
        assert_eq!(report.get("loaded"), Some(&JsonValue::Bool(false)));
    });
}

#[test]
fn quota_banner_returns_error() {
    block_on(async {
        let model = antigravity_model("offline-quota").unwrap();
        let context = TranscriptContext {
            messages: vec![tool_result("one")],
        };
        let reply = stream_simple(&model, &context, &fake_agy_options(), &mut |_| {})
            .await
            .unwrap();
        assert_eq!(reply.stop_reason, StopReason::Error);
        let error = reply.error_message.unwrap_or_default();
        assert!(error.contains("Individual quota reached"), "{error}");

        let nonzero = Usage {
            input: 100,
            total_tokens: 100,
            ..Usage::default()
        };
        assert!(quota_banner_error("⚠ Individual quota reached.", &nonzero).is_none());
    });
}

#[test]
fn prompt_blocks_file_resources() {
    let messages = vec![user_text_msg(
        "<file name=\"/tmp/foo.rs\">\nfn main() {}\n</file>\nexplain this",
        0,
    )];
    let blocks = prompt_blocks(&messages, 150_000).unwrap();
    assert_eq!(blocks.len(), 2);
    let text = blocks[0].get("text").and_then(JsonValue::as_str).unwrap();
    assert!(text.contains("[attached file #1: /tmp/foo.rs]"));
    assert!(!text.contains("fn main() {}"));
    assert_eq!(
        blocks[1],
        json_object([
            ("type", JsonValue::String("resource".into())),
            (
                "resource",
                json_object([
                    ("uri", JsonValue::String("file:///tmp/foo.rs".into())),
                    ("mimeType", JsonValue::String("text/plain".into())),
                    ("text", JsonValue::String("fn main() {}".into())),
                ]),
            ),
        ])
    );
}

#[test]
fn prompt_blocks_oversized_text() {
    let mut raw = String::with_capacity(680_000);
    raw.push_str(&"a".repeat(998));
    raw.push_str("🚀日本語");
    let middle_len = 680_000 - raw.len() - 1002;
    raw.push_str(&"b".repeat(middle_len));
    raw.push_str("日本語🚀");
    raw.push_str(&"c".repeat(680_000 - raw.len()));
    assert_eq!(raw.len(), 680_000);

    let messages = vec![user_text_msg(&raw, 0)];

    let check_blocks = |label: &str, blocks: Vec<JsonValue>| {
        assert_eq!(
            blocks.len(),
            2,
            "{label}: expected transcript text block + 1 ACP resource block"
        );
        let text_len = blocks[0]
            .get("text")
            .and_then(JsonValue::as_str)
            .unwrap()
            .len();
        assert!(
            text_len < 150_000,
            "{label}: text block must stay under budget, got {text_len}"
        );
        assert_eq!(
            blocks[1].get("type"),
            Some(&JsonValue::String("resource".into())),
            "{label}"
        );
        let resource = blocks[1].get("resource").unwrap();
        assert_eq!(
            resource.get("mimeType"),
            Some(&JsonValue::String("text/plain".into())),
            "{label}"
        );
        assert_eq!(
            resource.get("text").and_then(JsonValue::as_str).unwrap(),
            raw,
            "{label}"
        );
    };

    check_blocks(
        "prompt_blocks",
        prompt_blocks(&messages, 150_000).expect("prompt_blocks should extract oversized raw text"),
    );
    check_blocks(
        "delta_prompt",
        delta_prompt(&messages).expect("delta_prompt should extract oversized raw text"),
    );
}

#[test]
fn prompt_blocks_drops_old_resources() {
    let old_paste = "x".repeat(6_000);
    let messages = vec![
        user_text_msg(&old_paste, 0),
        user_text_msg(&"w".repeat(500), 1),
        user_text_msg(&"y".repeat(500), 2),
        user_text_msg(&"z".repeat(500), 3),
    ];
    let blocks = prompt_blocks(&messages, 2_000)
        .expect("prompt_blocks should succeed after dropping old message");
    assert_eq!(
        blocks.len(),
        1,
        "dropped old oversized message must not leak its ACP resource block: {blocks:?}"
    );
    let text = blocks[0].get("text").and_then(JsonValue::as_str).unwrap();
    assert!(
        text.contains("oldest messages were left out to fit."),
        "expected older messages to be dropped: {text}"
    );
    assert!(
        !text.contains("[attached text #"),
        "dropped old message placeholder should not remain in transcript"
    );
}

fn next_prng(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn user_blocks_msg(payload: &str) -> Message {
    let text_block = json_object([
        ("type", JsonValue::String("text".into())),
        ("text", JsonValue::String(payload.to_string())),
    ]);
    message(json_object([
        ("role", JsonValue::String("user".into())),
        ("content", JsonValue::Array(vec![text_block])),
        ("timestamp", JsonValue::from(0i64)),
    ]))
}

fn run_oversized_text_case(seed: u64, case: usize, rng: &mut u64) -> bool {
    const ALPHABET: &[&str] = &["a", "Z", "0", " ", "\n", "é", "日", "🚀"];
    let budget = 4_000 + (next_prng(rng) as usize % 20_001);
    let max_inline = budget / 3;
    let target_len = match case % 4 {
        0 => next_prng(rng) as usize % (max_inline + 1),
        1 => max_inline.saturating_sub(4) + (next_prng(rng) as usize % 12),
        2 => max_inline + 1 + (next_prng(rng) as usize % 4_000),
        _ => max_inline + 1 + (next_prng(rng) as usize % 8_000),
    };

    let mut payload = String::with_capacity(target_len + 4);
    while payload.len() < target_len {
        let token = ALPHABET[next_prng(rng) as usize % ALPHABET.len()];
        payload.push_str(token);
    }

    let msg = match case % 3 {
        0 => user_text_msg(&payload, 0),
        1 => user_blocks_msg(&payload),
        _ => tool_result(&payload),
    };

    let tag = format!("seed={seed} case={case}");
    let blocks = prompt_blocks(&[msg], budget)
        .unwrap_or_else(|err| panic!("{tag} budget={budget} len={}: {err}", payload.len()));
    let text_block = blocks[0].get("text").and_then(JsonValue::as_str).unwrap();
    assert!(
        text_block.len() <= budget,
        "{tag} budget={budget} text_block.len()={} exceeded budget",
        text_block.len()
    );

    if payload.len() <= max_inline {
        assert_eq!(blocks.len(), 1, "{tag} expected no resource block");
        return false;
    }

    assert_eq!(blocks.len(), 2, "{tag} expected 1 ACP resource block");
    assert_eq!(
        blocks[1].get("type"),
        Some(&JsonValue::String("resource".into())),
        "{tag}"
    );
    let resource_text = blocks[1]
        .get("resource")
        .and_then(|res| res.get("text"))
        .and_then(JsonValue::as_str)
        .unwrap();
    assert_eq!(resource_text, payload, "{tag} resource text mismatch");
    true
}

#[test]
fn prompt_blocks_oversized_text_props() {
    const SEEDS: u64 = 50;
    const CASES_PER_SEED: usize = 200;

    let mut total_cases = 0usize;
    let mut oversized_cases = 0usize;

    for seed in 1..=SEEDS {
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        for case in 0..CASES_PER_SEED {
            if run_oversized_text_case(seed, case, &mut rng) {
                oversized_cases += 1;
            }
            total_cases += 1;
        }
    }

    assert_eq!(total_cases, SEEDS as usize * CASES_PER_SEED);
    assert!(
        oversized_cases > 5_000,
        "expected majority oversized cases, got {oversized_cases}"
    );
}

//! Replays `fixtures/validation.json` (recorded from the TypeScript `validateToolArguments` and
//! `runAgentLoop` by `fixtures/validation.mjs`): the validated arguments or error text for a
//! matrix of arguments over TypeBox tool schemas, and agent-loop runs whose tool calls have bad
//! arguments, a `prepareArguments` tool, and `beforeToolCall` hooks. The Rust loop must emit the
//! same events and call the hooks the same way. The Rust loop has no `afterToolCall` hook: the
//! fixture's `after_*` scenarios are not replayed, and the other scenarios' `after` hook calls
//! (which leave the result as it is) are not expected.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use agent::{
    AgentContext, AgentEvent, AgentLoopConfig, AgentTool, AgentToolResult, BeforeToolCall,
    BeforeToolCallContext, BeforeToolCallResult, StreamFn, ToolUpdate, agent_loop,
};
use ai_types::http::BoxFuture;
use ai_types::{
    AbortSignal, AssistantMessage, AssistantMessageEvent, EventSink, Model, SimpleStreamOptions,
    TranscriptContext, UserContent,
};
use ultron_json::{JsonDecode, JsonEncode, JsonValue, parse};

use crate::{field, json_object, normalize, text_blocks, user_message};

fn fixture() -> JsonValue {
    parse(include_str!("../fixtures/validation.json")).unwrap()
}

#[test]
fn validate_tool_arguments() {
    let fixture = fixture();
    let schemas = field(&fixture, "schemas");
    let cases = field(&fixture, "cases").as_array().unwrap();
    assert_eq!(cases.len(), 53);

    for case in cases {
        let name = field(case, "schema").as_str().unwrap();
        let args = field(case, "args");
        let actual = jsonschema::validate_tool_arguments(name, field(schemas, name), args);
        let label = format!("{name} {args}");

        match (&actual, case.get("ok")) {
            (Ok(validated), Some(expected)) => {
                assert_eq!(
                    normalize(validated.clone()),
                    normalize(expected.clone()),
                    "{label}"
                );
            }
            (Err(error), None) => {
                assert_eq!(error, field(case, "error").as_str().unwrap(), "{label}");
            }
            _ => panic!("{label}: got {actual:?}, TypeScript {case}"),
        }
    }
}

struct Scripted(Mutex<VecDeque<AssistantMessage>>);

impl StreamFn for Scripted {
    fn stream<'a>(
        &'a self,
        _model: &'a Model,
        _context: &'a TranscriptContext,
        _options: &'a SimpleStreamOptions,
        sink: &'a mut EventSink<'_>,
    ) -> BoxFuture<'a, AssistantMessage> {
        Box::pin(async move {
            let message = self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("more provider calls than recorded");
            sink(&AssistantMessageEvent::Done {
                reason: message.stop_reason,
                message: message.clone(),
            });
            message
        })
    }
}

struct FixtureTool {
    tool: ai_types::Tool,
}

fn tool_result(content: Vec<UserContent>, details: JsonValue) -> AgentToolResult {
    AgentToolResult {
        content,
        details,
        usage: None,
        terminate: None,
    }
}

impl AgentTool for FixtureTool {
    fn tool(&self) -> &ai_types::Tool {
        &self.tool
    }

    fn execute<'a>(
        &'a self,
        _id: &'a str,
        args: JsonValue,
        _signal: &'a AbortSignal,
        on_update: &'a ToolUpdate<'a>,
    ) -> BoxFuture<'a, Result<AgentToolResult, String>> {
        Box::pin(async move {
            on_update(tool_result(
                text_blocks("working"),
                json_object(&[("step", JsonValue::from(1))]),
            ));
            let arg = args
                .get("text")
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            Ok(tool_result(
                text_blocks(&format!("echo: {arg}")),
                json_object(&[("text", JsonValue::from(arg))]),
            ))
        })
    }
}

fn fixture_tool(name: &str, schema: &JsonValue) -> Arc<dyn AgentTool> {
    assert_eq!(name, "echo", "unknown fixture tool");
    Arc::new(FixtureTool {
        tool: ai_types::Tool {
            name: name.to_string(),
            description: "Echo the text back".to_string(),
            parameters: schema.clone(),
            constrained_sampling: None,
        },
    })
}

type Calls = Arc<Mutex<Vec<JsonValue>>>;

fn record_before_call(calls: &Calls, ctx: &BeforeToolCallContext<'_>) {
    calls.lock().unwrap().push(json_object(&[
        ("hook", JsonValue::from("before")),
        ("id", JsonValue::from(ctx.tool_call.id.as_str())),
        ("toolCallArgs", ctx.tool_call.arguments.clone()),
        ("args", ctx.args.clone()),
    ]));
}

/// The fixture's `policy` hook (its `before` half).
fn policy(calls: &Calls) -> BeforeToolCall {
    let before_calls = calls.clone();
    Arc::new(move |ctx, _signal| {
        record_before_call(&before_calls, &ctx);
        let text = ctx.args.get("text").and_then(JsonValue::as_str);
        let decision = match text {
            Some("block") => Ok(Some(BeforeToolCallResult {
                block: true,
                reason: Some("blocked by policy".into()),
                terminate: None,
            })),
            Some("quiet") => Ok(Some(BeforeToolCallResult {
                block: true,
                ..Default::default()
            })),
            Some("halt") => Ok(Some(BeforeToolCallResult {
                block: true,
                reason: Some("halted".into()),
                terminate: Some(true),
            })),
            Some("explode") => Err("hook exploded".to_string()),
            Some("pass") => Ok(Some(BeforeToolCallResult::default())),
            _ => Ok(None),
        };
        Box::pin(async move { decision })
    })
}

fn build_hook(kind: Option<&str>, calls: &Calls) -> Option<BeforeToolCall> {
    match kind {
        Some("policy") => Some(policy(calls)),
        Some("abortBlock") => {
            let before_calls = calls.clone();
            Some(Arc::new(move |ctx, signal| {
                record_before_call(&before_calls, &ctx);
                signal.abort();
                Box::pin(async {
                    Ok(Some(BeforeToolCallResult {
                        block: true,
                        reason: Some("blocked after the abort".into()),
                        terminate: None,
                    }))
                })
            }))
        }
        Some("abort") => {
            let before_calls = calls.clone();
            Some(Arc::new(move |ctx, signal| {
                record_before_call(&before_calls, &ctx);
                signal.abort();
                Box::pin(async { Ok(None) })
            }))
        }
        _ => None,
    }
}

fn replay(name: &str) {
    ultron_async::block_on(async {
        let fixture = fixture();
        let scenario = field(&fixture, "scenarios")
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item.get("name").and_then(JsonValue::as_str) == Some(name))
            .expect(name);

        let responses: VecDeque<AssistantMessage> =
            Vec::<AssistantMessage>::from_json(field(scenario, "responses"))
                .unwrap()
                .into();
        let response_count = responses.len();
        let stream = Scripted(Mutex::new(responses));

        let model = Model::from_json(field(&fixture, "model")).unwrap();
        let mut config = AgentLoopConfig::new(model);
        let calls: Calls = Arc::default();
        config.before_tool_call = build_hook(
            scenario.get("hooks").and_then(JsonValue::as_str),
            &calls,
        );

        let tool_schema = field(&fixture, "toolSchema");
        let context = AgentContext {
            messages: Vec::new(),
            tools: field(scenario, "tools")
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| fixture_tool(entry.as_str().unwrap(), tool_schema))
                .collect(),
        };

        let prompt = user_message("go");
        let mut events = Vec::new();
        let mut emit = |event: AgentEvent| events.push(event.to_json());
        let signal = AbortSignal::new();
        let messages =
            agent_loop(vec![prompt], context, config, &mut emit, &signal, &stream).await;

        let expected = normalize(field(scenario, "events").clone());
        let actual = normalize(JsonValue::Array(events));
        let expected_list = expected.as_array().unwrap();
        let actual_list = actual.as_array().unwrap();
        for (index, (exp, act)) in expected_list.iter().zip(actual_list).enumerate() {
            assert_eq!(act, exp, "{name}: event {index}");
        }
        assert_eq!(actual_list.len(), expected_list.len(), "{name}: event count");

        let expected_hooks: Vec<JsonValue> = field(scenario, "hookCalls")
            .as_array()
            .unwrap()
            .iter()
            .filter(|call| call.get("hook").and_then(JsonValue::as_str) != Some("after"))
            .cloned()
            .collect();
        assert_eq!(
            normalize(JsonValue::Array(calls.lock().unwrap().clone())),
            normalize(JsonValue::Array(expected_hooks)),
            "{name}: hook calls"
        );
        assert_eq!(
            normalize(messages.to_json()),
            normalize(field(scenario, "messages").clone()),
            "{name}: messages"
        );

        let used = response_count - stream.0.lock().unwrap().len();
        assert_eq!(
            used as u64,
            field(scenario, "calls").as_u64().unwrap(),
            "{name}: provider calls"
        );
    });
}

#[test]
fn invalid_arguments_parallel() {
    replay("invalid_parallel");
}

#[test]
fn before_hook_blocks_and_throws() {
    replay("before_hooks");
}

#[test]
fn before_hook_terminate() {
    replay("before_terminate");
}

#[test]
fn abort_and_block_in_before() {
    replay("abort_and_block_in_before");
}

#[test]
fn abort_in_before() {
    replay("abort_in_before");
}

/// Recorded scenarios of upstream seams this port does not have: sequential tool execution and
/// `prepareArguments` (no tool of the product adapts or runs its calls one at a time).
const NOT_PORTED: [&str; 3] = [
    "invalid_sequential",
    "prepare_arguments",
    "before_hooks_sequential",
];

#[test]
fn covers_validation_scenarios() {
    let fixture = fixture();
    let names: Vec<String> = field(&fixture, "scenarios")
        .as_array()
        .unwrap()
        .iter()
        .map(|item| field(item, "name").as_str().unwrap().to_string())
        .filter(|name| !name.starts_with("after_") && !NOT_PORTED.contains(&name.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            "invalid_parallel",
            "before_hooks",
            "before_terminate",
            "abort_and_block_in_before",
            "abort_in_before"
        ]
    );
}

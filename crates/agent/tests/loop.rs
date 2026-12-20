//! Replays `fixtures/loop.json` (recorded from the TypeScript `Agent` + faux provider by
//! `fixtures/generate.mjs`): the scripted stream function serves each recorded provider call's
//! events, and the Rust agent must emit the same events, send the same transcripts, and end in the
//! same state. Timestamps are wall-clock in both and compared as 0.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use agent::{
    Agent, AgentControl, AgentEvent, AgentOptions, AgentTool, AgentToolResult, QueueMode, StreamFn,
    ToolUpdate,
};
use ai_types::http::BoxFuture;
use ai_types::{
    AbortSignal, AssistantMessage, AssistantMessageEvent, EventSink, Model, SimpleStreamOptions,
    StopReason, TranscriptContext,
};
use ultron_json::{JsonDecode, JsonEncode, JsonMap, JsonValue, parse};

use crate::{field, json_object, normalize, text_blocks, user_message};

fn fixture() -> JsonValue {
    parse(include_str!("../fixtures/loop.json")).unwrap()
}

struct Scripted {
    calls: Mutex<VecDeque<Vec<AssistantMessageEvent>>>,
    contexts: Arc<Mutex<Vec<JsonValue>>>,
}

fn drive_recorded_stream(
    events: Vec<AssistantMessageEvent>,
    signal: &AbortSignal,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    for event in events {
        sink(&event);
        if let AssistantMessageEvent::Done { message, .. } = event {
            return message;
        }
        if let AssistantMessageEvent::Error { error, .. } = event {
            // The faux provider ends with `aborted` only after seeing the signal:
            // the Rust abort must have reached the stream by now too.
            assert_eq!(
                error.stop_reason == StopReason::Aborted,
                signal.aborted(),
                "abort reached the stream"
            );
            return error;
        }
    }
    panic!("recorded call has no terminal event")
}

impl StreamFn for Scripted {
    fn stream<'a>(
        &'a self,
        _model: &'a Model,
        context: &'a TranscriptContext,
        options: &'a SimpleStreamOptions,
        sink: &'a mut EventSink<'_>,
    ) -> BoxFuture<'a, AssistantMessage> {
        Box::pin(async move {
            self.contexts.lock().unwrap().push(context.to_json());
            let events = self
                .calls
                .lock()
                .unwrap()
                .pop_front()
                .expect("more provider calls than recorded");
            let signal = options
                .base
                .signal
                .clone()
                .expect("loop passes its abort signal");
            drive_recorded_stream(events, &signal, sink)
        })
    }
}

struct Fixed {
    tool: ai_types::Tool,
    kind: &'static str,
}

fn make_tool_result(
    text: &str,
    details: JsonValue,
    terminate: Option<bool>,
) -> AgentToolResult {
    AgentToolResult {
        content: text_blocks(text),
        details,
        usage: None,
        terminate,
    }
}

fn run_fixed_tool(
    kind: &str,
    args: &JsonValue,
    on_update: &ToolUpdate<'_>,
) -> Result<AgentToolResult, String> {
    match kind {
        "echo" => {
            on_update(make_tool_result(
                "working",
                json_object(&[("step", JsonValue::from(1))]),
                None,
            ));
            let arg = args
                .get("text")
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            Ok(make_tool_result(
                &format!("echo: {arg}"),
                json_object(&[("text", JsonValue::from(arg))]),
                None,
            ))
        }
        "fail" => Err("tool failed".into()),
        _ => Ok(make_tool_result(
            "stopping",
            JsonValue::Object(JsonMap::new()),
            Some(true),
        )),
    }
}

impl AgentTool for Fixed {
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
        Box::pin(async move { run_fixed_tool(self.kind, &args, on_update) })
    }
}

fn tool(name: &str) -> Arc<dyn AgentTool> {
    let (kind, description) = match name {
        "echo" => ("echo", "Echo the text back"),
        "fail" => ("fail", "Always throws"),
        "stop" => ("stop", "Ends the run"),
        other => panic!("unknown fixture tool {other}"),
    };
    let parameters = parse(
        r#"{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}"#,
    )
    .unwrap();
    Arc::new(Fixed {
        tool: ai_types::Tool {
            name: name.to_string(),
            description: description.to_string(),
            parameters,
            constrained_sampling: None,
        },
        kind,
    })
}

fn queue_mode(value: &JsonValue) -> QueueMode {
    if value.as_str() == Some("all") {
        QueueMode::All
    } else {
        QueueMode::OneAtATime
    }
}

/// The recorded JS predicates, by the event they fire on (each fires once).
fn triggers(action: &JsonValue, event: &JsonValue) -> bool {
    let on = field(action, "on").as_str().unwrap();
    let event_type = field(event, "type").as_str().unwrap();

    if on.contains("text_delta") {
        let delta_type = event
            .get("assistantMessageEvent")
            .and_then(|inner| inner.get("type"))
            .and_then(JsonValue::as_str);
        event_type == "message_update" && delta_type == Some("text_delta")
    } else if on.contains("tool_execution_start") {
        event_type == "tool_execution_start"
    } else if on.contains("tool_execution_end") {
        event_type == "tool_execution_end"
    } else if on.contains("assistant") {
        let role = event
            .get("message")
            .and_then(|msg| msg.get("role"))
            .and_then(JsonValue::as_str);
        event_type == "message_end" && role == Some("assistant")
    } else {
        panic!("unknown trigger {on}")
    }
}

fn apply_action(action: &JsonValue, control: &AgentControl) {
    let texts = field(action, "texts")
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| user_message(entry.as_str().unwrap()));

    match field(action, "do").as_str().unwrap() {
        "abort" => control.abort(),
        "steer" | "steers" => texts.for_each(|msg| control.steer(msg)),
        other => panic!("unknown action {other}"),
    }
}

fn scenario_tools(scenario: &JsonValue, key: &str) -> Vec<Arc<dyn AgentTool>> {
    field(scenario, key)
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| tool(entry.as_str().unwrap()))
        .collect()
}

async fn replay(scenario: &JsonValue) {
    let name = field(scenario, "name").as_str().unwrap();
    let calls: VecDeque<Vec<AssistantMessageEvent>> = field(scenario, "calls")
        .as_array()
        .unwrap()
        .iter()
        .map(|call| Vec::<AssistantMessageEvent>::from_json(field(call, "events")).unwrap())
        .collect();

    let contexts = Arc::new(Mutex::new(Vec::new()));
    let model = Model::from_json(field(scenario, "model")).unwrap();
    let mut options = AgentOptions::new(model);
    options.system_prompt = scenario
        .get("systemPrompt")
        .and_then(JsonValue::as_str)
        .map(String::from);
    options.tools = scenario_tools(scenario, "tools");
    options.steering_mode = queue_mode(field(scenario, "steeringMode"));

    let mut agent = Agent::new(
        options,
        Box::new(Scripted {
            calls: Mutex::new(calls),
            contexts: contexts.clone(),
        }),
    );
    let added = scenario_tools(scenario, "addTools");
    if !added.is_empty() {
        agent.tools = added;
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    let control = agent.control();
    let recorded = events.clone();
    let mut pending: Vec<JsonValue> = field(scenario, "actions").as_array().unwrap().clone();
    agent.subscribe(move |event: &AgentEvent| {
        let value = event.to_json();
        if let Some(index) = pending.iter().position(|action| triggers(action, &value)) {
            apply_action(&pending.remove(index), &control);
        }
        recorded.lock().unwrap().push(value);
    });

    agent
        .prompt_text(field(scenario, "prompt").as_str().unwrap(), Vec::new())
        .await;

    let expected_events = normalize(field(scenario, "events").clone());
    let actual_events = normalize(JsonValue::Array(events.lock().unwrap().clone()));
    let expected = expected_events.as_array().unwrap();
    let actual = actual_events.as_array().unwrap();
    for (index, (exp, act)) in expected.iter().zip(actual).enumerate() {
        assert_eq!(act, exp, "{name}: event {index}");
    }
    assert_eq!(actual.len(), expected.len(), "{name}: event count");

    let expected_contexts = normalize(JsonValue::Array(
        field(scenario, "calls")
            .as_array()
            .unwrap()
            .iter()
            .map(|call| field(call, "context").clone())
            .collect(),
    ));
    assert_eq!(
        normalize(JsonValue::Array(contexts.lock().unwrap().clone())),
        expected_contexts,
        "{name}: provider transcripts"
    );

    let state = field(scenario, "state");
    assert_eq!(
        normalize(agent.messages.to_json()),
        normalize(field(state, "messages").clone()),
        "{name}: messages"
    );
    assert_eq!(
        agent.error_message.as_deref(),
        state.get("errorMessage").and_then(JsonValue::as_str),
        "{name}: errorMessage"
    );
}

fn replay_named(name: &str) {
    ultron_async::block_on(async {
        let fixture = fixture();
        let scenario = field(&fixture, "scenarios")
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item.get("name").and_then(JsonValue::as_str) == Some(name))
            .expect(name);
        replay(scenario).await;
    });
}

#[test]
fn text_turn() {
    replay_named("text");
}

#[test]
fn tool_round_trip() {
    replay_named("tool_round_trip");
}

#[test]
fn parallel_tools_with_error() {
    replay_named("two_tools_parallel");
}

#[test]
fn abort_mid_stream() {
    replay_named("abort_mid_stream");
}

#[test]
fn steering_all() {
    replay_named("steering");
}

#[test]
fn steering_one_at_a_time() {
    replay_named("steering_one_at_a_time");
}

#[test]
fn provider_error() {
    replay_named("provider_error");
}

#[test]
fn exhausted_provider_error() {
    replay_named("no_response_queued");
}

#[test]
fn length_stop_fails_tools() {
    replay_named("length_stop");
}

#[test]
fn terminating_tool_batch() {
    replay_named("terminate");
}

#[test]
fn mixed_terminate_batch() {
    replay_named("terminate_mixed");
}

#[test]
fn declares_tool_changes() {
    replay_named("tools_added_later");
}

/// Recorded scenarios of upstream seams this port does not have: sequential tool execution and
/// follow-up messages (nothing in the product runs tools one at a time or queues a follow-up).
const NOT_PORTED: [&str; 4] = [
    "two_tools_sequential",
    "follow_up",
    "abort_with_queued_follow_up",
    "abort_during_sequential_tools",
];

#[test]
fn covers_loop_scenarios() {
    let fixture = fixture();
    let names: Vec<&str> = field(&fixture, "scenarios")
        .as_array()
        .unwrap()
        .iter()
        .map(|item| field(item, "name").as_str().unwrap())
        .filter(|name| !NOT_PORTED.contains(name))
        .collect();
    assert_eq!(
        names,
        [
            "text",
            "tool_round_trip",
            "two_tools_parallel",
            "abort_mid_stream",
            "steering",
            "steering_one_at_a_time",
            "provider_error",
            "no_response_queued",
            "length_stop",
            "terminate",
            "terminate_mixed",
            "tools_added_later"
        ]
    );
}

use std::sync::Arc;

use ai_types::http::BoxFuture;
use ai_types::{
    AbortSignal, AssistantMessage, AssistantMessageEvent, EventSink, Message, Model, ToolCall,
    ToolResultMessage, TranscriptContext, Usage, UserContent,
};
use ultron_json::{JsonEncode, JsonMap, JsonValue, impl_json_struct};

/// A transcript message. Upstream allows app-specific message kinds; none exist in Rust yet.
pub type AgentMessage = Message;

/// What a tool returns. `terminate` on every result of a batch ends the run after it.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentToolResult {
    pub content: Vec<UserContent>,
    pub details: JsonValue,
    pub usage: Option<Usage>,
    pub terminate: Option<bool>,
}

impl_json_struct!(AgentToolResult {
    required content: "content",
    required details: "details",
    optional usage: "usage",
    optional terminate: "terminate",
});

impl AgentToolResult {
    pub(crate) fn error(message: impl Into<String>) -> Self {
        AgentToolResult {
            content: vec![UserContent::Text(ai_types::TextContent {
                text: message.into(),
                text_signature: None,
            })],
            details: JsonValue::Object(JsonMap::new()),
            usage: None,
            terminate: None,
        }
    }
}

/// Receives partial results while a tool runs (`tool_execution_update`).
pub type ToolUpdate<'a> = dyn Fn(AgentToolResult) + Send + Sync + 'a;

/// An executable tool. `Err` is a thrown error: it becomes an error result with the message as text.
pub trait AgentTool: Send + Sync {
    /// The declaration the model sees.
    fn tool(&self) -> &ai_types::Tool;

    fn execute<'a>(
        &'a self,
        tool_call_id: &'a str,
        args: JsonValue,
        signal: &'a AbortSignal,
        on_update: &'a ToolUpdate<'a>,
    ) -> BoxFuture<'a, Result<AgentToolResult, String>>;
}

/// `StreamFn`: one model response, events to `sink`, the final message returned (errors are messages).
pub trait StreamFn: Send + Sync {
    fn stream<'a>(
        &'a self,
        model: &'a Model,
        context: &'a TranscriptContext,
        options: &'a ai_types::SimpleStreamOptions,
        sink: &'a mut EventSink<'_>,
    ) -> BoxFuture<'a, AssistantMessage>;
}

#[derive(Clone, Default)]
pub struct AgentContext {
    pub messages: Vec<AgentMessage>,
    pub tools: Vec<Arc<dyn AgentTool>>,
}

/// Polls queued messages; called between turns.
pub type MessageSource = Box<dyn FnMut() -> Vec<AgentMessage> + Send>;

/// What `beforeToolCall` sees: the call as the model sent it and its validated arguments.
pub struct BeforeToolCallContext<'a> {
    pub assistant_message: &'a AssistantMessage,
    pub tool_call: &'a ToolCall,
    pub args: &'a JsonValue,
    pub context: &'a AgentContext,
}

/// `beforeToolCall`'s decision: `block` fails the call with `reason`
/// (default "Tool execution was blocked"); `terminate` marks that error result as ending the run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BeforeToolCallResult {
    pub block: bool,
    pub reason: Option<String>,
    pub terminate: Option<bool>,
}

/// Runs after validation, before execution. `Err` is a thrown error: the call fails with the message
/// as text.
pub type BeforeToolCall = Arc<
    dyn for<'a> Fn(
            BeforeToolCallContext<'a>,
            &'a AbortSignal,
        ) -> BoxFuture<'a, Result<Option<BeforeToolCallResult>, String>>
        + Send
        + Sync,
>;

pub struct AgentLoopConfig {
    pub model: Model,
    /// `None` is thinking off.
    pub reasoning: Option<String>,
    pub session_id: Option<String>,
    pub api_key: Option<String>,
    pub get_steering_messages: Option<MessageSource>,
    pub before_tool_call: Option<BeforeToolCall>,
}

impl AgentLoopConfig {
    pub fn new(model: Model) -> Self {
        AgentLoopConfig {
            model,
            reasoning: None,
            session_id: None,
            api_key: None,
            get_steering_messages: None,
            before_tool_call: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "events are short-lived; boxing every message would cost more than it saves"
)]
pub enum AgentEvent {
    AgentStart,
    AgentEnd {
        messages: Vec<AgentMessage>,
    },
    TurnStart,
    TurnEnd {
        message: AgentMessage,
        tool_results: Vec<ToolResultMessage>,
    },
    MessageStart {
        message: AgentMessage,
    },
    MessageUpdate {
        message: AgentMessage,
        assistant_message_event: AssistantMessageEvent,
    },
    MessageEnd {
        message: AgentMessage,
    },
    ToolExecutionStart {
        tool_call_id: String,
        tool_name: String,
        args: JsonValue,
    },
    ToolExecutionUpdate {
        tool_call_id: String,
        tool_name: String,
        args: JsonValue,
        partial_result: AgentToolResult,
    },
    ToolExecutionEnd {
        tool_call_id: String,
        tool_name: String,
        result: AgentToolResult,
        is_error: bool,
    },
}

fn tagged_event(kind: &str) -> JsonMap {
    let mut map = JsonMap::new();
    map.insert(String::from("type"), JsonValue::String(String::from(kind)));
    map
}

impl JsonEncode for AgentEvent {
    fn to_json(&self) -> JsonValue {
        match self {
            AgentEvent::AgentStart => JsonValue::Object(tagged_event("agent_start")),
            AgentEvent::AgentEnd { messages } => {
                let mut map = tagged_event("agent_end");
                map.insert(String::from("messages"), messages.to_json());
                JsonValue::Object(map)
            }
            AgentEvent::TurnStart => JsonValue::Object(tagged_event("turn_start")),
            AgentEvent::TurnEnd {
                message,
                tool_results,
            } => {
                let mut map = tagged_event("turn_end");
                map.insert(String::from("message"), message.to_json());
                map.insert(String::from("toolResults"), tool_results.to_json());
                JsonValue::Object(map)
            }
            AgentEvent::MessageStart { message } => {
                let mut map = tagged_event("message_start");
                map.insert(String::from("message"), message.to_json());
                JsonValue::Object(map)
            }
            AgentEvent::MessageUpdate {
                message,
                assistant_message_event,
            } => {
                let mut map = tagged_event("message_update");
                map.insert(String::from("message"), message.to_json());
                map.insert(
                    String::from("assistantMessageEvent"),
                    assistant_message_event.to_json(),
                );
                JsonValue::Object(map)
            }
            AgentEvent::MessageEnd { message } => {
                let mut map = tagged_event("message_end");
                map.insert(String::from("message"), message.to_json());
                JsonValue::Object(map)
            }
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => {
                let mut map = tagged_event("tool_execution_start");
                map.insert(String::from("toolCallId"), tool_call_id.to_json());
                map.insert(String::from("toolName"), tool_name.to_json());
                map.insert(String::from("args"), args.clone());
                JsonValue::Object(map)
            }
            AgentEvent::ToolExecutionUpdate {
                tool_call_id,
                tool_name,
                args,
                partial_result,
            } => {
                let mut map = tagged_event("tool_execution_update");
                map.insert(String::from("toolCallId"), tool_call_id.to_json());
                map.insert(String::from("toolName"), tool_name.to_json());
                map.insert(String::from("args"), args.clone());
                map.insert(String::from("partialResult"), partial_result.to_json());
                JsonValue::Object(map)
            }
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                is_error,
            } => {
                let mut map = tagged_event("tool_execution_end");
                map.insert(String::from("toolCallId"), tool_call_id.to_json());
                map.insert(String::from("toolName"), tool_name.to_json());
                map.insert(String::from("result"), result.to_json());
                map.insert(String::from("isError"), is_error.to_json());
                JsonValue::Object(map)
            }
        }
    }
}

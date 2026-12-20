use std::future::poll_fn;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use ai_types::http::BoxFuture;
use ai_types::transcript::{current_tools, normalize_context};
use ai_types::{
    AbortSignal, AssistantContent, AssistantMessage, AssistantMessageEvent, Context, Message,
    SimpleStreamOptions, StopReason, StreamOptions, SystemContent, SystemMessage, Tool, ToolCall,
    ToolReference, ToolResultMessage,
};
use jsonschema::validate_tool_arguments;
use ultron_json::{JsonValue, to_json_string};

use crate::types::{
    AgentContext, AgentEvent, AgentLoopConfig, AgentMessage, AgentTool, AgentToolResult,
    BeforeToolCallContext, StreamFn,
};

pub(crate) struct Emit<'a>(Mutex<&'a mut (dyn FnMut(AgentEvent) + Send)>);

impl Emit<'_> {
    fn emit(&self, event: AgentEvent) {
        let mut sink = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (*sink)(event);
    }
}

/// `runAgentLoop`: add `prompts` (after declaring tool changes) and run until the agent stops.
/// Returns the new messages.
pub async fn agent_loop(
    prompts: Vec<AgentMessage>,
    context: AgentContext,
    config: AgentLoopConfig,
    emit: &mut (dyn FnMut(AgentEvent) + Send),
    signal: &AbortSignal,
    stream_fn: &dyn StreamFn,
) -> Vec<AgentMessage> {
    let emit = Emit(Mutex::new(emit));
    let initial = declare_tool_changes(&context, prompts);
    let mut new_messages = initial.clone();
    let mut current = context;
    current.messages.extend(initial.iter().cloned());

    emit.emit(AgentEvent::AgentStart);
    emit.emit(AgentEvent::TurnStart);
    for message in initial {
        emit.emit(AgentEvent::MessageStart {
            message: message.clone(),
        });
        emit.emit(AgentEvent::MessageEnd { message });
    }

    run_loop(current, &mut new_messages, config, signal, &emit, stream_fn).await;
    new_messages
}

fn poll_messages(source: &mut Option<crate::types::MessageSource>) -> Vec<AgentMessage> {
    source.as_mut().map_or_else(Vec::new, |get| get())
}

async fn run_loop(
    mut context: AgentContext,
    new_messages: &mut Vec<AgentMessage>,
    mut config: AgentLoopConfig,
    signal: &AbortSignal,
    emit: &Emit<'_>,
    stream_fn: &dyn StreamFn,
) {
    let mut first_turn = true;
    let mut pending = poll_messages(&mut config.get_steering_messages);
    let mut has_more_tool_calls = true;

    while has_more_tool_calls || !pending.is_empty() {
        if !first_turn {
            emit.emit(AgentEvent::TurnStart);
        }
        first_turn = false;

        let queued = declare_tool_changes(&context, std::mem::take(&mut pending));
        for message in queued {
            emit.emit(AgentEvent::MessageStart {
                message: message.clone(),
            });
            emit.emit(AgentEvent::MessageEnd {
                message: message.clone(),
            });
            context.messages.push(message.clone());
            new_messages.push(message);
        }

        let message =
            stream_assistant_response(&mut context, &config, signal, emit, stream_fn).await;
        new_messages.push(Message::Assistant(message.clone()));

        if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
            emit.emit(AgentEvent::TurnEnd {
                message: Message::Assistant(message),
                tool_results: Vec::new(),
            });
            emit.emit(AgentEvent::AgentEnd {
                messages: new_messages.clone(),
            });
            return;
        }

        let tool_calls = extract_tool_calls(&message);
        has_more_tool_calls = false;
        let mut tool_results = Vec::new();

        if !tool_calls.is_empty() {
            let batch = run_tool_batch(&context, &message, &tool_calls, &config, signal, emit)
                .await;
            has_more_tool_calls = !batch.terminate;
            for result in &batch.messages {
                context.messages.push(Message::ToolResult(result.clone()));
                new_messages.push(Message::ToolResult(result.clone()));
            }
            tool_results = batch.messages;
        }

        emit.emit(AgentEvent::TurnEnd {
            message: Message::Assistant(message),
            tool_results,
        });
        pending = poll_messages(&mut config.get_steering_messages);
    }

    emit.emit(AgentEvent::AgentEnd {
        messages: new_messages.clone(),
    });
}

fn extract_tool_calls(message: &AssistantMessage) -> Vec<ToolCall> {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            AssistantContent::ToolCall(call) => Some(call.clone()),
            _ => None,
        })
        .collect()
}

async fn run_tool_batch(
    context: &AgentContext,
    message: &AssistantMessage,
    tool_calls: &[ToolCall],
    config: &AgentLoopConfig,
    signal: &AbortSignal,
    emit: &Emit<'_>,
) -> Batch {
    if message.stop_reason == StopReason::Length {
        fail_truncated_tool_calls(tool_calls, emit)
    } else {
        execute_tool_calls(context, message, tool_calls, config, signal, emit).await
    }
}

/// `declareToolChanges`: make the transcript's declared tools equal `context.tools` by putting
/// `toolsAdded` / `toolsRemoved` on the last pending system message, or on a new one before the
/// first non-system pending message.
pub(crate) fn declare_tool_changes(
    context: &AgentContext,
    pending: Vec<AgentMessage>,
) -> Vec<AgentMessage> {
    let system_index = pending
        .iter()
        .rposition(|msg| matches!(msg, Message::System(_)));

    let baseline: Vec<AgentMessage> = pending
        .iter()
        .enumerate()
        .map(|(idx, msg)| match msg {
            Message::System(sys) if Some(idx) == system_index => {
                Message::System(with_tool_changes(sys, Vec::new(), Vec::new()))
            }
            other => other.clone(),
        })
        .collect();

    let mut transcript = context.messages.clone();
    transcript.extend(baseline.iter().cloned());

    let executable: Vec<Tool> = context.tools.iter().map(|tool| tool.tool().clone()).collect();
    let (added, removed) = tool_state_changes(&current_tools(&transcript), &executable);
    let unchanged = added.is_empty() && removed.is_empty();

    if let Some(index) = system_index {
        let Message::System(system) = &pending[index] else {
            unreachable!()
        };
        let declares = system.tools_added.as_ref().is_some_and(|list| !list.is_empty())
            || system
                .tools_removed
                .as_ref()
                .is_some_and(|list| !list.is_empty());
        if unchanged && !declares {
            return pending;
        }
        let update = with_tool_changes(system, added, removed);
        let mut out = baseline;
        out[index] = Message::System(update);
        return out;
    }

    if unchanged {
        return pending;
    }

    let empty = SystemMessage {
        content: SystemContent::Text(String::new()),
        sections: None,
        tools_added: None,
        tools_removed: None,
        timestamp: jsrt::date::now_ms(),
    };
    let update = Message::System(with_tool_changes(&empty, added, removed));
    let insert_at = pending
        .iter()
        .position(|msg| !matches!(msg, Message::System(_)))
        .unwrap_or(pending.len());

    let mut out = pending;
    out.insert(insert_at, update);
    out
}

fn with_tool_changes(
    message: &SystemMessage,
    added: Vec<Tool>,
    removed: Vec<ToolReference>,
) -> SystemMessage {
    SystemMessage {
        tools_added: (!added.is_empty()).then_some(added),
        tools_removed: (!removed.is_empty()).then_some(removed),
        ..message.clone()
    }
}

/// `getToolStateChanges`: a changed definition is a removal plus an addition. Declarations
/// compare by their JSON text, as upstream's `declarationsEqual`.
fn tool_state_changes(previous: &[Tool], current: &[Tool]) -> (Vec<Tool>, Vec<ToolReference>) {
    let same = |lhs: &Tool, rhs: &Tool| to_json_string(lhs) == to_json_string(rhs);

    let added = current
        .iter()
        .filter(|tool| {
            !previous
                .iter()
                .any(|prev| prev.name == tool.name && same(prev, tool))
        })
        .cloned()
        .collect();

    let removed = previous
        .iter()
        .filter(|tool| {
            !current
                .iter()
                .any(|curr| curr.name == tool.name && same(tool, curr))
        })
        .map(|tool| ToolReference {
            name: tool.name.clone(),
        })
        .collect();

    (added, removed)
}

/// `streamAssistantResponse`: the in-progress message is the last context message while streaming.
async fn stream_assistant_response(
    context: &mut AgentContext,
    config: &AgentLoopConfig,
    signal: &AbortSignal,
    emit: &Emit<'_>,
    stream_fn: &dyn StreamFn,
) -> AssistantMessage {
    let llm_context = normalize_context(&Context {
        system_prompt: None,
        messages: context.messages.clone(),
        tools: None,
    });
    let options = SimpleStreamOptions {
        base: StreamOptions {
            api_key: config.api_key.clone(),
            session_id: config.session_id.clone(),
            signal: Some(signal.clone()),
            ..Default::default()
        },
        reasoning: config.reasoning.clone(),
        ..Default::default()
    };

    let messages = &mut context.messages;
    let mut added_partial = false;
    let mut sink = |event: &AssistantMessageEvent| {
        if let AssistantMessageEvent::Start { partial } = event {
            messages.push(Message::Assistant(partial.clone()));
            added_partial = true;
            emit.emit(AgentEvent::MessageStart {
                message: Message::Assistant(partial.clone()),
            });
            return;
        }
        let Some(partial) = event.partial() else {
            return;
        };
        if !added_partial {
            return;
        }
        let message = Message::Assistant(partial.clone());
        if let Some(last) = messages.last_mut() {
            *last = message.clone();
        }
        emit.emit(AgentEvent::MessageUpdate {
            message,
            assistant_message_event: event.clone(),
        });
    };

    let final_message = stream_fn
        .stream(&config.model, &llm_context, &options, &mut sink)
        .await;
    let message = Message::Assistant(final_message.clone());

    if added_partial {
        if let Some(last) = context.messages.last_mut() {
            *last = message.clone();
        }
    } else {
        context.messages.push(message.clone());
        emit.emit(AgentEvent::MessageStart {
            message: message.clone(),
        });
    }
    emit.emit(AgentEvent::MessageEnd { message });
    final_message
}

struct Batch {
    messages: Vec<ToolResultMessage>,
    terminate: bool,
}

struct Finalized {
    call: ToolCall,
    result: AgentToolResult,
    is_error: bool,
}

/// A `length` stop may have truncated every tool call's arguments: none run.
fn fail_truncated_tool_calls(calls: &[ToolCall], emit: &Emit<'_>) -> Batch {
    let mut messages = Vec::new();
    for call in calls {
        emit_start(call, emit);
        let reason = format!(
            "Tool call \"{}\" was not executed: the response hit the output token limit, \
             so its arguments may be truncated. Re-issue the tool call with complete arguments.",
            call.name
        );
        let finalized = Finalized {
            call: call.clone(),
            result: AgentToolResult::error(reason),
            is_error: true,
        };
        emit_end(&finalized, emit);

        let message = tool_result_message(&finalized);
        emit_result_message(&message, emit);
        messages.push(message);
    }

    Batch {
        messages,
        terminate: false,
    }
}

fn emit_start(call: &ToolCall, emit: &Emit<'_>) {
    emit.emit(AgentEvent::ToolExecutionStart {
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        args: call.arguments.clone(),
    });
}

fn emit_end(finalized: &Finalized, emit: &Emit<'_>) {
    emit.emit(AgentEvent::ToolExecutionEnd {
        tool_call_id: finalized.call.id.clone(),
        tool_name: finalized.call.name.clone(),
        result: finalized.result.clone(),
        is_error: finalized.is_error,
    });
}

fn emit_result_message(message: &ToolResultMessage, emit: &Emit<'_>) {
    emit.emit(AgentEvent::MessageStart {
        message: Message::ToolResult(message.clone()),
    });
    emit.emit(AgentEvent::MessageEnd {
        message: Message::ToolResult(message.clone()),
    });
}

fn tool_result_message(finalized: &Finalized) -> ToolResultMessage {
    ToolResultMessage {
        tool_call_id: finalized.call.id.clone(),
        tool_name: finalized.call.name.clone(),
        content: finalized.result.content.clone(),
        details: Some(finalized.result.details.clone()).filter(|detail| !detail.is_null()),
        usage: finalized.result.usage.clone(),
        is_error: finalized.is_error,
        timestamp: jsrt::date::now_ms(),
    }
}

fn should_terminate(finalized: &[Finalized]) -> bool {
    !finalized.is_empty()
        && finalized
            .iter()
            .all(|entry| entry.result.terminate == Some(true))
}

async fn execute_tool_calls(
    context: &AgentContext,
    assistant: &AssistantMessage,
    calls: &[ToolCall],
    config: &AgentLoopConfig,
    signal: &AbortSignal,
    emit: &Emit<'_>,
) -> Batch {
    let mut slots: Vec<Option<Finalized>> = Vec::new();
    let mut running: Vec<BoxFuture<'_, (usize, Finalized)>> = Vec::new();

    for call in calls {
        emit_start(call, emit);
        match prepare_tool_call(context, assistant, call, config, signal).await {
            Prepared::Immediate(done) => {
                emit_end(&done, emit);
                slots.push(Some(*done));
            }
            Prepared::Ready { tool, args } => {
                let index = slots.len();
                running.push(Box::pin(async move {
                    let done = run_prepared_call(call, tool, &args, signal, emit).await;
                    emit_end(&done, emit);
                    (index, done)
                }));
                slots.push(None);
            }
        }
        if signal.aborted() {
            break;
        }
    }

    for (index, done) in join_all(running).await {
        slots[index] = Some(done);
    }

    let finalized: Vec<Finalized> = slots.into_iter().flatten().collect();
    let mut messages = Vec::new();
    for done in &finalized {
        let message = tool_result_message(done);
        emit_result_message(&message, emit);
        messages.push(message);
    }

    Batch {
        terminate: should_terminate(&finalized),
        messages,
    }
}

async fn run_prepared_call(
    call: &ToolCall,
    tool: &Arc<dyn AgentTool>,
    args: &JsonValue,
    signal: &AbortSignal,
    emit: &Emit<'_>,
) -> Finalized {
    if signal.aborted() {
        return immediate(call, "Operation aborted");
    }
    let executed = execute_prepared(call, tool, args, signal, emit).await;
    finalize(call, executed)
}

/// Polls every future until all finish, in completion order.
async fn join_all<T>(mut futures: Vec<BoxFuture<'_, T>>) -> Vec<T> {
    let mut out = Vec::new();
    poll_fn(|cx| {
        let mut idx = 0;
        while idx < futures.len() {
            if let Poll::Ready(value) = futures[idx].as_mut().poll(cx) {
                drop(futures.remove(idx));
                out.push(value);
            } else {
                idx += 1;
            }
        }
        if futures.is_empty() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    out
}

enum Prepared<'c> {
    Immediate(Box<Finalized>),
    Ready {
        tool: &'c Arc<dyn AgentTool>,
        args: JsonValue,
    },
}

fn immediate(call: &ToolCall, message: impl Into<String>) -> Finalized {
    Finalized {
        call: call.clone(),
        result: AgentToolResult::error(message),
        is_error: true,
    }
}

/// `prepareToolCall`: find the tool, validate and coerce the arguments against its
/// schema (`validateToolArguments`, same error text), then ask `beforeToolCall`. Anything that
/// fails or blocks is an immediate error result.
async fn prepare_tool_call<'c>(
    context: &'c AgentContext,
    assistant: &AssistantMessage,
    call: &ToolCall,
    config: &AgentLoopConfig,
    signal: &AbortSignal,
) -> Prepared<'c> {
    let Some(tool) = context.tools.iter().find(|entry| entry.tool().name == call.name) else {
        let missing = format!("Tool {} not found", call.name);
        return Prepared::Immediate(Box::new(immediate(call, missing)));
    };

    let args = match validate_tool_arguments(&call.name, &tool.tool().parameters, &call.arguments) {
        Ok(args) => args,
        Err(message) => return Prepared::Immediate(Box::new(immediate(call, message))),
    };

    if let Some(before) = &config.before_tool_call
        && let Some(blocked) = run_before_hook(before, context, assistant, call, &args, signal).await
    {
        return Prepared::Immediate(Box::new(blocked));
    }

    if signal.aborted() {
        return Prepared::Immediate(Box::new(immediate(call, "Operation aborted")));
    }

    Prepared::Ready { tool, args }
}

async fn run_before_hook(
    before: &crate::types::BeforeToolCall,
    context: &AgentContext,
    assistant: &AssistantMessage,
    call: &ToolCall,
    args: &JsonValue,
    signal: &AbortSignal,
) -> Option<Finalized> {
    let hook_ctx = BeforeToolCallContext {
        assistant_message: assistant,
        tool_call: call,
        args,
        context,
    };
    let decision = match before(hook_ctx, signal).await {
        Ok(decision) => decision,
        Err(message) => return Some(immediate(call, message)),
    };

    if signal.aborted() {
        return Some(immediate(call, "Operation aborted"));
    }

    let decision = decision.filter(|item| item.block)?;
    let reason = decision
        .reason
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "Tool execution was blocked".into());

    let mut done = immediate(call, reason);
    if decision.terminate == Some(true) {
        done.result.terminate = Some(true);
    }
    Some(done)
}

/// `executePreparedToolCall`: run the tool with the validated arguments; a thrown error is an
/// error result.
async fn execute_prepared(
    call: &ToolCall,
    tool: &Arc<dyn AgentTool>,
    args: &JsonValue,
    signal: &AbortSignal,
    emit: &Emit<'_>,
) -> (AgentToolResult, bool) {
    let on_update = |partial: AgentToolResult| {
        emit.emit(AgentEvent::ToolExecutionUpdate {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            args: call.arguments.clone(),
            partial_result: partial,
        });
    };
    match tool.execute(&call.id, args.clone(), signal, &on_update).await {
        Ok(result) => (result, false),
        Err(message) => (AgentToolResult::error(message), true),
    }
}

/// `finalizeExecutedToolCall` without an `afterToolCall` hook: the executed result as it is.
fn finalize(call: &ToolCall, (result, is_error): (AgentToolResult, bool)) -> Finalized {
    Finalized {
        call: call.clone(),
        result,
        is_error,
    }
}

//! `claude-code/<id>` requests that declare tools run on the Claude subscription.

use super::{Env, catalog, process};
use ai_types::transcript::current_tools;
use ai_types::types::{
    AssistantMessage, AssistantMessageEvent, EventSink, Model, StopReason, TranscriptContext,
};

/// Routing destination for a `claude-code` request declaring tools.
#[derive(Debug, Clone, PartialEq)]
pub enum Route {
    /// Run as this `claude-subscription` model.
    Subscription(Box<Model>),
    /// Refuse with this error (a backend override is set).
    Refused(String),
}

/// Error message for a `claude-code` request with tools while backend overrides are set; names
/// variables, never values.
pub fn backend_error(model: &Model, overrides: &[&str]) -> String {
    let verb = if overrides.len() == 1 { "is" } else { "are" };
    let joined = overrides.join(", ");
    format!(
        concat!(
            "{}/{} cannot run a lane with tools while {} {} set: ",
            "tool lanes on Claude Code run on the Claude subscription (claude-subscription), ",
            "which uses only the Claude Code login, not that backend. With this backend, ",
            "run Claude Code as the root agent with `ultron claude`, or use a model that is ",
            "not claude-code for this lane.",
        ),
        model.provider, model.id, joined, verb,
    )
}

/// Computes the route for a request: `None` leaves it on `claude -p`.
pub fn route(
    model: &Model,
    context: &TranscriptContext,
    env: impl FnOnce() -> Env,
) -> Option<Route> {
    if model.api != crate::claude_code::API || current_tools(&context.messages).is_empty() {
        return None;
    }
    let overrides = process::conflicts(&env());
    if !overrides.is_empty() {
        return Some(Route::Refused(backend_error(model, &overrides)));
    }
    catalog::model(&model.id).map(|sub_model| Route::Subscription(Box::new(sub_model)))
}

/// Ends a refused request's stream with `Start` then `Error`.
pub fn refuse(model: &Model, error: String, sink: &mut EventSink<'_>) -> AssistantMessage {
    let mut message = AssistantMessage::pending(model, jsrt::date::now_ms());
    sink(&AssistantMessageEvent::Start {
        partial: message.clone(),
    });
    message.stop_reason = StopReason::Error;
    message.error_message = Some(error);
    sink(&AssistantMessageEvent::Error {
        reason: StopReason::Error,
        error: message.clone(),
    });
    message
}

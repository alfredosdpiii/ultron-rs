//! `streamSimple` dispatch by `model.api` over every ported API implementation
//! (`providers/all.ts`), with Cloudflare placeholders materialized from the request env first.
//! Claude subscription and Claude Code calls route through the caller's [`Router`].

use crate::claude_code_cli::{self, ClaudeCodeOptions};
use crate::claude_subscription::fallback::Router;
use crate::cloudflare::resolve_cloudflare_model;
use crate::http::Transport;
use crate::options::SimpleStreamOptions;
use crate::types::{AssistantMessage, EventSink, Model, TranscriptContext};
use crate::{
    anthropic, antigravity, azure_openai_responses, bedrock, google, google_vertex, mistral,
    openai_codex_responses, openai_completions, openai_responses, pi_messages,
};

/// The API ids this crate implements.
pub const APIS: &[&str] = &[
    "anthropic-messages",
    "openai-completions",
    "openai-responses",
    "azure-openai-responses",
    "openai-codex-responses",
    "google-generative-ai",
    "google-vertex",
    "mistral-conversations",
    "bedrock-converse-stream",
    "pi-messages",
    crate::claude_code::API,
    "claude-subscription",
    crate::models::ANTIGRAVITY_API,
];

/// [`stream_simple_routed`] through the process's global router.
pub async fn stream_simple(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> Result<AssistantMessage, String> {
    let router = crate::claude_subscription::fallback::global();
    stream_simple_routed(&router, model, context, options, transport, sink).await
}

pub async fn stream_simple_routed(
    router: &Router,
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> Result<AssistantMessage, String> {
    let with_session;
    let options = match opencode_session_options(model, options) {
        Some(updated) => {
            with_session = updated;
            &with_session
        }
        None => options,
    };

    let resolved;
    let model = if model.provider.starts_with("cloudflare-") {
        resolved = resolve_cloudflare_model(model, options.base.env.as_ref());
        &resolved
    } else {
        model
    };

    dispatch_api(router, model, context, options, transport, sink).await
}

async fn dispatch_api(
    router: &Router,
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> Result<AssistantMessage, String> {
    match model.api.as_str() {
        "anthropic-messages" => {
            anthropic::stream_simple(model, context, options, transport, sink).await
        }
        "openai-completions" => {
            openai_completions::stream_simple(model, context, options, transport, sink).await
        }
        "openai-responses" => {
            openai_responses::stream_simple(model, context, options, transport, sink).await
        }
        "azure-openai-responses" => {
            azure_openai_responses::stream_simple(model, context, options, transport, sink).await
        }
        "openai-codex-responses" => {
            openai_codex_responses::stream_simple(model, context, options, transport, sink).await
        }
        "google-generative-ai" => {
            google::stream_simple(model, context, options, transport, sink).await
        }
        "google-vertex" => {
            google_vertex::stream_simple(model, context, options, transport, sink).await
        }
        _ => dispatch_extended_api(router, model, context, options, transport, sink).await,
    }
}

async fn dispatch_extended_api(
    router: &Router,
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> Result<AssistantMessage, String> {
    match model.api.as_str() {
        "mistral-conversations" => {
            mistral::stream_simple(model, context, options, transport, sink).await
        }
        "bedrock-converse-stream" => {
            Ok(bedrock::stream_simple(model, context, options, transport, sink).await)
        }
        "pi-messages" => {
            Ok(pi_messages::stream_simple(model, context, options, transport, sink).await)
        }
        crate::models::ANTIGRAVITY_API => {
            antigravity::stream_simple(model, context, options, sink).await
        }
        crate::claude_code::API => stream_claude_code(router, model, context, options, sink).await,
        "claude-subscription" => Ok(router.stream(model, context, options, transport, sink).await),
        other => Err(format!("No API implementation for \"{other}\"")),
    }
}

async fn stream_claude_code(
    router: &Router,
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    sink: &mut EventSink<'_>,
) -> Result<AssistantMessage, String> {
    if let Some(message) = router.stream_claude_code(model, context, options, sink).await {
        return Ok(message);
    }

    let options = ClaudeCodeOptions {
        base: options.clone(),
        json_schema: None,
    };
    Ok(claude_code_cli::stream_simple(model, context, &options, sink).await)
}

/// OpenCode's per-conversation routing header (`providers/opencode-headers.ts`).
const OPENCODE_SESSION_HEADER: &str = "x-opencode-session";

/// OpenCode Zen and OpenCode Go requests carry `x-opencode-session: <sessionId>` unless
/// the caller already set that header (any case); returns `None` when nothing changes.
fn opencode_session_options(
    model: &Model,
    options: &SimpleStreamOptions,
) -> Option<SimpleStreamOptions> {
    if !matches!(model.provider.as_str(), "opencode" | "opencode-go") {
        return None;
    }

    let session = options.base.session_id.as_ref().filter(|id| !id.is_empty())?;
    let has_header = options
        .base
        .headers
        .iter()
        .flatten()
        .any(|(name, _)| name.eq_ignore_ascii_case(OPENCODE_SESSION_HEADER));
    if has_header {
        return None;
    }

    let mut updated = options.clone();
    updated
        .base
        .headers
        .get_or_insert_default()
        .insert(OPENCODE_SESSION_HEADER.into(), Some(session.clone()));
    Some(updated)
}

#[cfg(test)]
#[test]
fn stream_simple_routed_is_send() {
    fn check<'a>(
        router: &'a Router,
        model: &'a Model,
        context: &'a TranscriptContext,
        options: &'a SimpleStreamOptions,
        transport: &'a dyn Transport,
        sink: &'a mut EventSink<'a>,
    ) -> impl std::future::Future<Output = Result<AssistantMessage, String>> + Send + 'a {
        stream_simple_routed(router, model, context, options, transport, sink)
    }
    let _ = check;
}

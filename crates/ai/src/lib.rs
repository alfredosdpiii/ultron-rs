//! Unified facade for the `ultron-ai` provider layer: re-exports all split `ai-*` crates
//! (types, catalog, auth, Anthropic, OpenAI, Google/Bedrock/Mistral, Claude Code/Subscription)
//! and dispatches `stream_simple` across every supported API.

#![forbid(unsafe_code)]

pub mod dispatch;

pub use ai_anthropic::{anthropic, cloudflare, pi_messages};
pub use ai_auth::{
    auth, google_auth, oauth, oauth_flow, oauth_kimi, oauth_login, oauth_meta, oauth_openrouter,
    oauth_radius, oauth_xai,
};
pub use ai_catalog::{
    constrained, images, model_config, model_refresh, model_registry, model_resolver, models,
};
pub use ai_claude_sub::{claude_code, claude_code_cli, claude_subscription, web_search};
pub use ai_google_bedrock::{
    antigravity, aws, aws_credentials, bedrock, google, google_shared, google_vertex, mistral,
};
pub use ai_openai::{
    azure_openai_responses,
    openai_codex_responses,
    openai_completions,
    openai_responses,
    websocket,
};
pub use ai_types::{
    AbortSignal, Body, HttpRequest, HttpResponse, ReqwestTransport, SimpleStreamOptions,
    StreamOptions, ThinkingBudgets, Transport, env, http, json, jsutil, net, options, overflow,
    retry, sse, transcript, types,
};
pub use ai_types::types::*;

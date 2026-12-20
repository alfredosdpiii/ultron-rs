//! Claude Code CLI transport (`claude-code` / `claude-code-cli`), Claude Subscription provider
//! (`claude-subscription` with loopback admission relay, history replay, inert MCP inventory,
//! usage-limit detection, and API-credits fallback), and native provider web search/fetch.

#![forbid(unsafe_code)]

pub(crate) mod async_ext;
pub(crate) mod json_ext;

pub mod claude_code;
pub mod claude_code_cli;
pub mod claude_subscription;
pub mod web_search;

//! OpenAI provider family: Chat Completions, Responses, Azure OpenAI Responses, OpenAI Codex
//! Responses (SSE + WebSocket), and the HTTP/1.1 WebSocket client transport.

#![forbid(unsafe_code)]

pub mod azure_openai_responses;
pub mod constrained;
pub mod openai_codex_responses;
pub mod openai_completions;
pub mod openai_responses;
pub mod provider;
pub mod websocket;

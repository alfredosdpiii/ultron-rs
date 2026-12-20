//! Amazon Bedrock Converse stream provider (`api/bedrock-converse-stream.ts`) without the AWS
//! SDK: the same request (schema member order of `ConverseStreamRequest`, blobs as base64),
//! SigV4 or bearer-token auth, region and endpoint resolution, the SDK's standard retry for
//! throttling and transient failures, event-stream decoding, and the SDK's error names and
//! messages, formatted as upstream formats them.
//!
//! Credentials: explicit env keys, else the SDK default chain (`aws_credentials.rs`: env,
//! shared files, assume role, web identity, `credential_process`, SSO, container and instance
//! metadata).

mod error;
mod payload;
mod stream;
mod target;

use ai_types::options::{StreamOptions, ThinkingBudgets};
use ai_types::types::OrderedMap;
use ultron_json::{JsonDecode, JsonDecodeError, JsonValue, expect_object, optional_field};

pub use payload::is_anthropic_claude_model;
pub use payload::supports_adaptive_thinking;
pub use payload::supports_prompt_caching;
pub use stream::{stream, stream_simple};
pub use target::{SecondLookup, configured_endpoint_url, second_lookup};

#[derive(Clone, Default)]
pub struct BedrockOptions {
    pub base: StreamOptions,
    pub region: Option<String>,
    pub profile: Option<String>,
    /// `"auto" | "any" | "none" | { type: "tool", name }`.
    pub tool_choice: Option<JsonValue>,
    pub reasoning: Option<String>,
    pub thinking_budgets: Option<ThinkingBudgets>,
    pub interleaved_thinking: Option<bool>,
    /// `"summarized" | "omitted"`.
    pub thinking_display: Option<String>,
    pub request_metadata: Option<OrderedMap<String, String>>,
    pub bearer_token: Option<String>,
}

impl JsonDecode for BedrockOptions {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(BedrockOptions {
            base: StreamOptions::from_json(value)?,
            region: optional_field(object, "region")?,
            profile: optional_field(object, "profile")?,
            tool_choice: optional_field(object, "toolChoice")?,
            reasoning: optional_field(object, "reasoning")?,
            thinking_budgets: optional_field(object, "thinkingBudgets")?,
            interleaved_thinking: optional_field(object, "interleavedThinking")?,
            thinking_display: optional_field(object, "thinkingDisplay")?,
            request_metadata: optional_field(object, "requestMetadata")?,
            bearer_token: optional_field(object, "bearerToken")?,
        })
    }
}

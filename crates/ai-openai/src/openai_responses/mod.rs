//! OpenAI Responses provider (`api/openai-responses.ts` with `api/openai-responses-shared.ts`):
//! request construction, response-event processing, usage with service-tier pricing, and stop
//! reasons.

mod events;
mod messages;
mod params;
mod stream;

use ai_types::options::StreamOptions;
use ai_types::transcript::resolve_transcript;
use ai_types::types::{AssistantMessage, EventSink, Model, TranscriptContext};
use ultron_json::{JsonDecode, JsonDecodeError, JsonValue, expect_object, optional_field};

use crate::provider::{compat_flag, is_openrouter};

pub(crate) use events::{ResponsesRun, ResponsesStream, TierPricing};
pub(crate) use messages::OPENAI_TOOL_CALL_PROVIDERS;
pub use messages::{
    ConvertOptions,
    ToolOptions,
    convert_responses_messages,
    convert_responses_tools,
};
pub(crate) use params::{
    apply_reasoning_params,
    clamp_prompt_cache_key,
    reasoning_off_effort,
};
pub(crate) use stream::{ResponsesDispatch, send_and_read_responses_stream};
pub use stream::{stream, stream_simple};

/// Resolve the transcript and initialize a pending [`ResponsesRun`] for a Responses-family
/// provider.
pub(crate) fn prepare_responses_run<'s, 'e>(
    model: &Model,
    context: &TranscriptContext,
    api: &str,
    sink: &'s mut EventSink<'e>,
) -> (TranscriptContext, i64, ResponsesRun<'s, 'e>) {
    let context = resolve_transcript(
        context,
        compat_flag(model, "supportsMidConvoSystemMessages", false),
    );
    let now = jsrt::date::now_ms();
    let mut output = AssistantMessage::pending(model, now);
    output.api = api.into();
    let run = ResponsesRun::new(output, sink, ResponsesStream::default());
    (context, now, run)
}

#[derive(Clone, Default)]
pub struct OpenAIResponsesOptions {
    pub base: StreamOptions,
    pub reasoning_effort: Option<String>,
    /// `"auto" | "detailed" | "concise"`.
    pub reasoning_summary: Option<String>,
    pub service_tier: Option<String>,
    pub tool_choice: Option<JsonValue>,
}

impl JsonDecode for OpenAIResponsesOptions {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(OpenAIResponsesOptions {
            base: StreamOptions::from_json(value)?,
            reasoning_effort: optional_field(object, "reasoningEffort")?,
            reasoning_summary: optional_field(object, "reasoningSummary")?,
            service_tier: optional_field(object, "serviceTier")?,
            tool_choice: optional_field(object, "toolChoice")?,
        })
    }
}

struct Compat {
    mid_convo_system: bool,
    session_affinity_format: String,
    long_cache_retention: bool,
    strict_mode: bool,
    grammar_tools: bool,
    additional_tools: bool,
    tool_search: bool,
    explicit_cache_mode: bool,
    max_output_tokens: bool,
}

impl Compat {
    fn of(model: &Model) -> Self {
        let openrouter = is_openrouter(model);
        let default_affinity = if openrouter { "openrouter" } else { "openai" };
        Compat {
            mid_convo_system: compat_flag(model, "supportsMidConvoSystemMessages", false),
            session_affinity_format: model
                .compat_str("sessionAffinityFormat")
                .unwrap_or(default_affinity)
                .to_string(),
            long_cache_retention: compat_flag(model, "supportsLongCacheRetention", true),
            strict_mode: compat_flag(model, "supportsStrictMode", false),
            grammar_tools: compat_flag(model, "supportsOpenAIGrammarTools", false),
            additional_tools: compat_flag(model, "supportsAdditionalTools", false),
            tool_search: compat_flag(model, "supportsToolSearch", false),
            explicit_cache_mode: compat_flag(model, "supportsExplicitPromptCacheMode", false),
            max_output_tokens: compat_flag(model, "supportsMaxOutputTokens", true),
        }
    }
}

/// `String(value)` for an optional JSON field (`undefined` when absent).
pub(super) fn js_str(value: Option<&JsonValue>) -> String {
    match value {
        None => "undefined".into(),
        Some(JsonValue::String(text)) => text.clone(),
        Some(other) => jsrt::json::stringify(other),
    }
}

pub(super) fn str_field<'a>(value: &'a JsonValue, key: &str) -> Option<&'a str> {
    value.get(key).and_then(JsonValue::as_str)
}

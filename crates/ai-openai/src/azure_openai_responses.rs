//! Azure OpenAI Responses provider (`api/azure-openai-responses.ts`): the OpenAI Responses wire
//! format sent through the `AzureOpenAI` SDK client (`api-key` header, `?api-version=` query,
//! deployment-name model ids, Azure base URL normalization), with the shared Responses event
//! processing and no service-tier pricing.

use ai_types::env::provider_env_value;
use ai_types::http::{Failure, HeaderBuilder, Transport, format_provider_error, join_url};
use ai_types::options::{SimpleStreamOptions, StreamOptions, pi_user_agent};
use ai_types::transcript::{declared_tools, resolve_transcript_tools};
use ai_types::types::{
    AssistantMessage, EventSink, Model, OrderedMap, Tool, TranscriptContext,
};
use ultron_encoding::{Url, encode_query_pairs};
use ultron_json::{JsonDecode, JsonDecodeError, JsonMap, JsonValue, expect_object, optional_field};

use crate::constrained::grammar_tool_input_properties;
use crate::openai_responses::{
    self,
    ConvertOptions,
    ResponsesDispatch,
    ResponsesRun,
    TierPricing,
    ToolOptions,
};
use crate::provider::{compat_flag, extend_json_map, prepare_simple_options};

const DEFAULT_AZURE_API_VERSION: &str = "v1";
const AZURE_TOOL_CALL_PROVIDERS: &[&str] = &[
    "openai",
    "openai-codex",
    "opencode",
    "azure-openai-responses",
];
const MIN_OUTPUT_TOKENS: u64 = 16;

#[derive(Clone, Default)]
pub struct AzureOpenAIResponsesOptions {
    pub base: StreamOptions,
    pub reasoning_effort: Option<String>,
    pub tool_choice: Option<JsonValue>,
    pub reasoning_summary: Option<String>,
    pub azure_api_version: Option<String>,
    pub azure_resource_name: Option<String>,
    pub azure_base_url: Option<String>,
    pub azure_deployment_name: Option<String>,
}

impl JsonDecode for AzureOpenAIResponsesOptions {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(AzureOpenAIResponsesOptions {
            base: StreamOptions::from_json(value)?,
            reasoning_effort: optional_field(object, "reasoningEffort")?,
            tool_choice: optional_field(object, "toolChoice")?,
            reasoning_summary: optional_field(object, "reasoningSummary")?,
            azure_api_version: optional_field(object, "azureApiVersion")?,
            azure_resource_name: optional_field(object, "azureResourceName")?,
            azure_base_url: optional_field(object, "azureBaseUrl")?,
            azure_deployment_name: optional_field(object, "azureDeploymentName")?,
        })
    }
}

/// `AZURE_OPENAI_DEPLOYMENT_NAME_MAP`: `model=deployment` pairs separated by commas.
fn parse_deployment_name_map(value: Option<&str>) -> Vec<(String, String)> {
    let mut map: Vec<(String, String)> = Vec::new();
    for entry in value.unwrap_or_default().split(',') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(3, '=');
        let (Some(model_id), Some(deployment)) = (parts.next(), parts.next()) else {
            continue;
        };
        if model_id.is_empty() || deployment.is_empty() {
            continue;
        }
        let key = model_id.trim().to_string();
        map.retain(|(existing, _)| *existing != key);
        map.push((key, deployment.trim().to_string()));
    }
    map
}

/// The deployment the request names as its `model`.
pub fn resolve_deployment_name(
    model: &Model,
    options: &AzureOpenAIResponsesOptions,
) -> String {
    if let Some(name) = options
        .azure_deployment_name
        .as_ref()
        .filter(|name| !name.is_empty())
    {
        return name.clone();
    }
    let map = provider_env_value("AZURE_OPENAI_DEPLOYMENT_NAME_MAP", options.base.env.as_ref());
    parse_deployment_name_map(map.as_deref())
        .into_iter()
        .find(|(id, _)| *id == model.id)
        .map(|(_, deployment)| deployment)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| model.id.clone())
}

fn trim_trailing_slashes(text: &str) -> &str {
    text.trim_end_matches('/')
}

/// `normalizeAzureBaseUrl`: Azure hosts get `/openai/v1` as their base path.
pub fn normalize_azure_base_url(base_url: &str) -> Result<String, String> {
    let trimmed = trim_trailing_slashes(base_url.trim());
    let parsed = Url::parse(trimmed)
        .map_err(|_| format!("Invalid Azure OpenAI base URL: {base_url}"))?;
    let host = parsed.host_str().unwrap_or_default();
    let azure = host.ends_with(".openai.azure.com")
        || host.ends_with(".cognitiveservices.azure.com")
        || host.ends_with(".ai.azure.com");
    let path = trim_trailing_slashes(parsed.path());
    if azure && matches!(path, "" | "/" | "/openai" | "/openai/v1/responses") {
        let mut normalized = parsed
            .join("/openai/v1")
            .map_err(|_| format!("Invalid Azure OpenAI base URL: {base_url}"))?;
        normalized.set_query(None);
        return Ok(trim_trailing_slashes(&normalized.to_string()).to_string());
    }
    Ok(trim_trailing_slashes(&parsed.to_string()).to_string())
}

fn non_empty_trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn api_version_of(options: &AzureOpenAIResponsesOptions) -> String {
    let env = options.base.env.as_ref();
    options
        .azure_api_version
        .clone()
        .filter(|ver| !ver.is_empty())
        .or_else(|| provider_env_value("AZURE_OPENAI_API_VERSION", env))
        .unwrap_or_else(|| DEFAULT_AZURE_API_VERSION.into())
}

fn resolve_azure_base_url(
    model: &Model,
    options: &AzureOpenAIResponsesOptions,
) -> Result<String, String> {
    let env = options.base.env.as_ref();
    let base_url = non_empty_trimmed(options.azure_base_url.as_deref())
        .or_else(|| non_empty_trimmed(provider_env_value("AZURE_OPENAI_BASE_URL", env).as_deref()));
    let resource = options
        .azure_resource_name
        .clone()
        .filter(|res| !res.is_empty())
        .or_else(|| provider_env_value("AZURE_OPENAI_RESOURCE_NAME", env));
    base_url
        .or_else(|| resource.map(|res| format!("https://{res}.openai.azure.com/openai/v1")))
        .or_else(|| (!model.base_url.is_empty()).then(|| model.base_url.clone()))
        .ok_or_else(|| {
            concat!(
                "Azure OpenAI base URL is required. Set AZURE_OPENAI_BASE_URL or ",
                "AZURE_OPENAI_RESOURCE_NAME, or pass azureBaseUrl, azureResourceName, or ",
                "model.baseUrl."
            )
            .to_string()
        })
}

/// `resolveAzureConfig`: `(baseUrl, apiVersion)`.
pub fn resolve_azure_config(
    model: &Model,
    options: &AzureOpenAIResponsesOptions,
) -> Result<(String, String), String> {
    let api_version = api_version_of(options);
    let resolved = resolve_azure_base_url(model, options)?;
    Ok((normalize_azure_base_url(&resolved)?, api_version))
}

/// The SDK's URL: `{baseURL}/responses` plus the `api-version` default query.
fn request_url(base_url: &str, api_version: &str) -> Result<String, String> {
    let joined = join_url(base_url, "/responses");
    let mut parsed = Url::parse(&joined).map_err(|err| err.to_string())?;
    let mut pairs = parsed.query_pairs();
    pairs.push(("api-version".to_string(), api_version.to_string()));
    let query = encode_query_pairs(&pairs);
    parsed.set_query(Some(&query));
    Ok(parsed.to_string())
}

fn insert_optional_params(
    params: &mut JsonMap,
    options: &AzureOpenAIResponsesOptions,
    request_tools: &[Tool],
    tool_options: ToolOptions,
) -> Result<(), String> {
    let base = &options.base;
    if let Some(session) = &base.session_id {
        params.insert(
            "prompt_cache_key".into(),
            JsonValue::from(openai_responses::clamp_prompt_cache_key(session)),
        );
    }
    params.insert("store".into(), JsonValue::from(false));
    if let Some(max_tokens) = base.max_tokens.filter(|tokens| *tokens > 0) {
        params.insert(
            "max_output_tokens".into(),
            JsonValue::from(max_tokens.max(MIN_OUTPUT_TOKENS)),
        );
    }
    if let Some(temperature) = base.temperature {
        params.insert("temperature".into(), JsonValue::from(temperature));
    }
    if !request_tools.is_empty() {
        let converted = openai_responses::convert_responses_tools(request_tools, tool_options)?;
        params.insert("tools".into(), JsonValue::Array(converted));
    }
    if let Some(choice) = &options.tool_choice {
        params.insert("tool_choice".into(), choice.clone());
    }
    Ok(())
}

fn build_params(
    model: &Model,
    context: &TranscriptContext,
    options: &AzureOpenAIResponsesOptions,
    deployment: &str,
    grammar: &OrderedMap<String, String>,
    now: i64,
) -> Result<JsonMap, String> {
    let supports_additional_tools = compat_flag(model, "supportsAdditionalTools", false);
    let supports_tool_search = compat_flag(model, "supportsToolSearch", false);
    let tool_options = ToolOptions {
        null_strict: false,
        supports_strict_mode: compat_flag(model, "supportsStrictMode", true),
        supports_openai_grammar_tools: compat_flag(model, "supportsOpenAIGrammarTools", false),
        tool_search_result: false,
    };
    let tools = resolve_transcript_tools(
        &context.messages,
        supports_additional_tools || supports_tool_search,
    );
    let input = openai_responses::convert_responses_messages(
        model,
        context,
        &ConvertOptions {
            tool_call_providers: AZURE_TOOL_CALL_PROVIDERS,
            include_system_prompt: true,
            grammar,
            mid_convo_system: compat_flag(model, "supportsMidConvoSystemMessages", false),
            additional_tools: supports_additional_tools,
            tool_search: supports_tool_search,
            tool_options,
        },
        now,
    )?;

    let mut params = JsonMap::new();
    params.insert("model".into(), JsonValue::from(deployment));
    params.insert("input".into(), JsonValue::Array(input));
    params.insert("stream".into(), JsonValue::from(true));
    insert_optional_params(&mut params, options, &tools.request_tools, tool_options)?;
    openai_responses::apply_reasoning_params(
        &mut params,
        model,
        options.reasoning_effort.as_deref(),
        options.reasoning_summary.as_deref(),
        true,
    );
    if let Some(sampling) = &options.base.sampling_params {
        extend_json_map(&mut params, sampling);
    }
    Ok(params)
}

fn azure_headers(model: &Model, base: &StreamOptions, api_key: String) -> HeaderBuilder {
    let mut headers = HeaderBuilder::default();
    headers
        .set("Accept", "application/json")
        .set("api-key", api_key)
        .set("User-Agent", pi_user_agent())
        .openai_sdk_identity()
        .extend_set(model.headers.iter().flatten());
    headers.extend(base.headers.iter().flatten());
    headers.set("Content-Type", "application/json");
    headers
}

/// Stream one Azure OpenAI Responses response; failures end with an `error` event.
pub async fn stream(
    model: &Model,
    context: &TranscriptContext,
    options: &AzureOpenAIResponsesOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let (context, now, mut run) =
        openai_responses::prepare_responses_run(model, context, "azure-openai-responses", sink);
    let result = drive(&mut run, model, &context, options, transport, now).await;
    run.end(
        result.map_err(|failure| format_provider_error(&failure, Some("Azure OpenAI API error"))),
        options.base.signal(),
    )
}

fn prepare_azure_dispatch(
    model: &Model,
    context: &TranscriptContext,
    options: &AzureOpenAIResponsesOptions,
    now: i64,
) -> Result<(ResponsesDispatch<'static>, OrderedMap<String, String>), String> {
    let deployment = resolve_deployment_name(model, options);
    let base = &options.base;
    let api_key = base
        .api_key
        .clone()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| format!("No API key for provider: {}", model.provider))?;
    let (base_url, api_version) = resolve_azure_config(model, options)?;
    let grammar = grammar_tool_input_properties(
        &declared_tools(&context.messages),
        compat_flag(model, "supportsOpenAIGrammarTools", false),
    )?;
    let params = build_params(model, context, options, &deployment, &grammar, now)?;
    let dispatch = ResponsesDispatch {
        url: request_url(&base_url, &api_version)?,
        headers: azure_headers(model, base, api_key),
        params,
        eof_message: "Azure OpenAI Responses stream ended without a stop reason",
    };
    Ok((dispatch, grammar))
}

async fn drive(
    run: &mut ResponsesRun<'_, '_>,
    model: &Model,
    context: &TranscriptContext,
    options: &AzureOpenAIResponsesOptions,
    transport: &dyn Transport,
    now: i64,
) -> Result<(), Failure> {
    let (dispatch, grammar) =
        prepare_azure_dispatch(model, context, options, now).map_err(Failure::plain)?;
    openai_responses::send_and_read_responses_stream(
        run,
        model,
        &options.base,
        transport,
        dispatch,
        &grammar,
        TierPricing::None,
    )
    .await
}

/// `streamSimple`: reasoning clamped to the model's levels and sent as `reasoningEffort`.
pub async fn stream_simple(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> Result<AssistantMessage, String> {
    let (base, reasoning_effort) = prepare_simple_options(model, context, options)?;
    let azure = AzureOpenAIResponsesOptions {
        base,
        reasoning_effort,
        tool_choice: options.tool_choice.clone().map(JsonValue::String),
        ..Default::default()
    };
    Ok(stream(model, context, &azure, transport, sink).await)
}

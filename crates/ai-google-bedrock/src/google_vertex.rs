//! `api/google-vertex.ts`: Gemini on Vertex AI, sharing the stream of `google.rs`. With an
//! API key the request goes to the global endpoint; without one (application default
//! credentials) it goes to the project and location's endpoint with the bearer token
//! `google_auth.rs` obtains when the request is sent. `GOOGLE_VERTEX_BASE_URL` replaces the
//! default host when the model sets no base URL of its own.

use ai_types::Transport;
use ai_types::env::provider_env_value;
use ai_types::options::{SimpleStreamOptions, StreamOptions};
use ai_types::types::{AssistantMessage, EventSink, Model, TranscriptContext};
use ultron_json::{JsonDecode, JsonDecodeError, JsonValue, expect_object, optional_field};

use crate::google::{
    Endpoint, EndpointAuth, GoogleOptions, GoogleThinking, simple_options, stream_endpoint,
};

const API_VERSION: &str = "v1";
const GCP_VERTEX_CREDENTIALS_MARKER: &str = "gcp-vertex-credentials";
const GLOBAL_BASE_URL: &str = "https://aiplatform.googleapis.com";

#[derive(Clone, Default)]
pub struct GoogleVertexOptions {
    pub base: StreamOptions,
    pub tool_choice: Option<String>,
    pub thinking: Option<GoogleThinking>,
    pub project: Option<String>,
    pub location: Option<String>,
}

impl JsonDecode for GoogleVertexOptions {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(GoogleVertexOptions {
            base: StreamOptions::from_json(value)?,
            tool_choice: optional_field(object, "toolChoice")?,
            thinking: optional_field(object, "thinking")?,
            project: optional_field(object, "project")?,
            location: optional_field(object, "location")?,
        })
    }
}

/// `resolveApiKey`: a trimmed key that is neither the ADC marker nor a `<placeholder>`.
fn resolve_api_key(options: &StreamOptions) -> Option<String> {
    let key = options.api_key.as_deref()?.trim();
    let placeholder = key.len() > 2
        && key.starts_with('<')
        && key.ends_with('>')
        && !key[1..key.len() - 1].contains('>');
    (!key.is_empty() && key != GCP_VERTEX_CREDENTIALS_MARKER && !placeholder)
        .then(|| key.to_string())
}

/// `baseUrlIncludesApiVersion`: a path segment like `v1`, `v1beta` or `v1beta1`.
fn includes_api_version(base_url: &str) -> bool {
    let path = base_url.split_once("://").map_or(base_url, |(_, rest)| {
        rest.split_once('/').map_or("", |(_, tail)| tail)
    });
    path.split(['?', '#'])
        .next()
        .unwrap_or_default()
        .split('/')
        .any(|part| {
            let Some(rest) = part.strip_prefix('v') else {
                return false;
            };
            let suffix = rest.trim_start_matches(|ch: char| ch.is_ascii_digit());
            suffix.len() < rest.len()
                && (suffix.is_empty()
                    || suffix
                        .strip_prefix("beta")
                        .is_some_and(|beta_num| beta_num.chars().all(|ch| ch.is_ascii_digit())))
        })
}

/// `resolveCustomBaseUrl` plus the SDK's version segment: a custom base is a collection-scoped
/// resource root.
fn custom_base(model: &Model) -> Option<String> {
    let custom = model.base_url.trim();
    if custom.is_empty() || custom.contains("{location}") {
        None
    } else if includes_api_version(custom) {
        Some(custom.trim_end_matches('/').to_string())
    } else {
        Some(format!("{}/{API_VERSION}", custom.trim_end_matches('/')))
    }
}

/// The SDK's Vertex base URL for a project and location: global, a multi-region `rep`
/// endpoint, or a region.
fn location_base(location: &str) -> String {
    match location {
        "global" => GLOBAL_BASE_URL.to_string(),
        "us" | "eu" => format!("https://aiplatform.{location}.rep.googleapis.com"),
        _ => format!("https://{location}-aiplatform.googleapis.com"),
    }
}

/// The SDK's `GOOGLE_VERTEX_BASE_URL` (trimmed, read only when the model has no custom base):
/// it replaces the default host and keeps the version segment and, with a project, the project
/// path. One trailing slash is dropped, as `getRequestUrlInternal` does.
fn env_base(options: &GoogleVertexOptions) -> Option<String> {
    let value = provider_env_value("GOOGLE_VERTEX_BASE_URL", options.base.env.as_ref())?;
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.strip_suffix('/').unwrap_or(trimmed).to_string())
}

fn resolve_adc_project(options: &GoogleVertexOptions) -> Result<String, String> {
    let env = options.base.env.as_ref();
    options
        .project
        .clone()
        .filter(|project| !project.is_empty())
        .or_else(|| provider_env_value("GOOGLE_CLOUD_PROJECT", env))
        .or_else(|| provider_env_value("GCLOUD_PROJECT", env))
        .ok_or_else(|| {
            concat!(
                "Vertex AI requires a project ID. ",
                "Set GOOGLE_CLOUD_PROJECT/GCLOUD_PROJECT or pass project in options."
            )
            .to_string()
        })
}

fn resolve_adc_location(options: &GoogleVertexOptions) -> Result<String, String> {
    let env = options.base.env.as_ref();
    options
        .location
        .clone()
        .filter(|location| !location.is_empty())
        .or_else(|| provider_env_value("GOOGLE_CLOUD_LOCATION", env))
        .ok_or_else(|| {
            concat!(
                "Vertex AI requires a location. ",
                "Set GOOGLE_CLOUD_LOCATION or pass location in options."
            )
            .to_string()
        })
}

fn adc_endpoint(model: &Model, options: &GoogleVertexOptions) -> Result<Endpoint, String> {
    let project = resolve_adc_project(options)?;
    let location = resolve_adc_location(options)?;
    let custom = custom_base(model);
    let resource = custom
        .is_none()
        .then(|| format!("projects/{project}/locations/{location}"));
    let base = custom.unwrap_or_else(|| {
        let host = env_base(options).unwrap_or_else(|| location_base(&location));
        format!("{host}/{API_VERSION}")
    });
    Ok(Endpoint {
        resource,
        base,
        auth: EndpointAuth::Google(options.base.env.clone()),
        vertex: true,
    })
}

fn endpoint(model: &Model, options: &GoogleVertexOptions) -> Result<Endpoint, String> {
    let Some(api_key) = resolve_api_key(&options.base) else {
        return adc_endpoint(model, options);
    };
    let base = custom_base(model).unwrap_or_else(|| {
        let host = env_base(options).unwrap_or_else(|| GLOBAL_BASE_URL.to_string());
        format!("{host}/{API_VERSION}")
    });
    Ok(Endpoint {
        base,
        auth: EndpointAuth::ApiKey(api_key),
        resource: None,
        vertex: true,
    })
}

/// Stream one Vertex response; failures end with an `error` event.
pub async fn stream(
    model: &Model,
    context: &TranscriptContext,
    options: &GoogleVertexOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let google = GoogleOptions {
        base: options.base.clone(),
        tool_choice: options.tool_choice.clone(),
        thinking: options.thinking.clone(),
    };
    let endpoint = endpoint(model, options);
    stream_endpoint(
        model,
        context,
        &google,
        endpoint,
        "Google Vertex",
        transport,
        sink,
    )
    .await
}

/// `streamSimple`: as the Gemini API's, without its up-front API key check or 2.5-flash-lite
/// budgets.
pub async fn stream_simple(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> Result<AssistantMessage, String> {
    let google = simple_options(model, context, options, false)?;
    let vertex = GoogleVertexOptions {
        base: google.base,
        tool_choice: google.tool_choice,
        thinking: google.thinking,
        ..Default::default()
    };
    Ok(stream(model, context, &vertex, transport, sink).await)
}

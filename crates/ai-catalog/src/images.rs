//! Image generation: built-in image model catalog (`data/image-models.json`), API dispatch, and
//! the OpenRouter images API (`api/openrouter-images.ts`).

use ai_types::env::ProviderEnv;
use ai_types::http::{
    AbortSignal, Failure, HeaderBuilder, HeaderMap, HttpRequest, HttpResponse, RetryOptions, Sdk,
    TimeoutTransport, Transport, format_provider_error, is_aborted, join_url, send_with_retry,
};
use ai_types::options::ProviderHeaders;
use ai_types::{Cost, ImageContent, ModelCost, OrderedMap, TextContent, Usage};
use jsrt::json_parse::parse_json;
use std::sync::{Arc, LazyLock};
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue, expect_object, from_json_str,
    impl_json_string_enum, impl_json_struct, json_object, optional_field, require_field,
    to_json_string,
};

const IMAGES_MODEL_KNOWN_FIELDS: &[&str] = &[
    "id",
    "name",
    "api",
    "provider",
    "baseUrl",
    "input",
    "output",
    "cost",
    "headers",
];

/// Image generation model record with input/output modalities and preserved extra metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct ImagesModel {
    pub id: String,
    pub name: String,
    pub api: String,
    pub provider: String,
    pub base_url: String,
    pub input: Vec<String>,
    pub output: Vec<String>,
    pub cost: ModelCost,
    pub headers: Option<OrderedMap<String, String>>,
    pub extra: JsonMap,
}

impl JsonEncode for ImagesModel {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("id".to_string(), self.id.to_json());
        map.insert("name".to_string(), self.name.to_json());
        map.insert("api".to_string(), self.api.to_json());
        map.insert("provider".to_string(), self.provider.to_json());
        map.insert("baseUrl".to_string(), self.base_url.to_json());
        map.insert("input".to_string(), self.input.to_json());
        map.insert("output".to_string(), self.output.to_json());
        map.insert("cost".to_string(), self.cost.to_json());
        if let Some(headers) = &self.headers {
            map.insert("headers".to_string(), headers.to_json());
        }
        for (key, value) in self.extra.iter() {
            map.insert(key.clone(), value.clone());
        }
        JsonValue::Object(map)
    }
}

impl JsonDecode for ImagesModel {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let mut extra = JsonMap::new();
        for (key, entry) in object.iter() {
            if !IMAGES_MODEL_KNOWN_FIELDS.contains(&key.as_str()) {
                extra.insert(key.clone(), entry.clone());
            }
        }
        Ok(ImagesModel {
            id: require_field(object, "id")?,
            name: require_field(object, "name")?,
            api: require_field(object, "api")?,
            provider: require_field(object, "provider")?,
            base_url: require_field(object, "baseUrl")?,
            input: require_field(object, "input")?,
            output: require_field(object, "output")?,
            cost: require_field(object, "cost")?,
            headers: optional_field(object, "headers")?,
            extra,
        })
    }
}

/// Text or image content for image-generation input and output.
#[derive(Clone, Debug, PartialEq)]
pub enum ImagesContent {
    Text(TextContent),
    Image(ImageContent),
}

impl JsonEncode for ImagesContent {
    fn to_json(&self) -> JsonValue {
        let (tag, encoded) = match self {
            ImagesContent::Text(text) => ("text", text.to_json()),
            ImagesContent::Image(image) => ("image", image.to_json()),
        };
        let mut map = JsonMap::new();
        map.insert("type".to_string(), JsonValue::String(tag.to_string()));
        if let JsonValue::Object(inner) = encoded {
            for (key, value) in inner {
                map.insert(key, value);
            }
        }
        JsonValue::Object(map)
    }
}

impl JsonDecode for ImagesContent {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let tag = object
            .get("type")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| JsonDecodeError::new("missing required field 'type'"))?;
        match tag {
            "text" => Ok(ImagesContent::Text(TextContent::from_json(value)?)),
            "image" => Ok(ImagesContent::Image(ImageContent::from_json(value)?)),
            other => Err(JsonDecodeError::new(format!(
                "unknown ImagesContent type '{other}'"
            ))),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImagesContext {
    pub input: Vec<ImagesContent>,
}

impl_json_struct!(ImagesContext {
    required input: "input",
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImagesStopReason {
    Stop,
    Error,
    Aborted,
}

impl_json_string_enum!(ImagesStopReason {
    Stop => "stop",
    Error => "error",
    Aborted => "aborted",
});

/// Result of one image generation request; errors are recorded in `stop_reason` / `error_message`.
#[derive(Clone, Debug, PartialEq)]
pub struct AssistantImages {
    pub api: String,
    pub provider: String,
    pub model: String,
    pub output: Vec<ImagesContent>,
    pub response_id: Option<String>,
    pub usage: Option<Usage>,
    pub stop_reason: ImagesStopReason,
    pub error_message: Option<String>,
    pub timestamp: i64,
}

impl_json_struct!(AssistantImages {
    required api: "api",
    required provider: "provider",
    required model: "model",
    required output: "output",
    optional response_id: "responseId",
    optional usage: "usage",
    required stop_reason: "stopReason",
    optional error_message: "errorMessage",
    required timestamp: "timestamp",
});

impl AssistantImages {
    fn empty(model: &ImagesModel, now: i64) -> Self {
        AssistantImages {
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            output: Vec::new(),
            response_id: None,
            usage: None,
            stop_reason: ImagesStopReason::Stop,
            error_message: None,
            timestamp: now,
        }
    }
}

/// Inspect or replace the images payload before it is sent; `None` keeps it.
pub type ImagesPayloadHook = Arc<dyn Fn(&JsonValue, &ImagesModel) -> Option<JsonValue> + Send + Sync>;

#[derive(Clone, Default)]
pub struct ImagesOptions {
    pub api_key: Option<String>,
    pub headers: Option<ProviderHeaders>,
    pub env: Option<ProviderEnv>,
    pub max_retries: Option<u32>,
    pub max_retry_delay_ms: Option<f64>,
    pub timeout_ms: Option<u64>,
    pub metadata: Option<JsonMap>,
    pub signal: Option<AbortSignal>,
    pub on_payload: Option<ImagesPayloadHook>,
    pub now_ms: Option<i64>,
}

impl ImagesOptions {
    fn now(&self) -> i64 {
        self.now_ms.unwrap_or_else(jsrt::date::now_ms)
    }
}

type Catalog = OrderedMap<String, OrderedMap<String, ImagesModel>>;

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    from_json_str(include_str!("data/image-models.json"))
        .expect("built-in image model catalog parses")
});

/// Built-in image providers in catalog order.
pub fn image_providers() -> impl Iterator<Item = &'static str> {
    CATALOG.keys().map(String::as_str)
}

/// Built-in image models of `provider`; empty for an unknown provider.
pub fn image_models(provider: &str) -> impl Iterator<Item = &'static ImagesModel> {
    CATALOG
        .get(&provider.to_string())
        .into_iter()
        .flat_map(OrderedMap::values)
}

pub fn image_model(provider: &str, id: &str) -> Option<&'static ImagesModel> {
    CATALOG.get(&provider.to_string())?.get(&id.to_string())
}

/// Dispatches image generation by `model.api`.
pub async fn generate_images(
    model: &ImagesModel,
    context: &ImagesContext,
    options: &ImagesOptions,
    transport: &dyn Transport,
) -> Result<AssistantImages, String> {
    match model.api.as_str() {
        "openrouter-images" => {
            Ok(openrouter_generate_images(model, context, options, transport).await)
        }
        api => Err(format!("No API provider registered for api: {api}")),
    }
}

pub const OPENAI_SDK_USER_AGENT: &str = "OpenAI/JS 6.40.0";

/// Builds the OpenRouter chat-completions payload for image generation.
pub fn openrouter_images_params(model: &ImagesModel, context: &ImagesContext) -> JsonValue {
    let content: Vec<JsonValue> = context
        .input
        .iter()
        .map(|item| match item {
            ImagesContent::Text(text) => json_object!(
                "type" => "text",
                "text" => text.text.as_str(),
            ),
            ImagesContent::Image(image) => {
                let data_url = format!("data:{};base64,{}", image.mime_type, image.data);
                json_object!(
                    "type" => "image_url",
                    "image_url" => json_object!("url" => data_url),
                )
            }
        })
        .collect();

    let modalities = if model.output.iter().any(|kind| kind == "text") {
        vec!["image".to_string(), "text".to_string()]
    } else {
        vec!["image".to_string()]
    };

    let message = json_object!(
        "role" => "user",
        "content" => JsonValue::Array(content),
    );
    json_object!(
        "model" => model.id.as_str(),
        "messages" => JsonValue::Array(vec![message]),
        "stream" => false,
        "modalities" => modalities,
    )
}

fn number(value: Option<&JsonValue>) -> f64 {
    value
        .and_then(JsonValue::as_f64)
        .filter(|num| *num != 0.0)
        .unwrap_or(0.0)
}

fn openrouter_usage(raw: &JsonValue, model: &ImagesModel) -> Usage {
    let prompt = number(raw.get("prompt_tokens"));
    let details = raw.get("prompt_tokens_details");
    let cached = number(details.and_then(|obj| obj.get("cached_tokens")));
    let write = number(details.and_then(|obj| obj.get("cache_write_tokens")));

    let read = (cached - if write > 0.0 { write } else { 0.0 }).max(0.0);
    let input = (prompt - read - write).max(0.0);
    let output = number(raw.get("completion_tokens"));

    let mut cost = Cost {
        input: (model.cost.input / 1_000_000.0) * input,
        output: (model.cost.output / 1_000_000.0) * output,
        cache_read: (model.cost.cache_read / 1_000_000.0) * read,
        cache_write: (model.cost.cache_write / 1_000_000.0) * write,
        total: 0.0,
    };
    cost.total = cost.input + cost.output + cost.cache_read + cost.cache_write;

    Usage {
        input: input as u64,
        output: output as u64,
        cache_read: read as u64,
        cache_write: write as u64,
        total_tokens: (input + output + read + write) as u64,
        cost,
        ..Usage::default()
    }
}

fn parse_data_url(url: &str) -> Option<ImageContent> {
    let rest = url.strip_prefix("data:")?;
    let (mime, data) = rest.split_once(";base64,")?;
    if mime.is_empty() || mime.contains(';') || data.is_empty() || data.contains(['\n', '\r']) {
        return None;
    }
    Some(ImageContent {
        data: data.to_string(),
        mime_type: mime.to_string(),
    })
}

fn openrouter_output(response: &JsonValue, out: &mut AssistantImages, model: &ImagesModel) {
    out.response_id = response
        .get("id")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    if let Some(usage) = response.get("usage").filter(|val| val.is_object()) {
        out.usage = Some(openrouter_usage(usage, model));
    }
    let Some(message) = response
        .get("choices")
        .and_then(|choices| choices.get_index(0))
        .and_then(|choice| choice.get("message"))
    else {
        return;
    };

    if let Some(text) = message
        .get("content")
        .and_then(JsonValue::as_str)
        .filter(|val| !val.is_empty())
    {
        out.output.push(ImagesContent::Text(TextContent {
            text: text.to_string(),
            text_signature: None,
        }));
    }

    for image in message
        .get("images")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
    {
        let url = match image.get("image_url") {
            Some(JsonValue::String(raw_url)) => Some(raw_url.as_str()),
            Some(other) => other.get("url").and_then(JsonValue::as_str),
            None => None,
        };
        if let Some(parsed) = url.and_then(parse_data_url) {
            out.output.push(ImagesContent::Image(parsed));
        }
    }
}

fn build_openrouter_headers(
    model: &ImagesModel,
    options: &ImagesOptions,
    api_key: &str,
) -> HeaderMap {
    let mut custom: OrderedMap<String, Option<String>> = model
        .headers
        .iter()
        .flatten()
        .map(|(key, val)| (key.clone(), Some(val.clone())))
        .collect();
    for (key, val) in options.headers.iter().flatten() {
        custom.insert(key.clone(), val.clone());
    }

    let mut headers = HeaderBuilder::default();
    headers
        .set("Accept", "application/json")
        .set("Content-Type", "application/json")
        .set("User-Agent", OPENAI_SDK_USER_AGENT)
        .openai_sdk_identity()
        .set("Authorization", format!("Bearer {api_key}"));
    for (name, value) in &custom {
        if let Some(val) = value {
            headers.set(name, val.clone());
        }
    }
    headers.build()
}

fn build_openrouter_request(
    model: &ImagesModel,
    context: &ImagesContext,
    options: &ImagesOptions,
    api_key: &str,
) -> HttpRequest {
    let mut params = openrouter_images_params(model, context);
    if let Some(next) = options
        .on_payload
        .as_ref()
        .and_then(|hook| hook(&params, model))
    {
        params = next;
    }
    HttpRequest {
        method: "POST".into(),
        url: join_url(&model.base_url, "/chat/completions"),
        headers: build_openrouter_headers(model, options, api_key),
        body: to_json_string(&params),
    }
}

async fn read_json_response(response: &mut HttpResponse) -> Result<JsonValue, Failure> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.body.next_chunk().await.map_err(Failure::plain)? {
        bytes.extend(chunk);
    }
    parse_json(&String::from_utf8_lossy(&bytes)).map_err(|err| Failure::plain(err.to_string()))
}

async fn openrouter_request(
    model: &ImagesModel,
    context: &ImagesContext,
    options: &ImagesOptions,
    transport: &dyn Transport,
    out: &mut AssistantImages,
) -> Result<(), Failure> {
    let api_key = options
        .api_key
        .as_deref()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| Failure::plain(format!("No API key for provider: {}", model.provider)))?;
    let request = build_openrouter_request(model, context, options, api_key);
    let retry = RetryOptions {
        max_retries: options.max_retries,
        max_retry_delay_ms: options.max_retry_delay_ms,
        ..Default::default()
    };
    let signal = options.signal.as_ref();
    let timed;
    let effective_transport = match options.timeout_ms {
        Some(ms) => {
            timed = TimeoutTransport {
                inner: transport,
                timeout: std::time::Duration::from_millis(ms),
            };
            &timed as &dyn Transport
        }
        None => transport,
    };

    let mut response =
        send_with_retry(effective_transport, &request, Sdk::OpenAi, retry, signal).await?;
    let body = read_json_response(&mut response).await?;
    openrouter_output(&body, out, model);
    Ok(())
}

/// Calls OpenRouter's image generation endpoint; failures are returned in the result.
pub async fn openrouter_generate_images(
    model: &ImagesModel,
    context: &ImagesContext,
    options: &ImagesOptions,
    transport: &dyn Transport,
) -> AssistantImages {
    let mut out = AssistantImages::empty(model, options.now());
    if let Err(failure) = openrouter_request(model, context, options, transport, &mut out).await {
        out.stop_reason = if is_aborted(options.signal.as_ref()) {
            ImagesStopReason::Aborted
        } else {
            ImagesStopReason::Error
        };
        out.error_message = Some(format_provider_error(&failure, None));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_types::http::{Body, BoxFuture};

    struct StaticBody(Option<Vec<u8>>);

    impl Body for StaticBody {
        fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
            let chunk = self.0.take();
            Box::pin(async move { Ok(chunk) })
        }
    }

    struct StubTransport {
        body: String,
    }

    impl Transport for StubTransport {
        fn send(&self, _request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
            let body = self.body.clone().into_bytes();
            Box::pin(async move {
                let mut headers = HeaderMap::new();
                headers.insert("content-type".into(), "application/json".into());
                Ok(HttpResponse {
                    status: 200,
                    headers,
                    body: Box::new(StaticBody(Some(body))),
                })
            })
        }
    }

    #[test]
    fn image_catalog_loads_builtin_providers() {
        let providers: Vec<&str> = image_providers().collect();
        assert!(!providers.is_empty());
        let first_provider = providers[0];
        let models: Vec<&ImagesModel> = image_models(first_provider).collect();
        assert!(!models.is_empty());
        assert_eq!(image_model(first_provider, &models[0].id), Some(models[0]));
    }

    const SAMPLE_RESPONSE: &str = r#"{
  "id": "img-42",
  "usage": {
    "prompt_tokens": 100,
    "completion_tokens": 50,
    "prompt_tokens_details": { "cached_tokens": 20, "cache_write_tokens": 5 }
  },
  "choices": [{
    "message": {
      "content": "Here is your cat",
      "images": [{ "image_url": { "url": "data:image/png;base64,AAAA" } }]
    }
  }]
}"#;

    #[test]
    fn openrouter_parses_output() {
        let provider = image_providers().next().expect("provider");
        let model = image_models(provider).next().expect("model");
        let context = ImagesContext {
            input: vec![ImagesContent::Text(TextContent {
                text: "Draw a cat".into(),
                text_signature: None,
            })],
        };
        let options = ImagesOptions {
            api_key: Some("test-key".into()),
            now_ms: Some(1_767_225_600_000),
            ..ImagesOptions::default()
        };
        let transport = StubTransport {
            body: SAMPLE_RESPONSE.into(),
        };

        let result = ultron_async::block_on(generate_images(model, &context, &options, &transport))
            .expect("dispatched");
        assert_eq!(result.stop_reason, ImagesStopReason::Stop);
        assert_eq!(result.response_id.as_deref(), Some("img-42"));
        assert_eq!(result.output.len(), 2);
        let usage = result.usage.expect("usage");
        assert_eq!(usage.cache_read, 15);
        assert_eq!(usage.cache_write, 5);
        assert_eq!(usage.input, 80);
    }

    #[test]
    fn openrouter_missing_key() {
        let provider = image_providers().next().expect("provider");
        let model = image_models(provider).next().expect("model");
        let context = ImagesContext::default();
        let options = ImagesOptions {
            now_ms: Some(1_767_225_600_000),
            ..ImagesOptions::default()
        };
        let transport = StubTransport {
            body: "{}".into(),
        };

        let result = ultron_async::block_on(openrouter_generate_images(
            model, &context, &options, &transport,
        ));
        assert_eq!(result.stop_reason, ImagesStopReason::Error);
        assert!(
            result
                .error_message
                .as_deref()
                .is_some_and(|msg| msg.contains("No API key for provider:"))
        );
    }
}

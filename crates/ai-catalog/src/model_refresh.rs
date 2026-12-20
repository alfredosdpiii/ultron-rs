//! Stored model catalogs (`models-store.json`) and their remote refresh for pi.dev and Radius.

use ai_types::http::{HeaderMap, HttpRequest, OPERATION_TIMED_OUT, Transport};
use ai_types::jsutil::Utf8Stream;
use ai_types::Model;
use std::sync::LazyLock;
use std::time::Duration;
use ultron_http::url::Url;
use ultron_json::{JsonDecode, JsonMap, JsonValue, parse};

/// Returns when the bundled catalog was generated (ms), from `data/catalog-meta.json`.
pub fn builtin_generated_at() -> Option<i64> {
    static GENERATED_AT: LazyLock<Option<i64>> = LazyLock::new(|| {
        let meta = parse(include_str!("data/catalog-meta.json")).ok()?;
        jsrt::date::parse_date(meta.get("generatedAt")?.as_str()?)
    });
    *GENERATED_AT
}

pub const REMOTE_CATALOG_REFRESH_INTERVAL_MS: i64 = 4 * 60 * 60 * 1000;
const REMOTE_CATALOG_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(4);
pub const DEFAULT_CATALOG_BASE_URL: &str = "https://pi.dev";
const MAX_TRUNCATED_BODY_CHARS: usize = 512;

/// User agent of management requests: `pi/<version> (<platform>; rust; <arch>)`.
pub fn management_user_agent() -> String {
    let version = config::version();
    let platform = jsrt::process::platform();
    let arch = jsrt::process::arch();
    format!("pi/{version} ({platform}; rust; {arch})")
}

/// Replaces baseline models with matching ids in place and appends new dynamic models.
pub fn merge_models(mut models: Vec<Model>, dynamic: Vec<Model>) -> Vec<Model> {
    for model in dynamic {
        match models.iter().position(|existing| existing.id == model.id) {
            Some(index) => models[index] = model,
            None => models.push(model),
        }
    }
    models
}

fn models_of(values: &[JsonValue], provider: &str) -> Vec<Model> {
    values
        .iter()
        .filter(|entry| entry.get("provider").and_then(JsonValue::as_str) == Some(provider))
        .filter_map(|entry| Model::from_json(entry).ok())
        .collect()
}

fn entry_models(entry: &JsonValue) -> &[JsonValue] {
    entry
        .get("models")
        .and_then(JsonValue::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Stored pi.dev overlay for `provider`, applied only when newer than the bundled catalog.
pub fn remote_overlay(
    provider: &str,
    entry: Option<&JsonValue>,
    generated_at: Option<i64>,
) -> Vec<Model> {
    let Some(entry) = entry.filter(|_| provider != crate::claude_code::PROVIDER) else {
        return Vec::new();
    };
    if let Some(generated) = generated_at {
        match entry.get("lastModified").and_then(JsonValue::as_f64) {
            Some(modified) if modified > generated as f64 => {}
            _ => return Vec::new(),
        }
    }
    models_of(entry_models(entry), provider)
}

/// Stored catalog for a Radius provider.
pub fn radius_stored(provider: &str, entry: Option<&JsonValue>) -> Vec<Model> {
    entry.map_or_else(Vec::new, |stored| models_of(entry_models(stored), provider))
}

fn is_gateway_model(value: &JsonValue) -> bool {
    let Some(model) = value.as_object() else {
        return false;
    };
    model.get("id").is_some_and(JsonValue::is_string)
        && model.get("name").is_some_and(JsonValue::is_string)
        && model.get("reasoning").is_some_and(JsonValue::is_boolean)
        && model.get("input").is_some_and(JsonValue::is_array)
        && model.get("cost").is_some_and(JsonValue::is_object)
        && model.get("contextWindow").is_some_and(JsonValue::is_number)
        && model.get("maxTokens").is_some_and(JsonValue::is_number)
}

/// Extracts sanitized `pi-messages` models from a Radius gateway config.
pub fn radius_models_from_config(provider: &str, config: &JsonValue) -> Option<Vec<JsonValue>> {
    let base_url = config.get("baseUrl")?.as_str()?;
    let models = config.get("models")?.as_array()?;
    let result = models
        .iter()
        .filter(|entry| is_gateway_model(entry))
        .map(|entry| {
            let mut model = entry.as_object().cloned().unwrap_or_default();
            model.insert("api".into(), JsonValue::String("pi-messages".into()));
            model.insert("provider".into(), JsonValue::String(provider.into()));
            model.insert("baseUrl".into(), JsonValue::String(base_url.into()));
            JsonValue::Object(model)
        })
        .collect();
    Some(result)
}

/// A response read whole.
pub struct Fetched {
    pub status: u16,
    pub headers: HeaderMap,
    pub text: String,
}

impl Fetched {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

async fn fetch(
    transport: &dyn Transport,
    request: HttpRequest,
    timeout: Option<Duration>,
) -> Result<Fetched, String> {
    let work = async {
        let mut response = transport.send(request).await?;
        let mut decoder = Utf8Stream::default();
        let mut text = String::new();
        while let Some(chunk) = response.body.next_chunk().await? {
            text.push_str(&decoder.push(&chunk));
        }
        text.push_str(&decoder.finish());
        Ok(Fetched {
            status: response.status,
            headers: response.headers,
            text,
        })
    };
    match timeout {
        Some(limit) => ultron_async::timeout(limit, work)
            .await
            .map_err(|_| OPERATION_TIMED_OUT.to_string())?,
        None => work.await,
    }
}

const MAX_CATALOG_RETRIES: usize = 2;
const HTTP_REQUEST_TIMEOUT: u16 = 408;
const HTTP_TOO_EARLY: u16 = 425;
const HTTP_TOO_MANY_REQUESTS: u16 = 429;
const HTTP_INTERNAL_SERVER_ERROR: u16 = 500;
const HTTP_BAD_GATEWAY: u16 = 502;
const HTTP_SERVICE_UNAVAILABLE: u16 = 503;
const HTTP_GATEWAY_TIMEOUT: u16 = 504;

fn is_retryable_status(status: u16) -> bool {
    matches!(
        status,
        HTTP_REQUEST_TIMEOUT
            | HTTP_TOO_EARLY
            | HTTP_TOO_MANY_REQUESTS
            | HTTP_INTERNAL_SERVER_ERROR
            | HTTP_BAD_GATEWAY
            | HTTP_SERVICE_UNAVAILABLE
            | HTTP_GATEWAY_TIMEOUT
    )
}

async fn fetch_with_retry(
    transport: &dyn Transport,
    request: HttpRequest,
    attempt_timeout: Option<Duration>,
) -> Result<Fetched, String> {
    let mut attempt = 0;
    loop {
        match fetch(transport, request.clone(), attempt_timeout).await {
            Ok(response)
                if is_retryable_status(response.status) && attempt < MAX_CATALOG_RETRIES => {}
            Ok(response) => return Ok(response),
            Err(error) if attempt >= MAX_CATALOG_RETRIES => return Err(error),
            Err(_) => {}
        }
        attempt += 1;
    }
}

fn truncate_body(body: &str) -> String {
    let trimmed = body.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() > MAX_TRUNCATED_BODY_CHARS {
        let prefix: String = chars[..MAX_TRUNCATED_BODY_CHARS].iter().collect();
        format!("{prefix}…")
    } else {
        trimmed.to_string()
    }
}

fn join_origin_path(base_url: &str, absolute_path: &str) -> Option<String> {
    let parsed = Url::parse(base_url).ok()?;
    Some(format!(
        "{}://{}{}",
        parsed.scheme,
        parsed.host_header(),
        absolute_path
    ))
}

/// Fetches and validates `<gateway>/v1/config` using an optional bearer token.
pub async fn load_radius_gateway_config(
    gateway: &str,
    api_key: Option<&str>,
    transport: &dyn Transport,
) -> Result<JsonValue, String> {
    let mut headers = HeaderMap::new();
    headers.insert("accept".into(), "application/json".into());
    if let Some(key) = api_key.filter(|val| !val.is_empty()) {
        headers.insert("authorization".into(), format!("Bearer {key}"));
    }

    let url = join_origin_path(gateway, "/v1/config")
        .unwrap_or_else(|| format!("{gateway}/v1/config"));
    let request = HttpRequest {
        method: "GET".into(),
        url,
        headers,
        body: String::new(),
    };
    let response = fetch(transport, request, None).await?;
    if !(200..300).contains(&response.status) {
        return Err(format!(
            "Could not load Radius config from {gateway}: {}: {}",
            response.status,
            truncate_body(&response.text)
        ));
    }

    let config = parse(&response.text).map_err(|err| err.to_string())?;
    if radius_models_from_config("", &config).is_none() {
        return Err(format!("Invalid Radius config from {gateway}"));
    }
    Ok(config)
}

/// Outcome of one pi.dev catalog refresh.
#[derive(Debug, Default, PartialEq)]
pub struct CatalogRefresh {
    pub persist: Option<JsonValue>,
    pub error: Option<String>,
}

fn is_catalog_fresh(stored: Option<&JsonValue>, now_ms: i64) -> bool {
    let number = |key: &str| {
        stored
            .and_then(|entry| entry.get(key))
            .and_then(JsonValue::as_f64)
    };
    matches!(
        (number("checkedAt"), number("lastModified")),
        (Some(checked), Some(_))
            if (now_ms as f64) - checked < REMOTE_CATALOG_REFRESH_INTERVAL_MS as f64
    )
}

fn encode_provider_segment(provider: &str) -> String {
    provider
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => (byte as char).to_string(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

fn build_catalog_request(
    provider: &str,
    stored: Option<&JsonValue>,
    catalog_base_url: &str,
    user_agent: &str,
) -> HttpRequest {
    let validator = stored
        .filter(|entry| !entry_models(entry).is_empty())
        .and_then(|entry| entry.get("etag"))
        .and_then(JsonValue::as_str);

    let mut headers = HeaderMap::new();
    headers.insert("accept".into(), "application/json".into());
    headers.insert("user-agent".into(), user_agent.to_string());
    if let Some(etag) = validator {
        headers.insert("if-none-match".into(), etag.to_string());
    }

    let encoded = encode_provider_segment(provider);
    let path = format!("/api/models/providers/{encoded}");
    let url = join_origin_path(catalog_base_url, &path).unwrap_or_default();
    HttpRequest {
        method: "GET".into(),
        url,
        headers,
        body: String::new(),
    }
}

fn base_catalog_entry(stored: Option<&JsonValue>) -> JsonMap {
    if let Some(existing) = stored.and_then(JsonValue::as_object) {
        return existing.clone();
    }
    let mut map = JsonMap::new();
    map.insert("models".to_string(), JsonValue::Array(Vec::new()));
    map
}

fn handle_catalog_response(
    provider: &str,
    stored: Option<&JsonValue>,
    response: Fetched,
    checked_at: JsonValue,
) -> CatalogRefresh {
    if response.status == 304
        && let Some(existing) = stored.and_then(JsonValue::as_object)
    {
        let mut entry = existing.clone();
        entry.insert("checkedAt".into(), checked_at);
        return CatalogRefresh {
            persist: Some(JsonValue::Object(entry)),
            error: None,
        };
    }

    if response.status == 404 || response.status == 501 {
        let mut entry = base_catalog_entry(stored);
        entry.insert("checkedAt".into(), checked_at);
        entry.insert("lastModified".into(), JsonValue::from(0));
        entry.remove("etag");
        return CatalogRefresh {
            persist: Some(JsonValue::Object(entry)),
            error: None,
        };
    }

    if !(200..300).contains(&response.status) {
        let mut entry = base_catalog_entry(stored);
        entry.insert("checkedAt".into(), checked_at);
        return CatalogRefresh {
            persist: Some(JsonValue::Object(entry)),
            error: Some(format!(
                "Model catalog request failed for {provider}: {}",
                response.status
            )),
        };
    }

    parse_catalog_entry(provider, &response, checked_at)
}

fn parse_catalog_entry(
    provider: &str,
    response: &Fetched,
    checked_at: JsonValue,
) -> CatalogRefresh {
    let models = match parse(&response.text)
        .map_err(|err| err.to_string())
        .and_then(|body| parse_catalog(provider, &body))
    {
        Ok(models) => models,
        Err(error) => {
            return CatalogRefresh {
                persist: None,
                error: Some(error),
            };
        }
    };

    let last_modified = response
        .header("last-modified")
        .and_then(ai_types::http::parse_http_date)
        .unwrap_or(0);
    let mut entry = JsonMap::new();
    entry.insert("models".into(), JsonValue::Array(models));
    entry.insert("checkedAt".into(), checked_at);
    entry.insert("lastModified".into(), JsonValue::from(last_modified));
    if let Some(etag) = response.header("etag") {
        entry.insert("etag".into(), JsonValue::String(etag.to_string()));
    }
    CatalogRefresh {
        persist: Some(JsonValue::Object(entry)),
        error: None,
    }
}

/// Revalidates or fetches `provider`'s remote catalog from `catalog_base_url`.
pub async fn refresh_remote_catalog(
    provider: &str,
    stored: Option<&JsonValue>,
    catalog_base_url: &str,
    force: bool,
    user_agent: &str,
    now: &(dyn Fn() -> i64 + Sync),
    transport: &dyn Transport,
) -> CatalogRefresh {
    if provider == crate::claude_code::PROVIDER {
        return CatalogRefresh::default();
    }
    if !force && is_catalog_fresh(stored, now()) {
        return CatalogRefresh::default();
    }

    let request = build_catalog_request(provider, stored, catalog_base_url, user_agent);
    let response = match fetch_with_retry(transport, request, Some(REMOTE_CATALOG_ATTEMPT_TIMEOUT)).await {
        Ok(response) => response,
        Err(error) => {
            return CatalogRefresh {
                persist: None,
                error: Some(error),
            };
        }
    };
    handle_catalog_response(provider, stored, response, JsonValue::from(now()))
}

fn parse_catalog(provider: &str, value: &JsonValue) -> Result<Vec<JsonValue>, String> {
    let entries: Vec<&JsonValue> = match value {
        JsonValue::Array(items) => items.iter().collect(),
        JsonValue::Object(map) => match map.get("models") {
            Some(JsonValue::Array(items)) => items.iter().collect(),
            _ => map.values().collect(),
        },
        _ => return Err(format!("Invalid model catalog for provider \"{provider}\"")),
    };

    let parsed = entries
        .into_iter()
        .filter_map(|entry| {
            let mut model = entry.as_object()?.clone();
            if !model.contains_key("id") {
                return None;
            }
            model.insert("provider".into(), JsonValue::String(provider.into()));
            Some(JsonValue::Object(model))
        })
        .collect();
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_types::http::{Body, BoxFuture, HttpResponse};
    use ultron_json::json_object;

    struct StaticBody(Option<Vec<u8>>);

    impl Body for StaticBody {
        fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
            let chunk = self.0.take();
            Box::pin(async move { Ok(chunk) })
        }
    }

    struct StubTransport {
        status: u16,
        body: String,
        headers: HeaderMap,
    }

    impl Transport for StubTransport {
        fn send(&self, _request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
            let status = self.status;
            let body = self.body.clone().into_bytes();
            let headers = self.headers.clone();
            Box::pin(async move {
                Ok(HttpResponse {
                    status,
                    headers,
                    body: Box::new(StaticBody(Some(body))),
                })
            })
        }
    }

    #[test]
    fn bundled_meta_parses() {
        assert!(builtin_generated_at().is_some());
    }

    #[test]
    fn refresh_handles_200_and_304() {
        let mut headers = HeaderMap::new();
        headers.insert("etag".into(), "\"v2\"".into());
        let transport = StubTransport {
            status: 200,
            body: r#"{"models": [{"id": "new-model"}]}"#.into(),
            headers,
        };

        let result = ultron_async::block_on(refresh_remote_catalog(
            "openai",
            None,
            DEFAULT_CATALOG_BASE_URL,
            false,
            "pi/test",
            &|| 1_700_000_000_000,
            &transport,
        ));
        assert_eq!(result.error, None);
        let persisted = result.persist.expect("persisted entry");
        assert_eq!(persisted.get("etag").and_then(JsonValue::as_str), Some("\"v2\""));
        assert_eq!(entry_models(&persisted).len(), 1);

        let not_modified = StubTransport {
            status: 304,
            body: String::new(),
            headers: HeaderMap::new(),
        };
        let refreshed = ultron_async::block_on(refresh_remote_catalog(
            "openai",
            Some(&persisted),
            DEFAULT_CATALOG_BASE_URL,
            true,
            "pi/test",
            &|| 1_700_000_005_000,
            &not_modified,
        ));
        assert_eq!(refreshed.error, None);
        assert_eq!(
            refreshed
                .persist
                .as_ref()
                .and_then(|val| val.get("checkedAt"))
                .and_then(JsonValue::as_i64),
            Some(1_700_000_005_000)
        );
    }

    #[test]
    fn radius_config_sanitizes() {
        let zero_cost = json_object!("input" => 0, "output" => 0, "cacheRead" => 0, "cacheWrite" => 0);
        let valid_model = json_object!(
            "id" => "balanced",
            "name" => "Balanced",
            "reasoning" => true,
            "input" => vec!["text".to_string()],
            "cost" => zero_cost,
            "contextWindow" => 128_000,
            "maxTokens" => 16_384,
        );
        let cfg = json_object!(
            "baseUrl" => "https://radius.example/v1",
            "models" => JsonValue::Array(vec![valid_model, json_object!("id" => "incomplete")]),
        );

        let models = radius_models_from_config("radius", &cfg).expect("valid radius config");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].get("api").and_then(JsonValue::as_str), Some("pi-messages"));
        assert_eq!(models[0].get("provider").and_then(JsonValue::as_str), Some("radius"));
    }
}

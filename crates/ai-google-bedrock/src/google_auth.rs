//! Minimal Google Application Default Credentials (ADC) resolver for Vertex AI.
//!
//! Resolves credentials from `GOOGLE_APPLICATION_CREDENTIALS`, the gcloud well-known ADC
//! path, or the GCE metadata server. Supports `authorized_user` OAuth refresh and Compute
//! Engine metadata tokens; RSA service-account JWT signing awaits PKCS#8 RSA support.

use ai_types::env::{ProviderEnv, provider_env_value};
use ai_types::http::{HeaderMap, HttpRequest, Transport};
use std::path::PathBuf;
use ultron_encoding::uri_encode_component;
use ultron_json::{JsonValue, parse};

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const AUTH_USER_AGENT: &str = "google-api-nodejs-client/10.6.2";
const METADATA_TOKEN_URL: &str =
    "http://169.254.169.254/computeMetadata/v1/instance/service-accounts/default/token";
const NO_ADC_FOUND: &str = concat!(
    "Could not load the default credentials. ",
    "Browse to https://cloud.google.com/docs/authentication/getting-started ",
    "for more information."
);

/// Headers added to a Vertex AI request when authenticating via ADC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthHeaders {
    pub authorization: String,
    pub user_project: Option<String>,
}

fn env_var(name: &str, env: Option<&ProviderEnv>) -> Option<String> {
    provider_env_value(name, env).filter(|value| !value.is_empty())
}

fn quota_project_override(env: Option<&ProviderEnv>) -> Option<String> {
    env_var("GOOGLE_CLOUD_QUOTA_PROJECT", env)
}

fn well_known_adc_path(env: Option<&ProviderEnv>) -> Option<PathBuf> {
    if let Some(config_dir) = env_var("CLOUDSDK_CONFIG", env) {
        return Some(PathBuf::from(config_dir).join("application_default_credentials.json"));
    }
    let home = env_var("HOME", env)?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("gcloud")
            .join("application_default_credentials.json"),
    )
}

fn load_adc_json(env: Option<&ProviderEnv>) -> Result<Option<JsonValue>, String> {
    if let Some(path) = env_var("GOOGLE_APPLICATION_CREDENTIALS", env)
        .or_else(|| env_var("google_application_credentials", env))
    {
        let raw = std::fs::read_to_string(&path)
            .map_err(|err| format!("Failed to read GOOGLE_APPLICATION_CREDENTIALS {path}: {err}"))?;
        let parsed = parse(&raw)
            .map_err(|err| format!("Invalid JSON in GOOGLE_APPLICATION_CREDENTIALS: {err}"))?;
        return Ok(Some(parsed));
    }

    if let Some(path) = well_known_adc_path(env)
        && path.exists()
    {
        let raw = std::fs::read_to_string(&path)
            .map_err(|err| format!("Failed to read ADC file {}: {err}", path.display()))?;
        let parsed =
            parse(&raw).map_err(|err| format!("Invalid JSON in ADC file: {err}"))?;
        return Ok(Some(parsed));
    }

    Ok(None)
}

async fn exchange_authorized_user(
    json: &JsonValue,
    quota: Option<String>,
    transport: &dyn Transport,
) -> Result<AuthHeaders, String> {
    let client_id = json
        .get("client_id")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "authorized_user ADC missing client_id".to_string())?;
    let client_secret = json
        .get("client_secret")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "authorized_user ADC missing client_secret".to_string())?;
    let refresh_token = json
        .get("refresh_token")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "authorized_user ADC missing refresh_token".to_string())?;

    let body = format!(
        "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
        uri_encode_component(client_id),
        uri_encode_component(client_secret),
        uri_encode_component(refresh_token),
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        "content-type".into(),
        "application/x-www-form-urlencoded".into(),
    );
    headers.insert("user-agent".into(), AUTH_USER_AGENT.into());

    let mut response = transport
        .send(HttpRequest {
            method: "POST".into(),
            url: TOKEN_URL.into(),
            headers,
            body,
        })
        .await?;
    let text = response.read_text().await;
    if !(200..300).contains(&response.status) {
        return Err(format!(
            "Google OAuth token refresh failed ({}): {text}",
            response.status
        ));
    }
    let parsed = parse(&text)
        .map_err(|err| format!("Invalid JSON from Google OAuth token endpoint: {err}"))?;
    let token = parsed
        .get("access_token")
        .and_then(JsonValue::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Google OAuth token response missing access_token".to_string())?;

    Ok(AuthHeaders {
        authorization: format!("Bearer {token}"),
        user_project: quota,
    })
}

async fn fetch_metadata_token(
    quota: Option<String>,
    transport: &dyn Transport,
) -> Result<AuthHeaders, String> {
    let mut headers = HeaderMap::new();
    headers.insert("metadata-flavor".into(), "Google".into());
    headers.insert("user-agent".into(), AUTH_USER_AGENT.into());

    let Ok(mut response) = transport
        .send(HttpRequest {
            method: "GET".into(),
            url: METADATA_TOKEN_URL.into(),
            headers,
            body: String::new(),
        })
        .await
    else {
        return Err(NO_ADC_FOUND.into());
    };
    let text = response.read_text().await;
    if !(200..300).contains(&response.status) {
        return Err(NO_ADC_FOUND.into());
    }
    let parsed = parse(&text).map_err(|_| NO_ADC_FOUND.to_string())?;
    let token = parsed
        .get("access_token")
        .and_then(JsonValue::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| NO_ADC_FOUND.to_string())?;

    Ok(AuthHeaders {
        authorization: format!("Bearer {token}"),
        user_project: quota,
    })
}

/// Resolve Google ADC headers for a Vertex AI request.
pub async fn request_headers(
    env: Option<&ProviderEnv>,
    transport: &dyn Transport,
) -> Result<AuthHeaders, String> {
    let override_quota = quota_project_override(env);
    let Some(json) = load_adc_json(env)? else {
        return fetch_metadata_token(override_quota, transport).await;
    };
    let file_quota = json
        .get("quota_project_id")
        .and_then(JsonValue::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let quota = override_quota.or(file_quota);

    match json.get("type").and_then(JsonValue::as_str) {
        Some("authorized_user") => exchange_authorized_user(&json, quota, transport).await,
        Some(kind) => Err(format!(
            "Google ADC credential type \"{kind}\" is not supported in this runtime yet"
        )),
        None => Err("Invalid Google ADC credential file: missing type".into()),
    }
}

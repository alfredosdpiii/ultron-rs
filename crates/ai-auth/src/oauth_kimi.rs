//! Kimi Code (subscription) OAuth device flow (`auth/oauth/kimi-coding.ts`); the token is sent as
//! a Bearer header.

use std::sync::Arc;
use std::time::Duration;

use ai_types::env::provider_env_value;
use ai_types::http::{AbortSignal, BoxFuture, OPERATION_ABORTED, Transport, cancelled, is_aborted};
use ultron_json::{JsonMap, JsonValue, parse as parse_json};

use crate::auth::{AuthEvent, AuthInteraction, ModelAuth, OAuthAuth, OAuthCredential};
use crate::oauth_flow::{
    Clock, ClockLoginEnv, Either, Poll, TextResponse, fetch_text, form_request,
    poll_device_code_flow, select_two, trusted_http_url,
};

const CLIENT_ID: &str = "17e5f671-d194-4dfb-9706-5516cb48c098";
const DEFAULT_OAUTH_HOST: &str = "https://auth.kimi.com";
const DEVICE_CODE_TIMEOUT_SECONDS: f64 = 15.0 * 60.0;
const DEFAULT_POLL_INTERVAL_SECONDS: f64 = 5.0;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const REFRESH_MAX_RETRIES: u32 = 3;

pub struct KimiCodingOAuth {
    pub transport: Arc<dyn Transport>,
    pub clock: Clock,
}

/// `KIMI_CODE_OAUTH_HOST`, else `KIMI_OAUTH_HOST`, else `https://auth.kimi.com`, without trailing
/// slashes.
pub fn oauth_host() -> String {
    provider_env_value("KIMI_CODE_OAUTH_HOST", None)
        .or_else(|| provider_env_value("KIMI_OAUTH_HOST", None))
        .unwrap_or_else(|| DEFAULT_OAUTH_HOST.into())
        .trim_end_matches('/')
        .to_string()
}

/// `readJson`: a JSON object or array, else `None`.
fn read_json(response: &TextResponse) -> Option<JsonValue> {
    parse_json(&response.text)
        .ok()
        .filter(|value| value.is_object() || value.is_array())
}

fn json_text(json: &Option<JsonValue>) -> String {
    jsrt::json::stringify(json.as_ref().unwrap_or(&JsonValue::Null))
}

fn field<'a>(json: &'a Option<JsonValue>, key: &str) -> Option<&'a JsonValue> {
    json.as_ref()?.get(key)
}

fn positive(value: Option<&JsonValue>) -> Option<f64> {
    value
        .and_then(JsonValue::as_f64)
        .filter(|number| number.is_finite() && *number > 0.0)
}

async fn post(
    transport: &dyn Transport,
    url: &str,
    fields: &[(&str, &str)],
    signal: Option<&AbortSignal>,
) -> Result<TextResponse, String> {
    let request = form_request(
        url,
        fields,
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("Accept", "application/json"),
        ],
    );
    fetch_text(transport, request, signal, Some(REQUEST_TIMEOUT))
        .await
        .map_err(|error| error.message())
}

enum RefreshOutcome {
    Done(Result<OAuthCredential, String>),
    Retry(String),
}

struct KimiDeviceAuth {
    device_code: String,
    user_code: String,
    verification_uri: String,
    interval: f64,
    expires_in: f64,
}

fn format_status_error(prefix: &str, response: &TextResponse) -> String {
    let suffix = if response.text.is_empty() {
        String::new()
    } else {
        format!(": {}", response.text)
    };
    format!("{prefix} failed with status {}{suffix}", response.status)
}

async fn refresh_backoff(attempt: u32, signal: Option<&AbortSignal>) -> Result<(), String> {
    if attempt == 0 {
        return Ok(());
    }
    let delay = Duration::from_millis(1000 * 2u64.pow(attempt - 1));
    match select_two(ultron_async::sleep(delay), cancelled(signal)).await {
        Either::First(()) => Ok(()),
        Either::Second(()) => Err(OPERATION_ABORTED.into()),
    }
}

fn parse_device_auth(response: &TextResponse) -> Result<KimiDeviceAuth, String> {
    if !response.ok() {
        return Err(format_status_error("Kimi Code device authorization", response));
    }

    let json = read_json(response);
    let text = |key: &str| {
        field(&json, key)
            .and_then(JsonValue::as_str)
            .map(str::to_string)
    };
    let (Some(device_code), Some(user_code), Some(uri), Some(complete)) = (
        text("device_code"),
        text("user_code"),
        text("verification_uri"),
        text("verification_uri_complete"),
    ) else {
        return Err(format!(
            "Invalid Kimi Code device authorization response: {}",
            json_text(&json)
        ));
    };

    let complete_val = JsonValue::String(complete.clone());
    let uri_val = JsonValue::String(uri);
    if trusted_http_url(Some(&complete_val), false).is_none()
        || trusted_http_url(Some(&uri_val), false).is_none()
    {
        return Err(format!(
            "Invalid Kimi Code device authorization response: {}",
            json_text(&json)
        ));
    }

    Ok(KimiDeviceAuth {
        device_code,
        user_code,
        verification_uri: complete,
        interval: positive(field(&json, "interval")).unwrap_or(DEFAULT_POLL_INTERVAL_SECONDS),
        expires_in: positive(field(&json, "expires_in")).unwrap_or(DEVICE_CODE_TIMEOUT_SECONDS),
    })
}

fn parse_poll_error(json: &Option<JsonValue>, status: u16) -> Poll<OAuthCredential> {
    let description = field(json, "error_description")
        .and_then(JsonValue::as_str)
        .map_or_else(String::new, |detail| format!(": {detail}"));
    match field(json, "error").and_then(JsonValue::as_str) {
        Some("authorization_pending") => Poll::Pending,
        Some("slow_down") => Poll::SlowDown(positive(field(json, "interval"))),
        Some("expired_token") => {
            Poll::Failed("Kimi Code device authorization expired. Please restart login.".into())
        }
        Some("access_denied") => Poll::Failed("Kimi Code login was denied.".into()),
        other => Poll::Failed(format!(
            "Kimi Code device token request failed (status {status}){}",
            other.map_or_else(String::new, |code| format!(": {code}{description}"))
        )),
    }
}

impl KimiCodingOAuth {
    fn parse_token(
        &self,
        json: &Option<JsonValue>,
        operation: &str,
    ) -> Result<OAuthCredential, String> {
        let access = field(json, "access_token")
            .and_then(JsonValue::as_str)
            .filter(|text| !text.is_empty());
        let refresh = field(json, "refresh_token")
            .and_then(JsonValue::as_str)
            .filter(|text| !text.is_empty());
        let expires_in = positive(field(json, "expires_in"));

        match (access, refresh, expires_in) {
            (Some(access), Some(refresh), Some(expires_in)) => Ok(OAuthCredential {
                refresh: refresh.into(),
                access: access.into(),
                expires: (self.clock)() as f64 + expires_in * 1000.0,
                extra: JsonMap::new(),
            }),
            _ => Err(format!(
                "Kimi Code token {operation} response missing fields: {}",
                json_text(json)
            )),
        }
    }

    fn classify_refresh_response(&self, response: &TextResponse, attempt: u32) -> RefreshOutcome {
        let json = read_json(response);
        if response.ok() {
            return RefreshOutcome::Done(self.parse_token(&json, "refresh"));
        }

        let status = response.status;
        let is_invalid_grant =
            field(&json, "error").and_then(JsonValue::as_str) == Some("invalid_grant");
        if status == 401 || status == 403 || is_invalid_grant {
            let description = field(&json, "error_description")
                .and_then(JsonValue::as_str)
                .map_or_else(String::new, |detail| format!(": {detail}"));
            return RefreshOutcome::Done(Err(format!(
                "Kimi Code token refresh unauthorized (status {status}){description}"
            )));
        }

        if (status == 429 || status >= 500) && attempt < REFRESH_MAX_RETRIES {
            return RefreshOutcome::Retry(format!(
                "Kimi Code token refresh failed with status {status}"
            ));
        }

        RefreshOutcome::Done(Err(format!(
            "Kimi Code token refresh failed with status {status}: {}",
            json_text(&json)
        )))
    }

    fn parse_poll_response(&self, response: &TextResponse) -> Poll<OAuthCredential> {
        if response.status >= 500 {
            return Poll::Failed(format_status_error("Kimi Code device token request", response));
        }
        let json = read_json(response);
        if response.ok() && field(&json, "access_token").is_some_and(JsonValue::is_string) {
            return match self.parse_token(&json, "poll") {
                Ok(token) => Poll::Complete(token),
                Err(message) => Poll::Failed(message),
            };
        }
        parse_poll_error(&json, response.status)
    }

    async fn poll_device_token(
        &self,
        transport: &dyn Transport,
        token_url: &str,
        device_code: &str,
        signal: Option<&AbortSignal>,
    ) -> Result<Poll<OAuthCredential>, String> {
        let fields = [
            ("client_id", CLIENT_ID),
            ("device_code", device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ];
        let response = post(transport, token_url, &fields, signal).await?;
        Ok(self.parse_poll_response(&response))
    }

    async fn refresh_token(
        &self,
        host: &str,
        refresh: &str,
        signal: Option<&AbortSignal>,
    ) -> Result<OAuthCredential, String> {
        let url = format!("{host}/api/oauth/token");
        let mut last_error: Option<String> = None;

        for attempt in 0..=REFRESH_MAX_RETRIES {
            refresh_backoff(attempt, signal).await?;
            if is_aborted(signal) {
                return Err("Kimi Code token refresh aborted".into());
            }
            let response = match post(
                self.transport.as_ref(),
                &url,
                &[
                    ("client_id", CLIENT_ID),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh),
                ],
                signal,
            )
            .await
            {
                Ok(response) => response,
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            };
            match self.classify_refresh_response(&response, attempt) {
                RefreshOutcome::Done(result) => return result,
                RefreshOutcome::Retry(error) => last_error = Some(error),
            }
        }

        Err(last_error.unwrap_or_else(|| "Kimi Code token refresh failed".into()))
    }
}

impl OAuthAuth for KimiCodingOAuth {
    fn name(&self) -> &str {
        "Kimi Code (subscription)"
    }

    fn is_subscription(&self) -> bool {
        true
    }

    fn login_label(&self) -> Option<&str> {
        Some("Sign in with Kimi Code")
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
    ) -> BoxFuture<'a, Result<OAuthCredential, String>> {
        Box::pin(async move {
            let host = oauth_host();
            let signal_owned = interaction.signal();
            let signal = signal_owned.as_ref();
            let transport = self.transport.as_ref();

            let response = post(
                transport,
                &format!("{host}/api/oauth/device_authorization"),
                &[("client_id", CLIENT_ID)],
                signal,
            )
            .await?;
            let auth = parse_device_auth(&response)?;

            interaction.notify(AuthEvent::DeviceCode {
                user_code: auth.user_code,
                verification_uri: auth.verification_uri,
                interval_seconds: Some(auth.interval),
                expires_in_seconds: Some(auth.expires_in),
            });

            let token_url = format!("{host}/api/oauth/token");
            poll_device_code_flow(
                &ClockLoginEnv(self.clock),
                signal,
                Some(auth.interval),
                Some(auth.expires_in),
                true,
                || self.poll_device_token(transport, &token_url, &auth.device_code, signal),
            )
            .await
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: Option<AbortSignal>,
    ) -> BoxFuture<'a, Result<OAuthCredential, String>> {
        Box::pin(async move {
            self.refresh_token(&oauth_host(), &credential.refresh, signal.as_ref())
                .await
        })
    }

    fn to_auth(&self, credential: &OAuthCredential) -> Result<ModelAuth, String> {
        Ok(ModelAuth {
            headers: Some(
                [(
                    "Authorization".to_string(),
                    Some(format!("Bearer {}", credential.access)),
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        })
    }
}

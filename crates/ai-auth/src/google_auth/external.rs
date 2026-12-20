//! Workload identity federation as google-auth-library 10.6.2 runs it: `external_account`
//! credentials (file, URL, certificate, AWS, or pluggable executable) and
//! `external_account_authorized_user` credentials, plus self-signed JWTs (`JWTAccess`).

use std::io::Read;
use proc_shim::command::{Command, Stdio};
use std::time::{Duration, Instant};

use ai_types::env::{ProviderEnv, provider_env_value};
use ai_types::http::{HeaderMap, HttpRequest, Transport};
use ultron_encoding::{Url, encode as base64_encode, encode_url, uri_encode_component};
use ultron_hash::{hex, hmac_sha256, sha256_hex};
use ultron_json::{JsonMap, JsonNumber, JsonValue, parse as parse_json, stringify};

use super::{
    AUTH_RETRY, AUTH_USER_AGENT, DEFAULT_UNIVERSE, Fail, NO_RETRY, ResponseType, SCOPE, absolute,
    gaxios, read_checked_file, realpath, sign_rs256,
};
use crate::oauth_flow::form_urlencode;

const STS_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const STS_REQUEST_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const DEFAULT_TOKEN_LIFESPAN: &str = "3600";
const WORKFORCE_AUDIENCE_PREFIX: &str = "//iam.googleapis.com/locations/";
const SAML_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:saml2";
const OIDC_TOKEN_TYPE_ID: &str = "urn:ietf:params:oauth:token-type:id_token";
const OIDC_TOKEN_TYPE_JWT: &str = "urn:ietf:params:oauth:token-type:jwt";
const MIN_EXEC_TIMEOUT_MS: f64 = 5_000.0;
const MAX_EXEC_TIMEOUT_MS: f64 = 120_000.0;
const DEFAULT_EXEC_TIMEOUT_MS: f64 = 30_000.0;
const EXECUTABLE_POLL_STEP: Duration = Duration::from_millis(10);
const NO_SOURCE: &str = concat!(
    "No valid Identity Pool \"credential_source\" provided, ",
    "must be either file, url, or certificate.",
);
const NO_EXECUTABLE_SOURCE: &str = "No valid Pluggable Auth \"credential_source\" provided.";

/// `originalOrCamelOptions(obj).get(key)`: the snake-case key, else its camel-case spelling,
/// skipping null.
pub(super) fn camel_option<'a>(json: &'a JsonValue, key: &str) -> Option<&'a JsonValue> {
    let non_null = |val: &&JsonValue| !val.is_null();
    json.get(key).filter(non_null).or_else(|| {
        let mut camel = String::new();
        let mut upper = false;
        for ch in key.chars() {
            if ch == '_' && !upper {
                upper = true;
            } else if upper {
                camel.extend(ch.to_uppercase());
                upper = false;
            } else {
                camel.push(ch);
            }
        }
        if upper {
            camel.push('_');
        }
        json.get(&camel).filter(non_null)
    })
}

fn truthy_string(json: &JsonValue, key: &str) -> Option<String> {
    camel_option(json, key)
        .filter(|val| jsrt::value::truthy(Some(val)))
        .map(|val| jsrt::value::string(Some(val)))
}

#[derive(Clone, Debug)]
enum Format {
    Text,
    Json(String),
}

#[derive(Clone, Debug)]
enum Source {
    File {
        path: String,
        format: Format,
    },
    Url {
        url: String,
        headers: HeaderMap,
        format: Format,
    },
    Certificate(super::certificate::CertificateSource),
    Aws {
        region_url: Option<String>,
        url: Option<String>,
        imdsv2_url: Option<String>,
        verification_url: String,
    },
    Executable {
        command: Vec<String>,
        timeout_ms: f64,
        output_file: Option<String>,
    },
}

/// An `external_account` client (`BaseExternalAccountClient` and its subclasses).
#[derive(Clone, Debug)]
pub(crate) struct External {
    pub(super) universe: String,
    pub(super) quota: Option<String>,
    token_url: String,
    client: Option<(String, String)>,
    audience: String,
    subject_token_type: Option<String>,
    workforce_pool_user_project: Option<String>,
    impersonation_url: Option<String>,
    lifetime: String,
    source: Source,
}

fn read_audience(
    json: &JsonValue,
    workforce_pool_user_project: Option<&str>,
) -> Result<String, Fail> {
    let audience = match camel_option(json, "audience") {
        Some(JsonValue::String(text)) => text.clone(),
        None => {
            return Err(Fail::typed(
                "TypeError",
                "Cannot read properties of undefined (reading 'match')",
            ));
        }
        Some(_) => {
            return Err(Fail::typed(
                "TypeError",
                "this.audience.match is not a function",
            ));
        }
    };
    if workforce_pool_user_project.is_some() && !is_workforce_audience(&audience) {
        return Err(Fail::new(
            "workforcePoolUserProject should not be set for non-workforce pool credentials.",
        ));
    }
    Ok(audience)
}

impl External {
    pub(super) fn from_json(json: &JsonValue) -> Result<External, Fail> {
        let universe = camel_option(json, "universe_domain")
            .map_or_else(|| DEFAULT_UNIVERSE.into(), |val| jsrt::value::string(Some(val)));
        let token_url = camel_option(json, "token_url").map_or_else(
            || format!("https://sts.{universe}/v1/token"),
            |val| jsrt::value::string(Some(val)),
        );
        let client = truthy_string(json, "client_id").map(|id| {
            let secret = truthy_string(json, "client_secret").unwrap_or_default();
            (id, secret)
        });
        let workforce_pool_user_project = truthy_string(json, "workforce_pool_user_project");
        let audience = read_audience(json, workforce_pool_user_project.as_deref())?;
        let lifetime = camel_option(json, "service_account_impersonation")
            .and_then(|val| camel_option(val, "token_lifetime_seconds"))
            .filter(|val| jsrt::value::truthy(Some(val)))
            .map_or_else(
                || DEFAULT_TOKEN_LIFESPAN.to_string(),
                |val| jsrt::value::string(Some(val)),
            );
        let source = credential_source(json)?;

        Ok(External {
            universe,
            quota: truthy_string(json, "quota_project_id"),
            token_url,
            client,
            audience,
            subject_token_type: camel_option(json, "subject_token_type")
                .map(|val| jsrt::value::string(Some(val))),
            workforce_pool_user_project,
            impersonation_url: truthy_string(json, "service_account_impersonation_url"),
            lifetime,
            source,
        })
    }

    fn sts_exchange_request(&self, subject_token: &str) -> HttpRequest {
        let mut fields: Vec<(&str, &str)> = vec![
            ("grant_type", STS_GRANT_TYPE),
            ("audience", &self.audience),
            ("scope", SCOPE),
            ("requested_token_type", STS_REQUEST_TOKEN_TYPE),
            ("subject_token", subject_token),
        ];
        if let Some(kind) = &self.subject_token_type {
            fields.push(("subject_token_type", kind));
        }

        let options = match (&self.client, &self.workforce_pool_user_project) {
            (None, Some(project)) => {
                let mut opts = JsonMap::new();
                opts.insert("userProject".into(), JsonValue::String(project.clone()));
                Some(stringify(&JsonValue::Object(opts)))
            }
            _ => None,
        };
        if let Some(options) = &options {
            fields.push(("options", options));
        }

        let mut headers: HeaderMap = [
            (
                "content-type".to_string(),
                "application/x-www-form-urlencoded;charset=UTF-8".to_string(),
            ),
            ("accept".to_string(), "application/json".to_string()),
        ]
        .into();
        if let Some((id, secret)) = &self.client {
            headers.insert("authorization".into(), basic(id, secret));
        }

        HttpRequest {
            method: "POST".into(),
            url: self.token_url.clone(),
            headers,
            body: form_urlencode(&fields),
        }
    }

    async fn impersonate_access_token(
        &self,
        transport: &dyn Transport,
        url: &str,
        token: &str,
        is_mtls: bool,
    ) -> Result<String, Fail> {
        let mut headers: HeaderMap = [
            ("content-type".to_string(), "application/json".to_string()),
            ("accept".to_string(), "application/json".to_string()),
            ("authorization".to_string(), format!("Bearer {token}")),
        ]
        .into();
        if !is_mtls {
            headers.insert("user-agent".into(), AUTH_USER_AGENT.into());
        }

        let mut body_map = JsonMap::new();
        body_map.insert(
            "scope".into(),
            JsonValue::Array(vec![JsonValue::String(SCOPE.into())]),
        );
        body_map.insert(
            "lifetime".into(),
            JsonValue::String(format!("{}s", self.lifetime)),
        );

        let request = HttpRequest {
            method: "POST".into(),
            url: url.to_string(),
            headers,
            body: stringify(&JsonValue::Object(body_map)),
        };
        let response = gaxios(transport, request, &AUTH_RETRY, ResponseType::Json).await?;
        Ok(jsrt::value::string(response.data.get("accessToken")))
    }

    pub(super) async fn access_token(
        &self,
        env: Option<&ProviderEnv>,
        transport: &dyn Transport,
    ) -> Result<String, Fail> {
        let (subject_token, mtls) = match &self.source {
            Source::Certificate(source) => {
                let token = source.subject_token(env)?;
                let mtls = transport
                    .with_client_identity(&token.cert, &token.key)
                    .map_err(Fail::new)?;
                (token.token, Some(mtls))
            }
            _ => (self.subject_token(env, transport).await?, None),
        };

        let active_transport: &dyn Transport = mtls.as_deref().unwrap_or(transport);
        let request = self.sts_exchange_request(&subject_token);
        let token = oauth_exchange(active_transport, request).await?;
        let Some(url) = &self.impersonation_url else {
            return Ok(token);
        };
        self.impersonate_access_token(active_transport, url, &token, mtls.is_some())
            .await
    }

    async fn subject_token(
        &self,
        env: Option<&ProviderEnv>,
        transport: &dyn Transport,
    ) -> Result<String, Fail> {
        match &self.source {
            Source::File { path, format } => file_subject_token(path, format),
            Source::Url {
                url,
                headers,
                format,
            } => url_subject_token(transport, url, headers, format).await,
            Source::Certificate(source) => source.subject_token(env).map(|token| token.token),
            Source::Aws {
                region_url,
                url,
                imdsv2_url,
                verification_url,
            } => {
                let aws = AwsSource {
                    region_url: region_url.as_deref(),
                    url: url.as_deref(),
                    imdsv2_url: imdsv2_url.as_deref(),
                };
                let region = aws.region(env, transport).await?;
                let credentials = aws.credentials(env, transport).await?;
                let url = verification_url.replacen("{region}", &region, 1);
                let now = jsrt::date::now_ms();
                aws_subject_token(&url, &region, &credentials, &self.audience, now)
                    .map_err(|message| Fail::typed("TypeError", message))
            }
            Source::Executable {
                command,
                timeout_ms,
                output_file,
            } => {
                self.executable_token(env, command, *timeout_ms, output_file.as_deref())
                    .await
            }
        }
    }
}

/// `//iam.googleapis.com/locations/[^/]+/workforcePools/[^/]+/providers/.+` anywhere in audience.
fn is_workforce_audience(audience: &str) -> bool {
    audience
        .match_indices(WORKFORCE_AUDIENCE_PREFIX)
        .any(|(offset, _)| {
            let rest = &audience[offset + WORKFORCE_AUDIENCE_PREFIX.len()..];
            let Some((location, rest)) = rest.split_once('/') else {
                return false;
            };
            let Some(rest) = rest.strip_prefix("workforcePools/") else {
                return false;
            };
            let Some((pool, rest)) = rest.split_once('/') else {
                return false;
            };
            let provider = rest.strip_prefix("providers/").unwrap_or_default();
            !location.is_empty() && !pool.is_empty() && !provider.is_empty()
        })
}

fn basic(id: &str, secret: &str) -> String {
    format!("Basic {}", base64_encode(format!("{id}:{secret}").as_bytes()))
}

fn parse_source_format(source: &JsonValue) -> Result<Format, Fail> {
    let format_opts = camel_option(source, "format")
        .cloned()
        .unwrap_or(JsonValue::Null);
    let format_type = truthy_string(&format_opts, "type").unwrap_or_else(|| "text".into());
    if format_type != "json" && format_type != "text" {
        return Err(Fail::new(format!(
            "Invalid credential_source format \"{format_type}\""
        )));
    }
    let field = truthy_string(&format_opts, "subject_token_field_name");
    match (format_type.as_str(), field) {
        ("json", Some(field)) => Ok(Format::Json(field)),
        ("json", None) => Err(Fail::new(
            "Missing subject_token_field_name for JSON credential_source format",
        )),
        _ => Ok(Format::Text),
    }
}

fn parse_url_headers(source: &JsonValue) -> HeaderMap {
    match camel_option(source, "headers") {
        Some(JsonValue::Object(map)) => map
            .iter()
            .map(|(key, val)| (key.to_lowercase(), jsrt::value::string(Some(val))))
            .collect(),
        _ => HeaderMap::new(),
    }
}

fn identity_pool_source(source: &JsonValue, format: Format) -> Result<Source, Fail> {
    let file = truthy_string(source, "file");
    let url = truthy_string(source, "url");
    let certificate =
        camel_option(source, "certificate").filter(|val| jsrt::value::truthy(Some(val)));
    let count = [file.is_some(), url.is_some(), certificate.is_some()]
        .into_iter()
        .filter(|set| *set)
        .count();
    if count != 1 {
        return Err(Fail::new(NO_SOURCE));
    }
    if let Some(path) = file {
        return Ok(Source::File { path, format });
    }
    if let Some(url) = url {
        return Ok(Source::Url {
            url,
            headers: parse_url_headers(source),
            format,
        });
    }
    match certificate {
        Some(certificate) => {
            super::certificate::CertificateSource::from_json(certificate).map(Source::Certificate)
        }
        None => Err(Fail::new(NO_SOURCE)),
    }
}

fn credential_source(json: &JsonValue) -> Result<Source, Fail> {
    let source = json.get("credential_source").filter(|val| !val.is_null());
    if source.is_some_and(|src| jsrt::value::truthy(src.get("environment_id"))) {
        return aws_source(source.unwrap_or(&JsonValue::Null));
    }
    if source.is_some_and(|src| jsrt::value::truthy(src.get("executable"))) {
        return executable_source(source.unwrap_or(&JsonValue::Null));
    }
    let Some(source) =
        camel_option(json, "credential_source").filter(|val| jsrt::value::truthy(Some(val)))
    else {
        return Err(Fail::new(
            "A credential source or subject token supplier must be specified.",
        ));
    };
    let format = parse_source_format(source)?;
    identity_pool_source(source, format)
}

fn file_subject_token(path: &str, format: &Format) -> Result<String, Fail> {
    let text = read_checked_file(path)?;
    let token = match format {
        Format::Text => JsonValue::String(text),
        Format::Json(field) => {
            if let Some(message) = jsrt::json::parse(&text).err() {
                return Err(Fail::typed("SyntaxError", message));
            }
            let json = parse_json(&text).unwrap_or(JsonValue::Null);
            json.get(field).cloned().unwrap_or(JsonValue::Null)
        }
    };
    if !jsrt::value::truthy(Some(&token)) {
        return Err(Fail::new(
            "Unable to parse the subject_token from the credential_source file",
        ));
    }
    Ok(jsrt::value::string(Some(&token)))
}

async fn url_subject_token(
    transport: &dyn Transport,
    url: &str,
    headers: &HeaderMap,
    format: &Format,
) -> Result<String, Fail> {
    let mut headers = headers.clone();
    headers.insert("user-agent".into(), AUTH_USER_AGENT.into());
    let kind = match format {
        Format::Text => ResponseType::Text,
        Format::Json(_) => {
            headers.insert("accept".into(), "application/json".into());
            ResponseType::Json
        }
    };

    let request = HttpRequest {
        method: "GET".into(),
        url: url.into(),
        headers,
        body: String::new(),
    };
    let data = gaxios(transport, request, &AUTH_RETRY, kind).await?.data;
    let token = match format {
        Format::Text => data,
        Format::Json(field) => data.get(field).cloned().unwrap_or(JsonValue::Null),
    };
    if !jsrt::value::truthy(Some(&token)) {
        return Err(Fail::new(
            "Unable to parse the subject_token from the credential_source URL",
        ));
    }
    Ok(jsrt::value::string(Some(&token)))
}

fn aws_source(source: &JsonValue) -> Result<Source, Fail> {
    let environment_id = truthy_string(source, "environment_id").unwrap_or_default();
    let verification_url = truthy_string(source, "regional_cred_verification_url");
    let version = environment_id
        .strip_prefix("aws")
        .filter(|ver| !ver.is_empty() && ver.bytes().all(|byte| byte.is_ascii_digit()));

    let (Some(version), Some(verification_url)) = (version, verification_url) else {
        return Err(Fail::new("No valid AWS \"credential_source\" provided"));
    };
    if version.trim_start_matches('0') != "1" {
        return Err(Fail::new(format!(
            "aws version \"{version}\" is not supported in the current build."
        )));
    }

    Ok(Source::Aws {
        region_url: truthy_string(source, "region_url"),
        url: truthy_string(source, "url"),
        imdsv2_url: truthy_string(source, "imdsv2_session_token_url"),
        verification_url,
    })
}

/// AWS security credentials (`AwsSecurityCredentials`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub token: Option<String>,
}

struct AwsSource<'a> {
    region_url: Option<&'a str>,
    url: Option<&'a str>,
    imdsv2_url: Option<&'a str>,
}

impl AwsSource<'_> {
    async fn metadata_text(
        transport: &dyn Transport,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        kind: ResponseType,
    ) -> Result<JsonValue, Fail> {
        let mut map: HeaderMap = headers
            .iter()
            .map(|(key, val)| ((*key).to_string(), (*val).to_string()))
            .collect();
        map.insert("user-agent".into(), AUTH_USER_AGENT.into());
        if kind == ResponseType::Json {
            map.insert("accept".into(), "application/json".into());
        }
        let request = HttpRequest {
            method: method.into(),
            url: url.into(),
            headers: map,
            body: String::new(),
        };
        Ok(gaxios(transport, request, &NO_RETRY, kind).await?.data)
    }

    async fn session_token(&self, transport: &dyn Transport) -> Result<Option<String>, Fail> {
        let Some(url) = self.imdsv2_url else {
            return Ok(None);
        };
        let data = Self::metadata_text(
            transport,
            "PUT",
            url,
            &[("x-aws-ec2-metadata-token-ttl-seconds", "300")],
            ResponseType::Text,
        )
        .await?;
        Ok(Some(jsrt::value::string(Some(&data))))
    }

    async fn region(
        &self,
        env: Option<&ProviderEnv>,
        transport: &dyn Transport,
    ) -> Result<String, Fail> {
        if let Some(region) = provider_env_value("AWS_REGION", env)
            .or_else(|| provider_env_value("AWS_DEFAULT_REGION", env))
        {
            return Ok(region);
        }

        let session = self.session_token(transport).await?;
        let Some(url) = self.region_url else {
            return Err(Fail::typed(
                "RangeError",
                "Unable to determine AWS region due to missing \"options.credential_source.region_url\"",
            ));
        };
        let headers: Vec<(&str, &str)> = session
            .as_deref()
            .map(|token| ("x-aws-ec2-metadata-token", token))
            .into_iter()
            .collect();
        let zone = jsrt::value::string(Some(
            &Self::metadata_text(transport, "GET", url, &headers, ResponseType::Text).await?,
        ));
        let mut chars: Vec<char> = zone.chars().collect();
        chars.pop();
        Ok(chars.into_iter().collect())
    }

    async fn credentials(
        &self,
        env: Option<&ProviderEnv>,
        transport: &dyn Transport,
    ) -> Result<AwsCredentials, Fail> {
        if let (Some(access_key_id), Some(secret_access_key)) = (
            provider_env_value("AWS_ACCESS_KEY_ID", env),
            provider_env_value("AWS_SECRET_ACCESS_KEY", env),
        ) {
            return Ok(AwsCredentials {
                access_key_id,
                secret_access_key,
                token: provider_env_value("AWS_SESSION_TOKEN", env),
            });
        }

        let session = self.session_token(transport).await?;
        let headers: Vec<(&str, &str)> = session
            .as_deref()
            .map(|token| ("x-aws-ec2-metadata-token", token))
            .into_iter()
            .collect();
        let Some(url) = self.url else {
            return Err(Fail::new(
                "Unable to determine AWS role name due to missing \"options.credential_source.url\"",
            ));
        };

        let role = jsrt::value::string(Some(
            &Self::metadata_text(transport, "GET", url, &headers, ResponseType::Text).await?,
        ));
        let data = Self::metadata_text(
            transport,
            "GET",
            &format!("{url}/{role}"),
            &headers,
            ResponseType::Json,
        )
        .await?;

        Ok(AwsCredentials {
            access_key_id: jsrt::value::string(data.get("AccessKeyId")),
            secret_access_key: jsrt::value::string(data.get("SecretAccessKey")),
            token: data
                .get("Token")
                .filter(|val| jsrt::value::truthy(Some(val)))
                .map(|val| jsrt::value::string(Some(val))),
        })
    }
}

fn amz_date(epoch_ms: i64) -> String {
    let secs = epoch_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = jsrt::date::civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// `AwsClient.retrieveSubjectToken`: GetCallerIdentity signed with SigV4 at `now_ms`.
pub fn aws_subject_token(
    url: &str,
    region: &str,
    credentials: &AwsCredentials,
    audience: &str,
    now_ms: i64,
) -> Result<String, String> {
    let parsed = Url::parse(url).map_err(|_| "Invalid URL".to_string())?;
    let host = match (parsed.host_str(), parsed.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.to_string(),
        (None, _) => String::new(),
    };
    let path = parsed.path().to_string();
    let query = parsed.query().unwrap_or_default().to_string();
    let service = host.split('.').next().unwrap_or_default().to_string();
    let date = amz_date(now_ms);
    let day = &date[..8];

    let mut signed: Vec<(&str, String)> =
        vec![("host", host.clone()), ("x-amz-date", date.clone())];
    if let Some(token) = &credentials.token {
        signed.push(("x-amz-security-token", token.clone()));
    }

    let canonical_headers: String = signed
        .iter()
        .map(|(key, val)| format!("{key}:{val}\n"))
        .collect();
    let signed_headers = signed
        .iter()
        .map(|(key, _)| *key)
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request = format!(
        "POST\n{path}\n{query}\n{canonical_headers}\n{signed_headers}\n{}",
        sha256_hex(b"")
    );
    let scope = format!("{day}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let mut signing_key = hmac_sha256(
        format!("AWS4{}", credentials.secret_access_key).as_bytes(),
        day.as_bytes(),
    );
    for part in [region, service.as_str(), "aws4_request"] {
        signing_key = hmac_sha256(&signing_key, part.as_bytes());
    }
    let signature = hex(&hmac_sha256(&signing_key, string_to_sign.as_bytes()));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        credentials.access_key_id
    );

    let mut headers = vec![
        ("authorization", authorization),
        ("host", host),
        ("x-amz-date", date),
    ];
    if let Some(token) = &credentials.token {
        headers.push(("x-amz-security-token", token.clone()));
    }
    headers.push(("x-goog-cloud-target-resource", audience.to_string()));

    let header_items: Vec<JsonValue> = headers
        .into_iter()
        .map(|(key, value)| {
            let mut item = JsonMap::new();
            item.insert("key".into(), JsonValue::String(key.into()));
            item.insert("value".into(), JsonValue::String(value));
            JsonValue::Object(item)
        })
        .collect();

    let mut request = JsonMap::new();
    request.insert("url".into(), JsonValue::String(url.into()));
    request.insert("method".into(), JsonValue::String("POST".into()));
    request.insert("headers".into(), JsonValue::Array(header_items));
    Ok(uri_encode_component(&stringify(&JsonValue::Object(request))))
}

fn executable_source(source: &JsonValue) -> Result<Source, Fail> {
    let executable = source.get("executable").cloned().unwrap_or(JsonValue::Null);
    let Some(command) = executable
        .get("command")
        .filter(|val| jsrt::value::truthy(Some(val)))
    else {
        return Err(Fail::new(NO_EXECUTABLE_SOURCE));
    };

    let command = jsrt::value::string(Some(command));
    let timeout_ms = match executable.get("timeout_millis") {
        None => DEFAULT_EXEC_TIMEOUT_MS,
        Some(value) => {
            let millis = jsrt::value::number(value);
            if !(MIN_EXEC_TIMEOUT_MS..=MAX_EXEC_TIMEOUT_MS).contains(&millis) {
                return Err(Fail::new(
                    "Timeout must be between 5000 and 120000 milliseconds.",
                ));
            }
            millis
        }
    };
    let output_file = executable
        .get("output_file")
        .filter(|val| !val.is_null())
        .map(|val| jsrt::value::string(Some(val)));

    Ok(Source::Executable {
        command: parse_command(&command)?,
        timeout_ms,
        output_file,
    })
}

fn scan_command_token(chars: &[char], mut idx: usize) -> usize {
    while idx < chars.len() {
        if !chars[idx].is_whitespace() && chars[idx] != '"' {
            idx += 1;
        } else if chars[idx] == '"'
            && let Some(close) = chars[idx + 1..].iter().position(|ch| *ch == '"')
        {
            idx += close + 2;
        } else {
            break;
        }
    }
    idx
}

fn unquote_token(text: String) -> String {
    if text.len() >= 2 && text.starts_with('"') && text.ends_with('"') {
        text[1..text.len() - 1].to_string()
    } else {
        text
    }
}

fn parse_command(command: &str) -> Result<Vec<String>, Fail> {
    let chars: Vec<char> = command.chars().collect();
    let mut components = Vec::new();
    let mut idx = 0;

    while idx < chars.len() {
        let end = scan_command_token(&chars, idx);
        if end > idx {
            let text: String = chars[idx..end].iter().collect();
            components.push(unquote_token(text));
            idx = end;
        } else {
            idx += 1;
        }
    }

    if components.is_empty() {
        return Err(Fail::new(format!(
            "Provided command: \"{command}\" could not be parsed."
        )));
    }
    Ok(components)
}

struct ExecutableResponse {
    version: f64,
    success: bool,
    expiration: Option<JsonValue>,
    token: String,
    code: String,
    message: String,
}

impl ExecutableResponse {
    fn parse(json: &JsonValue) -> Result<ExecutableResponse, Option<String>> {
        if json.is_null() {
            return Err(None);
        }
        if !jsrt::value::truthy(json.get("version")) {
            return Err(Some(
                "Executable response must contain a 'version' field.".into(),
            ));
        }
        let Some(success) = json.get("success") else {
            return Err(Some(
                "Executable response must contain a 'success' field.".into(),
            ));
        };

        let mut response = ExecutableResponse {
            version: jsrt::value::number(json.get("version").unwrap_or(&JsonValue::Null)),
            success: jsrt::value::truthy(Some(success)),
            expiration: None,
            token: String::new(),
            code: String::new(),
            message: String::new(),
        };

        if response.success {
            parse_success_response(json, &mut response)?;
        } else {
            parse_failure_response(json, &mut response)?;
        }
        Ok(response)
    }

    fn is_expired(&self) -> bool {
        self.expiration.as_ref().is_some_and(|val| {
            jsrt::value::number(val) < (jsrt::date::now_ms() as f64 / 1000.0).round()
        })
    }
}

fn parse_success_response(
    json: &JsonValue,
    response: &mut ExecutableResponse,
) -> Result<(), Option<String>> {
    response.expiration = json.get("expiration_time").cloned();
    let token_type = json
        .get("token_type")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    if ![SAML_TOKEN_TYPE, OIDC_TOKEN_TYPE_ID, OIDC_TOKEN_TYPE_JWT].contains(&token_type) {
        return Err(Some(format!(
            concat!(
                "Executable response must contain a 'token_type' field when successful ",
                "and it must be one of {}, {}, or {}.",
            ),
            OIDC_TOKEN_TYPE_ID, OIDC_TOKEN_TYPE_JWT, SAML_TOKEN_TYPE
        )));
    }

    let (field, message) = if token_type == SAML_TOKEN_TYPE {
        (
            "saml_response",
            format!(
                concat!(
                    "Executable response must contain a 'saml_response' field ",
                    "when token_type={}.",
                ),
                SAML_TOKEN_TYPE
            ),
        )
    } else {
        (
            "id_token",
            format!(
                concat!(
                    "Executable response must contain a 'id_token' field ",
                    "when token_type={} or {}.",
                ),
                OIDC_TOKEN_TYPE_ID, OIDC_TOKEN_TYPE_JWT
            ),
        )
    };
    if !jsrt::value::truthy(json.get(field)) {
        return Err(Some(message));
    }
    response.token = jsrt::value::string(json.get(field));
    Ok(())
}

fn parse_failure_response(
    json: &JsonValue,
    response: &mut ExecutableResponse,
) -> Result<(), Option<String>> {
    if !jsrt::value::truthy(json.get("code")) {
        return Err(Some(
            "Executable response must contain a 'code' field when unsuccessful.".into(),
        ));
    }
    if !jsrt::value::truthy(json.get("message")) {
        return Err(Some(
            "Executable response must contain a 'message' field when unsuccessful.".into(),
        ));
    }
    response.code = jsrt::value::string(json.get("code"));
    response.message = jsrt::value::string(json.get("message"));
    Ok(())
}

fn executable_error(message: &str, code: &str) -> Fail {
    Fail::new(format!(
        "The executable failed with exit code: {code} and error message: {message}."
    ))
}

fn validate_executable_response(
    response: ExecutableResponse,
    output_file: Option<&str>,
) -> Result<String, Fail> {
    if response.version > 1.0 {
        return Err(Fail::new(
            "Version of executable is not currently supported, maximum supported version is 1.",
        ));
    }
    if !response.success {
        return Err(executable_error(&response.message, &response.code));
    }
    if output_file.is_some() && !jsrt::value::truthy(response.expiration.as_ref()) {
        return Err(Fail::new(concat!(
            "The executable response must contain the `expiration_time` field ",
            "for successful responses when an output_file has been specified ",
            "in the configuration.",
        )));
    }
    if response.is_expired() {
        return Err(Fail::new("Executable response is expired."));
    }
    Ok(response.token)
}

impl External {
    fn executable_env_vars(&self, output_file: Option<&str>) -> Result<Vec<(String, String)>, Fail> {
        let mut vars = vec![(
            "GOOGLE_EXTERNAL_ACCOUNT_AUDIENCE".to_string(),
            self.audience.clone(),
        )];
        if let Some(kind) = &self.subject_token_type {
            vars.push(("GOOGLE_EXTERNAL_ACCOUNT_TOKEN_TYPE".into(), kind.clone()));
        }
        vars.push(("GOOGLE_EXTERNAL_ACCOUNT_INTERACTIVE".into(), "0".into()));
        if let Some(path) = output_file {
            vars.push(("GOOGLE_EXTERNAL_ACCOUNT_OUTPUT_FILE".into(), path.into()));
        }
        if let Some(email) = self.impersonated_email()? {
            vars.push(("GOOGLE_EXTERNAL_ACCOUNT_IMPERSONATED_EMAIL".into(), email));
        }
        Ok(vars)
    }

    async fn executable_token(
        &self,
        env: Option<&ProviderEnv>,
        command: &[String],
        timeout_ms: f64,
        output_file: Option<&str>,
    ) -> Result<String, Fail> {
        if provider_env_value("GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES", env).as_deref()
            != Some("1")
        {
            return Err(Fail::new(concat!(
                "Pluggable Auth executables need to be explicitly allowed to run ",
                "by setting the GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES ",
                "environment Variable to 1.",
            )));
        }

        let cached = match output_file {
            Some(path) => cached_response(path)?,
            None => None,
        };
        let response = match cached {
            Some(response) => response,
            None => {
                let vars = self.executable_env_vars(output_file)?;
                run_executable(command, timeout_ms, env, &vars).await?
            }
        };
        validate_executable_response(response, output_file)
    }

    fn impersonated_email(&self) -> Result<Option<String>, Fail> {
        let Some(url) = &self.impersonation_url else {
            return Ok(None);
        };
        if url.encode_utf16().count() > 256 {
            return Err(Fail::typed("RangeError", format!("URL is too long: {url}")));
        }
        let Some(head) = url.strip_suffix(":generateAccessToken") else {
            return Ok(None);
        };
        Ok(head
            .rfind("serviceAccounts/")
            .map(|offset| &head[offset + "serviceAccounts/".len()..])
            .filter(|email| !email.is_empty() && !email.contains(':'))
            .map(str::to_string))
    }
}

fn cached_response(path: &str) -> Result<Option<ExecutableResponse>, Fail> {
    if path.is_empty() {
        return Ok(None);
    }
    let Ok(real) = realpath(&absolute(path)) else {
        return Ok(None);
    };
    if !std::fs::symlink_metadata(&real).is_ok_and(|meta| meta.is_file()) {
        return Ok(None);
    }

    let raw = std::fs::read(&real)
        .map_err(|error| Fail::new(jsrt::fs::error_message(&error, "open", &real)))?;
    let text = String::from_utf8_lossy(&raw);
    if text.is_empty() {
        return Ok(None);
    }

    let invalid = || Fail::new(format!("The output file contained an invalid response: {text}"));
    if jsrt::json::parse(&text).is_err() {
        return Err(invalid());
    }
    let json = parse_json(&text).unwrap_or(JsonValue::Null);
    match ExecutableResponse::parse(&json) {
        Ok(response) => Ok((!response.is_expired() && response.success).then_some(response)),
        Err(Some(message)) => Err(Fail::new(message)),
        Err(None) => Err(invalid()),
    }
}

fn run_executable_blocking(
    command: Vec<String>,
    timeout: Duration,
    env: Option<ProviderEnv>,
    vars: Vec<(String, String)>,
) -> Result<(String, Option<i32>), Fail> {
    let spawn_error = |err: std::io::Error| {
        executable_error("", &(-err.raw_os_error().unwrap_or(1)).to_string())
    };
    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(env_map) = &env {
        cmd.envs(env_map.iter().filter(|(_, val)| !val.is_empty()));
    }
    cmd.envs(vars.iter().map(|(key, val)| (key, val)));

    let mut child = cmd.spawn().map_err(spawn_error)?;
    drop(cmd);

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let reader_handle = std::thread::spawn(move || {
        let stderr_handle = std::thread::spawn(move || {
            let mut err_bytes = Vec::new();
            if let Some(mut stderr) = stderr_pipe {
                let _ = stderr.read_to_end(&mut err_bytes);
            }
            err_bytes
        });
        let mut bytes = Vec::new();
        if let Some(mut stdout) = stdout_pipe {
            let _ = stdout.read_to_end(&mut bytes);
        }
        bytes.extend_from_slice(&stderr_handle.join().unwrap_or_default());
        bytes
    });

    let deadline = Instant::now() + timeout;
    let status = wait_child_until(&mut child, deadline, reader_handle)?;
    Ok(status)
}

fn wait_child_until(
    child: &mut proc_shim::command::Child,
    deadline: Instant,
    reader_handle: std::thread::JoinHandle<Vec<u8>>,
) -> Result<(String, Option<i32>), Fail> {
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                kill_and_join(child, reader_handle);
                return Err(Fail::new(
                    "The executable failed to finish within the timeout specified.",
                ));
            }
            Ok(None) => std::thread::sleep(EXECUTABLE_POLL_STEP),
            Err(error) => {
                kill_and_join(child, reader_handle);
                return Err(Fail::new(error.to_string()));
            }
        }
    };

    let bytes = reader_handle.join().unwrap_or_default();
    let output = String::from_utf8_lossy(&bytes).into_owned();
    Ok((output, status.code()))
}

fn kill_and_join(
    child: &mut proc_shim::command::Child,
    reader_handle: std::thread::JoinHandle<Vec<u8>>,
) {
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader_handle.join();
}

fn parse_executable_output(output: &str, code: &str) -> Result<ExecutableResponse, Fail> {
    if code != "0" {
        return Err(executable_error(output, code));
    }
    let invalid = || Fail::new(format!("The executable returned an invalid response: {output}"));
    if jsrt::json::parse(output).is_err() {
        return Err(invalid());
    }
    let json = parse_json(output).unwrap_or(JsonValue::Null);
    ExecutableResponse::parse(&json).map_err(|message| message.map_or_else(invalid, Fail::new))
}

async fn run_executable(
    command: &[String],
    timeout_ms: f64,
    env: Option<&ProviderEnv>,
    vars: &[(String, String)],
) -> Result<ExecutableResponse, Fail> {
    let command = command.to_vec();
    let env = env.cloned();
    let vars = vars.to_vec();
    let limit = Duration::from_millis(timeout_ms.max(1.0) as u64);

    let (output, exit_code) =
        ultron_async::spawn_blocking(move || run_executable_blocking(command, limit, env, vars))
            .await
            .ok_or_else(|| Fail::new("blocking task cancelled"))??;

    let code = exit_code.map_or_else(|| "null".to_string(), |val| val.to_string());
    parse_executable_output(&output, &code)
}

async fn oauth_exchange(transport: &dyn Transport, request: HttpRequest) -> Result<String, Fail> {
    match gaxios(transport, request, &AUTH_RETRY, ResponseType::Json).await {
        Ok(response) => Ok(jsrt::value::string(response.data.get("access_token"))),
        Err(mut fail) => {
            if let Some(data) = fail.data.as_deref() {
                fail.message = format_oauth_error_body(data);
            }
            Err(fail)
        }
    }
}

fn format_oauth_error_body(data: &JsonValue) -> String {
    let field = |key: &str| data.get(key).map(|val| jsrt::value::string(Some(val)));
    let code = field("error").unwrap_or_else(|| "undefined".into());
    let mut message = format!("Error code {code}");
    if let Some(description) = field("error_description") {
        message.push_str(&format!(": {description}"));
    }
    if let Some(uri) = field("error_uri") {
        message.push_str(&format!(" - {uri}"));
    }
    message
}

/// An `external_account_authorized_user` client.
#[derive(Clone, Debug)]
pub(crate) struct ExternalUser {
    pub(super) universe: String,
    pub(super) quota: Option<String>,
    token_url: String,
    client_id: String,
    client_secret: String,
    refresh_token: String,
}

impl ExternalUser {
    pub(super) fn from_json(json: &JsonValue) -> ExternalUser {
        let universe = camel_option(json, "universe_domain")
            .map_or_else(|| DEFAULT_UNIVERSE.into(), |val| jsrt::value::string(Some(val)));
        let plain = |key: &str| jsrt::value::string(json.get(key).filter(|val| !val.is_null()));

        ExternalUser {
            token_url: json
                .get("token_url")
                .filter(|val| !val.is_null())
                .map_or_else(
                    || format!("https://sts.{universe}/v1/oauthtoken"),
                    |val| jsrt::value::string(Some(val)),
                ),
            universe,
            quota: json
                .get("quota_project_id")
                .filter(|val| jsrt::value::truthy(Some(val)))
                .map(|val| jsrt::value::string(Some(val))),
            client_id: plain("client_id"),
            client_secret: json
                .get("client_secret")
                .filter(|val| jsrt::value::truthy(Some(val)))
                .map_or_else(String::new, |val| jsrt::value::string(Some(val))),
            refresh_token: plain("refresh_token"),
        }
    }

    pub(super) async fn access_token(&self, transport: &dyn Transport) -> Result<String, Fail> {
        let request = HttpRequest {
            method: "POST".into(),
            url: self.token_url.clone(),
            headers: [
                ("user-agent".to_string(), AUTH_USER_AGENT.to_string()),
                (
                    "content-type".to_string(),
                    "application/x-www-form-urlencoded;charset=UTF-8".to_string(),
                ),
                ("accept".to_string(), "application/json".to_string()),
                (
                    "authorization".to_string(),
                    basic(&self.client_id, &self.client_secret),
                ),
            ]
            .into(),
            body: form_urlencode(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", &self.refresh_token),
            ]),
        };
        oauth_exchange(transport, request).await
    }
}

/// `JWTAccess.getRequestHeaders` with scopes: the bearer token a service account outside the
/// default universe signs for itself.
pub fn self_signed_jwt(
    email: &str,
    pem: &str,
    key_id: Option<&str>,
    iat_seconds: i64,
) -> Result<String, String> {
    let mut header = JsonMap::new();
    header.insert("alg".into(), JsonValue::String("RS256".into()));
    header.insert("typ".into(), JsonValue::String("JWT".into()));
    if let Some(kid) = key_id {
        header.insert("kid".into(), JsonValue::String(kid.into()));
    }

    let mut payload = JsonMap::new();
    payload.insert("iss".into(), JsonValue::String(email.into()));
    payload.insert("sub".into(), JsonValue::String(email.into()));
    payload.insert("scope".into(), JsonValue::String(SCOPE.into()));
    payload.insert(
        "exp".into(),
        JsonValue::Number(JsonNumber::Int(iat_seconds + 3600)),
    );
    payload.insert("iat".into(), JsonValue::Number(JsonNumber::Int(iat_seconds)));

    let input = format!(
        "{}.{}",
        encode_url(stringify(&JsonValue::Object(header)).as_bytes()),
        encode_url(stringify(&JsonValue::Object(payload)).as_bytes())
    );
    let signature = sign_rs256(pem, input.as_bytes())?;
    Ok(format!("{input}.{}", encode_url(&signature)))
}

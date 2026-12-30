use super::types::{
    ClassificationAnswer, ClassifyQuestion, ClassifyRequest, DEFAULT_PROVIDER_TIMEOUT_MS, ImageGenRequest,
    ModelCallError, ModelCallUsage, ModelEndpointSpec,
};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub type BoxModelFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const PNG_MAGIC: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
const JPEG_MAGIC: &[u8] = &[0xff, 0xd8, 0xff];
const RIFF_MAGIC: &[u8] = b"RIFF";
const WEBP_MAGIC: &[u8] = b"WEBP";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeneratedImageBytes {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderImageGenResult {
    pub images: Vec<GeneratedImageBytes>,
    pub revised_prompt: Option<String>,
    pub usage: ModelCallUsage,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderClassifyResult {
    pub answers: Vec<ClassificationAnswer>,
    pub usage: ModelCallUsage,
}

pub trait ModelToolProvider: Send + Sync {
    fn invoke_image_gen<'a>(
        &'a self,
        model: &'a ModelEndpointSpec,
        req: &'a ImageGenRequest,
    ) -> BoxModelFuture<'a, Result<ProviderImageGenResult, ModelCallError>>;

    fn invoke_classify<'a>(
        &'a self,
        model: &'a ModelEndpointSpec,
        req: &'a ClassifyRequest,
    ) -> BoxModelFuture<'a, Result<ProviderClassifyResult, ModelCallError>>;
}

#[derive(Clone, Debug)]
pub struct HttpModelToolProvider {
    pub timeout_ms: u64,
}

impl Default for HttpModelToolProvider {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_PROVIDER_TIMEOUT_MS,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireImageItem {
    mime_type: String,
    data_base64: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireImageGenResponse {
    images: Vec<WireImageItem>,
    #[serde(default)]
    revised_prompt: Option<String>,
    #[serde(default)]
    usage: Option<ModelCallUsage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireClassifyResponse {
    answers: Vec<ClassificationAnswer>,
    #[serde(default)]
    usage: Option<ModelCallUsage>,
}

fn fill_usage(usage: Option<ModelCallUsage>, model: &ModelEndpointSpec, elapsed_ms: u64) -> ModelCallUsage {
    let mut u = usage.unwrap_or(ModelCallUsage {
        input_tokens: 0,
        output_tokens: 0,
        cost_usd_micros: model.estimated_cost_usd_micros,
        latency_ms: elapsed_ms,
    });
    if u.latency_ms == 0 {
        u.latency_ms = elapsed_ms;
    }
    u
}

impl ModelToolProvider for HttpModelToolProvider {
    fn invoke_image_gen<'a>(
        &'a self,
        model: &'a ModelEndpointSpec,
        req: &'a ImageGenRequest,
    ) -> BoxModelFuture<'a, Result<ProviderImageGenResult, ModelCallError>> {
        Box::pin(async move {
            let Some(url) = model.endpoint_url.as_deref() else {
                return Err(ModelCallError::ProviderError(format!(
                    "model {} has no endpointUrl configured",
                    model.model_id
                )));
            };
            let body = json!({
                "callId": req.call_id,
                "accountId": req.account_id,
                "modelId": req.model_id,
                "prompt": req.prompt,
                "aspectRatio": req.aspect_ratio,
                "size": req.size,
            });
            let started = Instant::now();
            let raw = post_json_http(url, &body, self.timeout_ms).await?;
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let wire: WireImageGenResponse = serde_json::from_slice(&raw)
                .map_err(|e| ModelCallError::ProviderError(format!("invalid image_gen JSON: {e}")))?;

            let mut images = Vec::with_capacity(wire.images.len());
            for item in wire.images {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(item.data_base64.trim())
                    .map_err(|e| ModelCallError::BoundsViolation(format!("invalid base64 image payload: {e}")))?;
                images.push(GeneratedImageBytes {
                    mime_type: item.mime_type,
                    bytes,
                });
            }
            Ok(ProviderImageGenResult {
                images,
                revised_prompt: wire.revised_prompt,
                usage: fill_usage(wire.usage, model, elapsed_ms),
            })
        })
    }

    fn invoke_classify<'a>(
        &'a self,
        model: &'a ModelEndpointSpec,
        req: &'a ClassifyRequest,
    ) -> BoxModelFuture<'a, Result<ProviderClassifyResult, ModelCallError>> {
        Box::pin(async move {
            let Some(url) = model.endpoint_url.as_deref() else {
                return Err(ModelCallError::ProviderError(format!(
                    "model {} has no endpointUrl configured",
                    model.model_id
                )));
            };
            let body = json!({
                "callId": req.call_id,
                "accountId": req.account_id,
                "modelId": req.model_id,
                "state": req.state,
                "questions": req.questions,
            });
            let started = Instant::now();
            let raw = post_json_http(url, &body, self.timeout_ms).await?;
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let wire: WireClassifyResponse = serde_json::from_slice(&raw)
                .map_err(|e| ModelCallError::MalformedClassification(format!("invalid classify JSON: {e}")))?;
            Ok(ProviderClassifyResult {
                answers: wire.answers,
                usage: fill_usage(wire.usage, model, elapsed_ms),
            })
        })
    }
}

pub fn validate_image_output(model: &ModelEndpointSpec, images: &[GeneratedImageBytes]) -> Result<(), ModelCallError> {
    if images.is_empty() {
        return Err(ModelCallError::BoundsViolation(
            "provider returned zero images".to_owned(),
        ));
    }
    for img in images {
        let mime = img.mime_type.trim().to_ascii_lowercase();
        let allowed = model.allowed_image_mimes.iter().any(|m| m.eq_ignore_ascii_case(&mime));
        if !allowed {
            return Err(ModelCallError::BoundsViolation(format!(
                "unsupported image MIME type: {}",
                img.mime_type
            )));
        }
        if img.bytes.is_empty() || img.bytes.len() > model.max_image_bytes {
            return Err(ModelCallError::BoundsViolation(format!(
                "image byte length {} outside allowed bounds 1..={}",
                img.bytes.len(),
                model.max_image_bytes
            )));
        }
        if !detect_mime(&img.bytes).is_some_and(|detected| detected == mime) {
            return Err(ModelCallError::BoundsViolation(format!(
                "image bytes do not match declared MIME type {mime}"
            )));
        }
    }
    Ok(())
}

fn detect_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(PNG_MAGIC) {
        return Some(super::types::DEFAULT_ALLOWED_IMAGE_MIMES[0]);
    }
    if bytes.starts_with(JPEG_MAGIC) {
        return Some(super::types::DEFAULT_ALLOWED_IMAGE_MIMES[1]);
    }
    if bytes.len() >= 12 && &bytes[0..4] == RIFF_MAGIC && &bytes[8..12] == WEBP_MAGIC {
        return Some(super::types::DEFAULT_ALLOWED_IMAGE_MIMES[2]);
    }
    None
}

pub fn validate_classification_answers(
    req: &ClassifyRequest,
    answers: &[ClassificationAnswer],
) -> Result<(), ModelCallError> {
    if answers.len() != req.questions.len() {
        return Err(ModelCallError::MalformedClassification(format!(
            "expected {} answers, got {}",
            req.questions.len(),
            answers.len()
        )));
    }
    let mut by_id: BTreeMap<&str, &ClassificationAnswer> = BTreeMap::new();
    for ans in answers {
        if by_id.insert(ans.question_id.as_str(), ans).is_some() {
            return Err(ModelCallError::MalformedClassification(format!(
                "duplicate answer for question {}",
                ans.question_id
            )));
        }
    }
    for q in &req.questions {
        let Some(ans) = by_id.get(q.id.as_str()) else {
            return Err(ModelCallError::MalformedClassification(format!(
                "missing answer for question {}",
                q.id
            )));
        };
        validate_single_answer(q, ans)?;
    }
    Ok(())
}

fn validate_single_answer(q: &ClassifyQuestion, ans: &ClassificationAnswer) -> Result<(), ModelCallError> {
    let allowed: HashSet<&str> = q.allowed_labels.iter().map(String::as_str).collect();
    if !allowed.contains(ans.label.as_str()) {
        return Err(ModelCallError::MalformedClassification(format!(
            "unknown label {:?} for question {} (allowed: {:?})",
            ans.label, q.id, q.allowed_labels
        )));
    }
    if !ans.confidence.is_finite() || !(0.0..=1.0).contains(&ans.confidence) {
        return Err(ModelCallError::MalformedClassification(format!(
            "confidence {} out of range [0.0, 1.0] for question {}",
            ans.confidence, q.id
        )));
    }
    for (lbl, prob) in &ans.probabilities {
        if !allowed.contains(lbl.as_str()) || !prob.is_finite() || !(0.0..=1.0).contains(prob) {
            return Err(ModelCallError::MalformedClassification(format!(
                "invalid probability entry ({lbl:?}, {prob}) for question {}",
                q.id
            )));
        }
    }
    Ok(())
}

async fn post_json_http(url: &str, body: &Value, timeout_ms: u64) -> Result<Vec<u8>, ModelCallError> {
    let (host, port, path) = parse_http_url(url)?;
    let body_bytes = serde_json::to_vec(body).map_err(|e| ModelCallError::InvalidRequest(e.to_string()))?;

    let io_future = async {
        let mut stream = TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|e| ModelCallError::ProviderError(format!("connect {host}:{port} failed: {e}")))?;
        let request_head = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body_bytes.len()
        );
        stream
            .write_all(request_head.as_bytes())
            .await
            .map_err(|e| ModelCallError::ProviderError(format!("write headers failed: {e}")))?;
        stream
            .write_all(&body_bytes)
            .await
            .map_err(|e| ModelCallError::ProviderError(format!("write body failed: {e}")))?;
        stream
            .flush()
            .await
            .map_err(|e| ModelCallError::ProviderError(format!("flush failed: {e}")))?;

        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .await
            .map_err(|e| ModelCallError::ProviderError(format!("read response failed: {e}")))?;
        parse_http_response(&raw)
    };

    tokio::time::timeout(Duration::from_millis(timeout_ms), io_future)
        .await
        .map_err(|_| ModelCallError::ProviderTimeout(format!("provider request exceeded {timeout_ms}ms")))?
}

fn parse_http_url(url: &str) -> Result<(String, u16, String), ModelCallError> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| ModelCallError::InvalidRequest(format!("unsupported endpoint URL scheme: {url}")))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_owned()),
        None => (rest, "/".to_owned()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => {
            let parsed = p
                .parse::<u16>()
                .map_err(|_| ModelCallError::InvalidRequest(format!("invalid port in URL: {url}")))?;
            (h.to_owned(), parsed)
        }
        None => (authority.to_owned(), 80),
    };
    if host.is_empty() {
        return Err(ModelCallError::InvalidRequest(format!("empty host in URL: {url}")));
    }
    Ok((host, port, path))
}

fn parse_http_head(head: &str) -> Result<(u16, bool), ModelCallError> {
    let mut lines = head.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| ModelCallError::ProviderError("missing HTTP status line".to_owned()))?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| ModelCallError::ProviderError(format!("invalid HTTP status line: {status_line}")))?;
    let is_chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
        })
    });
    Ok((status_code, is_chunked))
}

fn parse_http_response(raw: &[u8]) -> Result<Vec<u8>, ModelCallError> {
    let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(ModelCallError::ProviderError("malformed HTTP response".to_owned()));
    };
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| ModelCallError::ProviderError("non-UTF8 HTTP response headers".to_owned()))?;
    let (status_code, is_chunked) = parse_http_head(head)?;
    let body_slice = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked(body_slice)?
    } else {
        body_slice.to_vec()
    };

    match status_code {
        200..=299 => Ok(body),
        401 | 403 => Err(ModelCallError::ProviderDenied(format!(
            "HTTP {status_code}: {}",
            String::from_utf8_lossy(&body)
        ))),
        408 | 504 => Err(ModelCallError::ProviderTimeout(format!(
            "HTTP {status_code}: {}",
            String::from_utf8_lossy(&body)
        ))),
        _ => Err(ModelCallError::ProviderError(format!(
            "HTTP {status_code}: {}",
            String::from_utf8_lossy(&body)
        ))),
    }
}

fn decode_chunked(mut input: &[u8]) -> Result<Vec<u8>, ModelCallError> {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = input.windows(2).position(|w| w == b"\r\n") else {
            return Err(ModelCallError::ProviderError("truncated chunked response".to_owned()));
        };
        let size_str = std::str::from_utf8(&input[..crlf])
            .map_err(|_| ModelCallError::ProviderError("invalid chunk size".to_owned()))?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| ModelCallError::ProviderError(format!("bad chunk hex size: {size_str}")))?;
        input = &input[crlf + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size + 2 {
            return Err(ModelCallError::ProviderError("truncated chunk body".to_owned()));
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
    Ok(out)
}

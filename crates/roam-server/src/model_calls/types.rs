use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

pub const DEFAULT_MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_PROMPT_BYTES: usize = 32 * 1024;
pub const DEFAULT_PROVIDER_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_ALLOWED_IMAGE_MIMES: &[&str] = &["image/png", "image/jpeg", "image/webp"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCapability {
    ImageGen,
    Classify,
}

impl ModelCapability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ImageGen => "image_gen",
            Self::Classify => "classify",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "image_gen" | "image-gen" | "image" => Some(Self::ImageGen),
            "classify" | "classifier" => Some(Self::Classify),
            _ => None,
        }
    }
}

impl fmt::Display for ModelCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelEndpointSpec {
    pub model_id: String,
    pub provider_id: String,
    pub display_name: String,
    pub capabilities: Vec<ModelCapability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub estimated_cost_usd_micros: u64,
    #[serde(default = "default_max_image_bytes")]
    pub max_image_bytes: usize,
    #[serde(default = "default_allowed_mimes")]
    pub allowed_image_mimes: Vec<String>,
}

fn default_true() -> bool {
    true
}

fn default_max_image_bytes() -> usize {
    DEFAULT_MAX_IMAGE_BYTES
}

fn default_allowed_mimes() -> Vec<String> {
    DEFAULT_ALLOWED_IMAGE_MIMES.iter().map(|s| (*s).to_owned()).collect()
}

impl ModelEndpointSpec {
    pub fn supports(&self, cap: ModelCapability) -> bool {
        self.capabilities.contains(&cap)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CostConsent {
    #[serde(default)]
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_by: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageGenRequest {
    pub call_id: String,
    pub account_id: String,
    pub model_id: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default)]
    pub cost_consent: CostConsent,
    #[serde(default)]
    pub explicit_retry: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassifyQuestion {
    pub id: String,
    pub instructions: String,
    pub allowed_labels: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassifyRequest {
    pub call_id: String,
    pub account_id: String,
    pub model_id: String,
    pub state: Value,
    pub questions: Vec<ClassifyQuestion>,
    #[serde(default)]
    pub cost_consent: CostConsent,
    #[serde(default)]
    pub explicit_retry: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageBlobRef {
    pub sha256: String,
    pub mime_type: String,
    pub byte_len: usize,
    pub url_path: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassificationAnswer {
    pub question_id: String,
    pub label: String,
    pub confidence: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub probabilities: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCallUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cost_usd_micros: u64,
    #[serde(default)]
    pub latency_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModelCallOutcome {
    ImageGen {
        images: Vec<ImageBlobRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revised_prompt: Option<String>,
    },
    Classify {
        answers: Vec<ClassificationAnswer>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCallStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCallRecord {
    pub call_id: String,
    pub account_id: String,
    pub model_id: String,
    pub capability: ModelCapability,
    pub status: ModelCallStatus,
    pub dispatch_count: u32,
    pub cost_consent: CostConsent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<ModelCallOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ModelCallUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelCallError {
    ModelNotFound(String),
    ModelDisabled(String),
    CapabilityMismatch {
        model_id: String,
        required: ModelCapability,
        declared: Vec<ModelCapability>,
    },
    CostConsentRequired(String),
    BoundsViolation(String),
    MalformedClassification(String),
    ProviderDenied(String),
    ProviderTimeout(String),
    ProviderError(String),
    AccountChanged {
        expected: String,
        actual: String,
    },
    CallNotFound(String),
    InvalidRequest(String),
    StorageIo(String),
}

impl ModelCallError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::ModelNotFound(_) => "model_not_found",
            Self::ModelDisabled(_) => "model_disabled",
            Self::CapabilityMismatch { .. } => "capability_mismatch",
            Self::CostConsentRequired(_) => "cost_consent_required",
            Self::BoundsViolation(_) => "bounds_violation",
            Self::MalformedClassification(_) => "malformed_classification",
            Self::ProviderDenied(_) => "provider_denied",
            Self::ProviderTimeout(_) => "provider_timeout",
            Self::ProviderError(_) => "provider_error",
            Self::AccountChanged { .. } => "account_changed",
            Self::CallNotFound(_) => "call_not_found",
            Self::InvalidRequest(_) => "invalid_request",
            Self::StorageIo(_) => "storage_io",
        }
    }

    pub const fn http_status(&self) -> u16 {
        match self {
            Self::ModelNotFound(_) | Self::CallNotFound(_) => 404,
            Self::ModelDisabled(_) | Self::AccountChanged { .. } => 409,
            Self::CapabilityMismatch { .. } | Self::BoundsViolation(_) | Self::InvalidRequest(_) => 400,
            Self::CostConsentRequired(_) => 402,
            Self::MalformedClassification(_) => 422,
            Self::ProviderDenied(_) => 403,
            Self::ProviderTimeout(_) => 504,
            Self::ProviderError(_) => 502,
            Self::StorageIo(_) => 500,
        }
    }
}

impl fmt::Display for ModelCallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModelNotFound(id) => write!(f, "model not found: {id}"),
            Self::ModelDisabled(id) => write!(f, "model is disabled: {id}"),
            Self::CapabilityMismatch {
                model_id,
                required,
                declared,
            } => write!(
                f,
                "model {model_id} does not support {required} (declared: {declared:?})"
            ),
            Self::CostConsentRequired(msg) => write!(f, "explicit cost consent required: {msg}"),
            Self::BoundsViolation(msg) => write!(f, "bounds violation: {msg}"),
            Self::MalformedClassification(msg) => write!(f, "malformed classification: {msg}"),
            Self::ProviderDenied(msg) => write!(f, "provider denied request: {msg}"),
            Self::ProviderTimeout(msg) => write!(f, "provider timed out: {msg}"),
            Self::ProviderError(msg) => write!(f, "provider error: {msg}"),
            Self::AccountChanged { expected, actual } => {
                write!(f, "account mismatch for call: expected {expected}, got {actual}")
            }
            Self::CallNotFound(id) => write!(f, "model call not found: {id}"),
            Self::InvalidRequest(msg) => write!(f, "invalid request: {msg}"),
            Self::StorageIo(msg) => write!(f, "model call storage error: {msg}"),
        }
    }
}

impl std::error::Error for ModelCallError {}

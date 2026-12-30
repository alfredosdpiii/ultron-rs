//! Core domain types for model provider kinds, vault-backed credential references,
//! account/model selection, rate limits, usage accounting, and redacted worker views.

use roam_core::{SecretId, ThingId};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Every pinned model provider API kind supported by `crates/ai`, plus custom OpenAI-compatible endpoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    AnthropicMessages,
    #[serde(rename = "openai-completions")]
    OpenAiCompletions,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
    #[serde(rename = "azure-openai-responses")]
    AzureOpenAiResponses,
    #[serde(rename = "openai-codex-responses")]
    OpenAiCodexResponses,
    GoogleGenerativeAi,
    GoogleVertex,
    MistralConversations,
    BedrockConverseStream,
    PiMessages,
    ClaudeCodeCli,
    ClaudeSubscription,
    Antigravity,
    #[serde(rename = "openai-compatible")]
    OpenAiCompatible,
}

impl ProviderKind {
    /// Returns all 14 supported provider kinds in canonical order.
    pub const fn all() -> &'static [Self] {
        &[
            Self::AnthropicMessages,
            Self::OpenAiCompletions,
            Self::OpenAiResponses,
            Self::AzureOpenAiResponses,
            Self::OpenAiCodexResponses,
            Self::GoogleGenerativeAi,
            Self::GoogleVertex,
            Self::MistralConversations,
            Self::BedrockConverseStream,
            Self::PiMessages,
            Self::ClaudeCodeCli,
            Self::ClaudeSubscription,
            Self::Antigravity,
            Self::OpenAiCompatible,
        ]
    }

    /// Canonical `crates/ai` dispatch API identifier.
    pub const fn api_id(self) -> &'static str {
        match self {
            Self::AnthropicMessages => "anthropic-messages",
            Self::OpenAiCompletions | Self::OpenAiCompatible => "openai-completions",
            Self::OpenAiResponses => "openai-responses",
            Self::AzureOpenAiResponses => "azure-openai-responses",
            Self::OpenAiCodexResponses => "openai-codex-responses",
            Self::GoogleGenerativeAi => "google-generative-ai",
            Self::GoogleVertex => "google-vertex",
            Self::MistralConversations => "mistral-conversations",
            Self::BedrockConverseStream => "bedrock-converse-stream",
            Self::PiMessages => "pi-messages",
            Self::ClaudeCodeCli => "claude-code",
            Self::ClaudeSubscription => "claude-subscription",
            Self::Antigravity => "antigravity",
        }
    }

    /// Stable slug matching serde serialization.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::AnthropicMessages => "anthropic-messages",
            Self::OpenAiCompletions => "openai-completions",
            Self::OpenAiResponses => "openai-responses",
            Self::AzureOpenAiResponses => "azure-openai-responses",
            Self::OpenAiCodexResponses => "openai-codex-responses",
            Self::GoogleGenerativeAi => "google-generative-ai",
            Self::GoogleVertex => "google-vertex",
            Self::MistralConversations => "mistral-conversations",
            Self::BedrockConverseStream => "bedrock-converse-stream",
            Self::PiMessages => "pi-messages",
            Self::ClaudeCodeCli => "claude-code-cli",
            Self::ClaudeSubscription => "claude-subscription",
            Self::Antigravity => "antigravity",
            Self::OpenAiCompatible => "openai-compatible",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::AnthropicMessages => "Anthropic Messages",
            Self::OpenAiCompletions => "OpenAI Completions",
            Self::OpenAiResponses => "OpenAI Responses",
            Self::AzureOpenAiResponses => "Azure OpenAI Responses",
            Self::OpenAiCodexResponses => "OpenAI Codex (OAuth)",
            Self::GoogleGenerativeAi => "Google Generative AI",
            Self::GoogleVertex => "Google Vertex AI",
            Self::MistralConversations => "Mistral Conversations",
            Self::BedrockConverseStream => "AWS Bedrock Converse",
            Self::PiMessages => "Pi Messages",
            Self::ClaudeCodeCli => "Claude Code CLI",
            Self::ClaudeSubscription => "Claude Subscription",
            Self::Antigravity => "Antigravity",
            Self::OpenAiCompatible => "OpenAI-Compatible Custom",
        }
    }

    pub const fn default_endpoint(self) -> &'static str {
        match self {
            Self::AnthropicMessages => "https://api.anthropic.com/v1/messages",
            Self::OpenAiCompletions => "https://api.openai.com/v1/chat/completions",
            Self::OpenAiResponses => "https://api.openai.com/v1/responses",
            Self::AzureOpenAiResponses => "https://example.openai.azure.com/openai/v1/responses",
            Self::OpenAiCodexResponses => "https://chatgpt.com/backend-api/codex/responses",
            Self::GoogleGenerativeAi => "https://generativelanguage.googleapis.com/v1beta",
            Self::GoogleVertex => "https://us-central1-aiplatform.googleapis.com/v1",
            Self::MistralConversations => "https://api.mistral.ai/v1/chat/completions",
            Self::BedrockConverseStream => "https://bedrock-runtime.us-east-1.amazonaws.com",
            Self::PiMessages => "https://api.pi.dev/v1/messages",
            Self::ClaudeCodeCli => "local://claude-code-cli",
            Self::ClaudeSubscription => "https://api.anthropic.com/v1/messages",
            Self::Antigravity => "https://antigravity.googleapis.com/v1",
            Self::OpenAiCompatible => "http://127.0.0.1:8080/v1/chat/completions",
        }
    }

    pub const fn supported_sign_in_sources(self) -> &'static [SignInSource] {
        match self {
            Self::AnthropicMessages
            | Self::OpenAiCompletions
            | Self::OpenAiResponses
            | Self::AzureOpenAiResponses
            | Self::GoogleGenerativeAi
            | Self::MistralConversations
            | Self::PiMessages
            | Self::OpenAiCompatible => &[SignInSource::ApiKey, SignInSource::EnvOrCli],
            Self::OpenAiCodexResponses | Self::ClaudeSubscription | Self::Antigravity => &[SignInSource::OAuthGrant],
            Self::GoogleVertex | Self::BedrockConverseStream => &[SignInSource::OAuthGrant, SignInSource::EnvOrCli],
            Self::ClaudeCodeCli => &[SignInSource::EnvOrCli],
        }
    }

    pub const fn login_copy(self) -> &'static str {
        match self {
            Self::AnthropicMessages => "Enter an Anthropic API key stored in the encrypted vault.",
            Self::OpenAiCompletions => "Enter an OpenAI API key for chat completions.",
            Self::OpenAiResponses => "Enter an OpenAI API key for the Responses API.",
            Self::AzureOpenAiResponses => "Enter an Azure OpenAI key and resource endpoint.",
            Self::OpenAiCodexResponses => "Sign in with your ChatGPT Codex OAuth grant.",
            Self::GoogleGenerativeAi => "Enter a Google AI Studio API key.",
            Self::GoogleVertex => "Authenticate with a Google Cloud OAuth grant or ADC environment.",
            Self::MistralConversations => "Enter a Mistral API key stored in the encrypted vault.",
            Self::BedrockConverseStream => "Use AWS credentials from environment or federated OAuth.",
            Self::PiMessages => "Enter a Pi API key stored in the encrypted vault.",
            Self::ClaudeCodeCli => "Uses the local Claude Code CLI session on this machine.",
            Self::ClaudeSubscription => "Sign in with your Claude subscription OAuth grant.",
            Self::Antigravity => "Sign in with your Antigravity OAuth grant.",
            Self::OpenAiCompatible => "Configure a custom OpenAI-compatible endpoint URL and optional API key.",
        }
    }

    pub fn descriptor(self) -> ProviderKindDescriptor {
        ProviderKindDescriptor {
            kind: self,
            api_id: self.api_id().to_owned(),
            label: self.label().to_owned(),
            default_endpoint: self.default_endpoint().to_owned(),
            supported_sign_in_sources: self.supported_sign_in_sources().to_vec(),
            login_copy: self.login_copy().to_owned(),
            supports_custom_endpoint: matches!(
                self,
                Self::OpenAiCompatible
                    | Self::OpenAiCompletions
                    | Self::OpenAiResponses
                    | Self::AzureOpenAiResponses
                    | Self::AnthropicMessages
                    | Self::PiMessages
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderKindDescriptor {
    pub kind: ProviderKind,
    pub api_id: String,
    pub label: String,
    pub default_endpoint: String,
    pub supported_sign_in_sources: Vec<SignInSource>,
    pub login_copy: String,
    pub supports_custom_endpoint: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignInSource {
    ApiKey,
    OAuthGrant,
    EnvOrCli,
}

/// Opaque credential reference stored on an account. Never contains raw API keys or tokens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CredentialRef {
    VaultSecret {
        secret_id: SecretId,
        thing_id: ThingId,
    },
    OAuthGrant {
        grant_id: String,
        secret_id: SecretId,
        thing_id: ThingId,
        expires_at_ms: Option<u64>,
    },
    EnvOrCli {
        env_var: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccountStatus {
    Active,
    Expired,
    Revoked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    pub streaming: bool,
    pub tool_use: bool,
    pub vision: bool,
    pub reasoning: bool,
    pub thinking_levels: Vec<String>,
}

impl Default for ModelCapabilities {
    fn default() -> Self {
        Self {
            streaming: true,
            tool_use: true,
            vision: false,
            reasoning: false,
            thinking_levels: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequiredCapabilities {
    pub streaming: bool,
    pub tool_use: bool,
    pub vision: bool,
    pub reasoning: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCostInfo {
    pub input_per_million_usd: f64,
    pub output_per_million_usd: f64,
    pub cache_read_per_million_usd: f64,
    pub cache_write_per_million_usd: f64,
    pub currency: String,
}

impl Default for ModelCostInfo {
    fn default() -> Self {
        Self {
            input_per_million_usd: 0.0,
            output_per_million_usd: 0.0,
            cache_read_per_million_usd: 0.0,
            cache_write_per_million_usd: 0.0,
            currency: "USD".to_owned(),
        }
    }
}

impl ModelCostInfo {
    pub fn estimate_usd(&self, prompt_tokens: u64, completion_tokens: u64) -> f64 {
        let in_cost = (prompt_tokens as f64 / 1_000_000.0) * self.input_per_million_usd;
        let out_cost = (completion_tokens as f64 / 1_000_000.0) * self.output_per_million_usd;
        in_cost + out_cost
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModelSource {
    Builtin,
    ModelsJson,
    Custom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogEntry {
    pub id: String,
    pub provider_kind: ProviderKind,
    pub display_name: String,
    pub context_window: u32,
    pub max_output_tokens: u32,
    pub cost: ModelCostInfo,
    pub capabilities: ModelCapabilities,
    pub endpoint_override: Option<String>,
    pub source: ModelSource,
}

impl ModelCatalogEntry {
    pub fn check_capabilities(&self, req: RequiredCapabilities) -> Result<(), ProviderError> {
        let missing = if req.streaming && !self.capabilities.streaming {
            Some("streaming")
        } else if req.tool_use && !self.capabilities.tool_use {
            Some("tool_use")
        } else if req.vision && !self.capabilities.vision {
            Some("vision")
        } else if req.reasoning && !self.capabilities.reasoning {
            Some("reasoning")
        } else {
            None
        };
        if let Some(capability) = missing {
            return Err(ProviderError::MissingCapability {
                model_id: self.id.clone(),
                capability,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitState {
    pub requests_remaining: Option<u32>,
    pub tokens_remaining: Option<u64>,
    pub reset_at_ms: Option<u64>,
    pub limited_until_ms: Option<u64>,
    pub last_error: Option<String>,
}

impl RateLimitState {
    pub fn is_limited(&self, now_ms: u64) -> bool {
        self.limited_until_ms.is_some_and(|until| now_ms < until)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccounting {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub estimated_cost_usd: f64,
    pub turn_count: u64,
}

/// Redacted public and worker view of a provider account. Never includes raw keys or tokens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAccountView {
    pub account_id: String,
    pub person_id: String,
    pub provider_kind: ProviderKind,
    pub label: String,
    pub sign_in_source: SignInSource,
    pub credential_ref: CredentialRef,
    pub credential_epoch: u64,
    pub status: AccountStatus,
    pub endpoint_url: String,
    pub rate_limit: RateLimitState,
    pub usage: UsageAccounting,
    pub updated_at_ms: u64,
}

impl ProviderAccountView {
    pub fn check_usable(&self, expected_epoch: u64, now_ms: u64) -> Result<(), ProviderError> {
        if self.status == AccountStatus::Revoked {
            return Err(ProviderError::AccountRevoked {
                account_id: self.account_id.clone(),
            });
        }
        if self.credential_epoch != expected_epoch {
            return Err(ProviderError::StaleCredentialEpoch {
                account_id: self.account_id.clone(),
                expected: self.credential_epoch,
                actual: expected_epoch,
            });
        }
        self.check_freshness_and_limits(now_ms)
    }

    fn check_freshness_and_limits(&self, now_ms: u64) -> Result<(), ProviderError> {
        let oauth_exp = match self.credential_ref {
            CredentialRef::OAuthGrant { expires_at_ms, .. } => expires_at_ms,
            _ => None,
        };
        if self.status == AccountStatus::Expired || oauth_exp.is_some_and(|exp| now_ms >= exp) {
            return Err(ProviderError::CredentialExpired {
                account_id: self.account_id.clone(),
                expires_at_ms: oauth_exp.unwrap_or(now_ms),
            });
        }
        if self.rate_limit.is_limited(now_ms) {
            let retry_after_ms = self
                .rate_limit
                .limited_until_ms
                .unwrap_or(now_ms)
                .saturating_sub(now_ms);
            return Err(ProviderError::RateLimited {
                account_id: self.account_id.clone(),
                retry_after_ms,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectedModel {
    pub person_id: String,
    pub account_id: String,
    pub model_id: String,
    pub credential_epoch: u64,
    pub selected_at_ms: u64,
}

/// Resolved provider target for a single turn. Excludes raw secret material from serialization.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTurnProvider {
    pub person_id: String,
    pub account_id: String,
    pub provider_kind: ProviderKind,
    pub api_id: String,
    pub model_id: String,
    pub endpoint_url: String,
    pub credential_epoch: u64,
    pub capabilities: ModelCapabilities,
    pub cost: ModelCostInfo,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSnapshot {
    pub person_id: String,
    pub accounts: Vec<ProviderAccountView>,
    pub selected: Option<SelectedModel>,
    pub models_json_generation: u64,
    pub models_json_etag: String,
    pub total_usage: UsageAccounting,
}

/// Strictly redacted projection for workers (`InvNoRawSecretInView`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerProviderView {
    pub person_id: String,
    pub selected: Option<SelectedModel>,
    pub accounts: Vec<ProviderAccountView>,
    pub plaintext_exposed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderError {
    AccountNotFound(String),
    ModelNotFound(String),
    AccountRevoked {
        account_id: String,
    },
    StaleCredentialEpoch {
        account_id: String,
        expected: u64,
        actual: u64,
    },
    CredentialExpired {
        account_id: String,
        expires_at_ms: u64,
    },
    MissingCapability {
        model_id: String,
        capability: &'static str,
    },
    RateLimited {
        account_id: String,
        retry_after_ms: u64,
    },
    UnsupportedSignInSource {
        kind: ProviderKind,
        source: SignInSource,
    },
    InvalidEndpoint(String),
    InvalidInput(String),
    NoSelection,
    Vault(String),
    ModelsJson(String),
    RefreshFailed(String),
    Unauthorized(String),
}

impl ProviderError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::AccountNotFound(_) => "provider_account_not_found",
            Self::ModelNotFound(_) => "provider_model_not_found",
            Self::AccountRevoked { .. } => "provider_account_revoked",
            Self::StaleCredentialEpoch { .. } => "provider_stale_credential_epoch",
            Self::CredentialExpired { .. } => "provider_credential_expired",
            Self::MissingCapability { .. } => "provider_missing_capability",
            Self::RateLimited { .. } => "provider_rate_limited",
            Self::UnsupportedSignInSource { .. } => "provider_unsupported_sign_in_source",
            Self::InvalidEndpoint(_) => "provider_invalid_endpoint",
            Self::InvalidInput(_) => "provider_invalid_input",
            Self::NoSelection => "provider_no_selection",
            Self::Vault(_) => "provider_vault_error",
            Self::ModelsJson(_) => "provider_models_json_error",
            Self::RefreshFailed(_) => "provider_refresh_failed",
            Self::Unauthorized(_) => "provider_unauthorized",
        }
    }

    pub const fn http_status(&self) -> u16 {
        match self {
            Self::AccountNotFound(_) | Self::ModelNotFound(_) => 404,
            Self::AccountRevoked { .. } | Self::Unauthorized(_) => 403,
            Self::StaleCredentialEpoch { .. } | Self::CredentialExpired { .. } | Self::NoSelection => 409,
            Self::RateLimited { .. } => 429,
            Self::MissingCapability { .. }
            | Self::UnsupportedSignInSource { .. }
            | Self::InvalidEndpoint(_)
            | Self::InvalidInput(_) => 400,
            Self::Vault(_) | Self::ModelsJson(_) | Self::RefreshFailed(_) => 500,
        }
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccountNotFound(id) => write!(f, "provider account '{id}' not found"),
            Self::ModelNotFound(id) => write!(f, "model '{id}' not found in catalog"),
            Self::AccountRevoked { account_id } => {
                write!(
                    f,
                    "provider account '{account_id}' was revoked; select an active account or sign in again"
                )
            }
            Self::StaleCredentialEpoch {
                account_id,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "stale credential epoch for '{account_id}' (expected {expected}, got {actual})"
                )
            }
            Self::CredentialExpired {
                account_id,
                expires_at_ms,
            } => {
                write!(
                    f,
                    "OAuth credential for '{account_id}' expired at {expires_at_ms}; refresh required"
                )
            }
            Self::MissingCapability { model_id, capability } => {
                write!(
                    f,
                    "model '{model_id}' does not support required capability '{capability}'"
                )
            }
            Self::RateLimited {
                account_id,
                retry_after_ms,
            } => {
                write!(
                    f,
                    "provider account '{account_id}' is rate limited; retry after {retry_after_ms} ms"
                )
            }
            Self::UnsupportedSignInSource { kind, source } => {
                write!(
                    f,
                    "provider '{}' does not support sign-in source '{source:?}'",
                    kind.slug()
                )
            }
            Self::InvalidEndpoint(msg) => write!(f, "invalid provider endpoint: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid provider input: {msg}"),
            Self::NoSelection => write!(f, "no model provider account is selected"),
            Self::Vault(msg) => write!(f, "vault error: {msg}"),
            Self::ModelsJson(msg) => write!(f, "models.json error: {msg}"),
            Self::RefreshFailed(msg) => write!(f, "OAuth token refresh failed: {msg}"),
            Self::Unauthorized(msg) => write!(f, "unauthorized: {msg}"),
        }
    }
}

impl std::error::Error for ProviderError {}

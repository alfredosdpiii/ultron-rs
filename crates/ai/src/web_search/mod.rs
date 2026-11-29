//! Native provider web search and fetch with DuckDuckGo / HTTP fallback.
//!
//! Routes each `web_search` / `web_fetch` call through the active provider's native backend when
//! available (Claude Code CLI, OpenAI Codex Responses, Antigravity ACP, Anthropic Messages,
//! OpenAI Responses, xAI Responses, Google Gemini grounding, ZAI MCP) and falls back cleanly to
//! DuckDuckGo HTML search / built-in HTTP text fetch otherwise.

mod cli_providers;
mod fallback;
mod http_providers;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const DEFAULT_MAX_RESULTS: usize = 8;

/// Static capability metadata for a provider's native search/fetch support.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCapability {
    pub provider: &'static str,
    pub name: &'static str,
    pub native_search: bool,
    pub native_fetch: bool,
    pub backend_label: &'static str,
}

const CAPABILITIES: &[ProviderCapability] = &[
    ProviderCapability {
        provider: "claude-subscription",
        name: "Claude Code (subscription)",
        native_search: true,
        native_fetch: true,
        backend_label: "claude-code",
    },
    ProviderCapability {
        provider: "claude-code",
        name: "Claude Code CLI",
        native_search: true,
        native_fetch: true,
        backend_label: "claude-code",
    },
    ProviderCapability {
        provider: "openai-codex",
        name: "OpenAI Codex (ChatGPT)",
        native_search: true,
        native_fetch: false,
        backend_label: "openai-codex",
    },
    ProviderCapability {
        provider: "antigravity",
        name: "Antigravity (agy)",
        native_search: true,
        native_fetch: false,
        backend_label: "antigravity",
    },
    ProviderCapability {
        provider: "anthropic",
        name: "Anthropic API",
        native_search: true,
        native_fetch: false,
        backend_label: "anthropic",
    },
    ProviderCapability {
        provider: "openai",
        name: "OpenAI API",
        native_search: true,
        native_fetch: false,
        backend_label: "openai",
    },
    ProviderCapability {
        provider: "xai",
        name: "xAI (Grok)",
        native_search: true,
        native_fetch: false,
        backend_label: "xai",
    },
    ProviderCapability {
        provider: "google",
        name: "Google Gemini",
        native_search: true,
        native_fetch: false,
        backend_label: "google",
    },
    ProviderCapability {
        provider: "zai",
        name: "ZAI (GLM)",
        native_search: true,
        native_fetch: false,
        backend_label: "zai-mcp",
    },
];

/// Every provider with native search/fetch support.
pub fn provider_capabilities() -> &'static [ProviderCapability] {
    CAPABILITIES
}

/// Capability entry for `provider`, if it has native support.
pub fn capability_for(provider: &str) -> Option<&'static ProviderCapability> {
    let lower = provider.trim().to_ascii_lowercase();
    CAPABILITIES.iter().find(|cap| cap.provider == lower)
}

/// Active provider context passed into [`search`] and [`fetch`].
#[derive(Clone, Debug)]
pub struct SearchTarget {
    pub provider: String,
    pub model: String,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
}

/// Routing mode for search and fetch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    #[default]
    Auto,
    Native,
    Ddg,
}

impl SearchMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "native" => Some(Self::Native),
            "ddg" | "fallback" => Some(Self::Ddg),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Native => "native",
            Self::Ddg => "ddg",
        }
    }
}

/// Options for one [`search`] call.
#[derive(Clone, Debug)]
pub struct SearchOptions {
    pub max_results: usize,
    pub mode: SearchMode,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            max_results: DEFAULT_MAX_RESULTS,
            mode: SearchMode::Auto,
        }
    }
}

/// Output of [`search`].
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub text: String,
    pub backend: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_error: Option<String>,
}

/// Output of [`fetch`].
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchResponse {
    pub text: String,
    pub backend: String,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_error: Option<String>,
}

async fn ddg_result(
    query: &str,
    max_results: usize,
    native_error: Option<(String, String)>,
) -> Result<SearchResponse, String> {
    let text = fallback::ddg_search(query, max_results).await?;
    let (text, err) = match native_error {
        Some((label, err)) => (
            format!("> Native search ({label}) failed ({err}); fell back to DuckDuckGo.\n\n{text}"),
            Some(err),
        ),
        None => (text, None),
    };
    Ok(SearchResponse {
        text,
        backend: "ddg".into(),
        native_error: err,
    })
}

/// Executes a web search using the active provider's native backend (when enabled and available),
/// falling back to DuckDuckGo HTML search in [`SearchMode::Auto`].
pub async fn search(query: &str, target: &SearchTarget, options: &SearchOptions) -> Result<SearchResponse, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("web.search query must be a non-empty string".into());
    }
    let max_results = options.max_results.clamp(1, 20);
    if options.mode == SearchMode::Ddg {
        return ddg_result(query, max_results, None).await;
    }

    let provider = target.provider.trim().to_ascii_lowercase();
    let Some(cap) = capability_for(&provider).filter(|c| c.native_search) else {
        if options.mode == SearchMode::Native {
            return Err(format!(
                "Provider '{}' has no native web search backend",
                target.provider
            ));
        }
        return ddg_result(query, max_results, None).await;
    };

    match dispatch_native_search(&provider, query, target, max_results).await {
        Ok(text) => Ok(SearchResponse {
            text,
            backend: cap.backend_label.into(),
            native_error: None,
        }),
        Err(err) if options.mode == SearchMode::Native => Err(err),
        Err(err) => ddg_result(query, max_results, Some((cap.backend_label.into(), err))).await,
    }
}

async fn dispatch_native_search(
    provider: &str,
    query: &str,
    target: &SearchTarget,
    max_results: usize,
) -> Result<String, String> {
    match provider {
        "claude-subscription" | "claude-code" => {
            cli_providers::claude_cli_search(provider, query, target, max_results).await
        }
        "antigravity" => cli_providers::antigravity_search(query, target, max_results).await,
        "openai-codex" => http_providers::codex_search(query, target, max_results).await,
        "anthropic" => http_providers::anthropic_search(query, target, max_results).await,
        "openai" => http_providers::openai_responses_search(query, target, max_results).await,
        "xai" => http_providers::xai_search(query, target, max_results).await,
        "google" => http_providers::google_search(query, target, max_results).await,
        "zai" => http_providers::zai_search(query, target, max_results).await,
        other => Err(format!("Unsupported native search provider '{other}'")),
    }
}

async fn http_fetch_result(url: &str, native_error: Option<(String, String)>) -> Result<FetchResponse, String> {
    let (text, truncated) = fallback::http_fetch(url).await?;
    let (text, err) = match native_error {
        Some((label, err)) => (
            format!("> Native fetch ({label}) failed ({err}); fell back to HTTP.\n\n{text}"),
            Some(err),
        ),
        None => (text, None),
    };
    Ok(FetchResponse {
        text,
        backend: "http".into(),
        truncated,
        native_error: err,
    })
}

/// Fetches a URL using the active provider's native fetch backend (Claude Code `WebFetch`) when
/// available, or the built-in HTTP text/HTML fetcher otherwise.
pub async fn fetch(url: &str, target: &SearchTarget, mode: SearchMode) -> Result<FetchResponse, String> {
    let url = url.trim();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err("web.fetch url must start with http:// or https://".into());
    }
    if mode == SearchMode::Ddg {
        return http_fetch_result(url, None).await;
    }

    let provider = target.provider.trim().to_ascii_lowercase();
    let Some(cap) = capability_for(&provider).filter(|c| c.native_fetch) else {
        if mode == SearchMode::Native {
            return Err(format!(
                "Provider '{}' has no native web fetch backend",
                target.provider
            ));
        }
        return http_fetch_result(url, None).await;
    };

    match cli_providers::claude_cli_fetch(&provider, url, target).await {
        Ok(text) => Ok(FetchResponse {
            text,
            backend: cap.backend_label.into(),
            truncated: false,
            native_error: None,
        }),
        Err(err) if mode == SearchMode::Native => Err(err),
        Err(err) => http_fetch_result(url, Some((cap.backend_label.into(), err))).await,
    }
}

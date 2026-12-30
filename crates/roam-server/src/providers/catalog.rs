//! Built-in model catalog adapting every pinned `crates/ai` provider kind, plus `models.json`
//! merging, fast search/filtering, and 1000-entry picker fixture generation.

use super::types::{ModelCapabilities, ModelCatalogEntry, ModelCostInfo, ModelSource, ProviderKind};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogQuery {
    pub q: Option<String>,
    pub provider_kind: Option<ProviderKind>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub seed_count: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPage {
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub entries: Vec<ModelCatalogEntry>,
}

fn entry(
    id: &str,
    provider_kind: ProviderKind,
    display_name: &str,
    context_window: u32,
    max_output_tokens: u32,
    cost: (f64, f64),
    caps: (bool, bool, bool, bool),
) -> ModelCatalogEntry {
    ModelCatalogEntry {
        id: id.to_owned(),
        provider_kind,
        display_name: display_name.to_owned(),
        context_window,
        max_output_tokens,
        cost: ModelCostInfo {
            input_per_million_usd: cost.0,
            output_per_million_usd: cost.1,
            cache_read_per_million_usd: cost.0 * 0.1,
            cache_write_per_million_usd: cost.0 * 1.25,
            currency: "USD".to_owned(),
        },
        capabilities: ModelCapabilities {
            streaming: caps.0,
            tool_use: caps.1,
            vision: caps.2,
            reasoning: caps.3,
            thinking_levels: if caps.3 {
                vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()]
            } else {
                Vec::new()
            },
        },
        endpoint_override: None,
        source: ModelSource::Builtin,
    }
}

/// Default built-in catalog covering all 14 pinned `ProviderKind`s.
pub fn builtin_catalog_entries() -> Vec<ModelCatalogEntry> {
    vec![
        entry(
            "claude-sonnet-4-5",
            ProviderKind::AnthropicMessages,
            "Claude Sonnet 4.5",
            200_000,
            16_384,
            (3.0, 15.0),
            (true, true, true, true),
        ),
        entry(
            "claude-opus-4-1",
            ProviderKind::AnthropicMessages,
            "Claude Opus 4.1",
            200_000,
            16_384,
            (15.0, 75.0),
            (true, true, true, true),
        ),
        entry(
            "gpt-4o",
            ProviderKind::OpenAiCompletions,
            "GPT-4o",
            128_000,
            16_384,
            (2.5, 10.0),
            (true, true, true, false),
        ),
        entry(
            "gpt-5",
            ProviderKind::OpenAiResponses,
            "GPT-5",
            400_000,
            32_768,
            (1.25, 10.0),
            (true, true, true, true),
        ),
        entry(
            "azure-gpt-5",
            ProviderKind::AzureOpenAiResponses,
            "Azure GPT-5",
            256_000,
            16_384,
            (1.5, 12.0),
            (true, true, true, true),
        ),
        entry(
            "gpt-5-codex",
            ProviderKind::OpenAiCodexResponses,
            "GPT-5 Codex",
            256_000,
            32_768,
            (0.0, 0.0),
            (true, true, false, true),
        ),
        entry(
            "gemini-2.5-pro",
            ProviderKind::GoogleGenerativeAi,
            "Gemini 2.5 Pro",
            1_000_000,
            65_536,
            (1.25, 10.0),
            (true, true, true, true),
        ),
        entry(
            "vertex-gemini-2.5-pro",
            ProviderKind::GoogleVertex,
            "Vertex Gemini 2.5 Pro",
            1_000_000,
            65_536,
            (1.25, 10.0),
            (true, true, true, true),
        ),
        entry(
            "mistral-large-latest",
            ProviderKind::MistralConversations,
            "Mistral Large",
            128_000,
            16_384,
            (2.0, 6.0),
            (true, true, false, false),
        ),
        entry(
            "bedrock-claude-sonnet",
            ProviderKind::BedrockConverseStream,
            "Bedrock Claude Sonnet",
            200_000,
            16_384,
            (3.0, 15.0),
            (true, true, true, true),
        ),
        entry(
            "pi-fast-1",
            ProviderKind::PiMessages,
            "Pi Fast 1",
            128_000,
            8_192,
            (0.5, 2.0),
            (true, true, false, false),
        ),
        entry(
            "claude-code-default",
            ProviderKind::ClaudeCodeCli,
            "Claude Code CLI",
            200_000,
            16_384,
            (0.0, 0.0),
            (true, true, true, true),
        ),
        entry(
            "claude-sub-sonnet",
            ProviderKind::ClaudeSubscription,
            "Claude Subscription Sonnet",
            200_000,
            16_384,
            (0.0, 0.0),
            (true, true, true, true),
        ),
        entry(
            "antigravity-neon",
            ProviderKind::Antigravity,
            "Antigravity Neon",
            1_000_000,
            65_536,
            (0.0, 0.0),
            (true, true, true, true),
        ),
        entry(
            "fixture-model-a",
            ProviderKind::OpenAiCompatible,
            "Local Streaming Fixture A",
            128_000,
            8_192,
            (0.0, 0.0),
            (true, true, false, false),
        ),
        entry(
            "fixture-model-b",
            ProviderKind::OpenAiCompatible,
            "Local Streaming Fixture B",
            128_000,
            8_192,
            (0.0, 0.0),
            (true, true, true, true),
        ),
        entry(
            "fixture-text-only",
            ProviderKind::OpenAiCompatible,
            "Local Text-Only Fixture",
            32_000,
            4_096,
            (0.0, 0.0),
            (true, false, false, false),
        ),
    ]
}

fn synthetic_entry(idx: usize, kind: ProviderKind) -> ModelCatalogEntry {
    let in_cost = ((idx % 20) as f64) * 0.25;
    let ctx = 32_000 + u32::try_from((idx % 16) * 16_000).unwrap_or(0);
    let max_out = 4_096 + u32::try_from((idx % 4) * 4_096).unwrap_or(0);
    let mut item = entry(
        &format!("bench-{}-{idx:04}", kind.slug()),
        kind,
        &format!("{} Benchmark Model #{idx:04}", kind.label()),
        ctx,
        max_out,
        (in_cost, in_cost * 3.0),
        (true, idx % 5 != 0, idx % 3 == 0, idx % 4 == 0),
    );
    item.source = ModelSource::Custom;
    item
}

/// Generates `count` deterministic catalog entries for 1000-entry picker benchmarking and stress tests.
pub fn generate_synthetic_catalog_entries(count: usize) -> Vec<ModelCatalogEntry> {
    let kinds = ProviderKind::all();
    (0..count)
        .map(|idx| synthetic_entry(idx, kinds[idx % kinds.len()]))
        .collect()
}

/// Filters and paginates a catalog list cleanly in O(N).
pub fn filter_catalog(entries: &[ModelCatalogEntry], query: &CatalogQuery) -> CatalogPage {
    let needle = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let mut matched: Vec<ModelCatalogEntry> = entries
        .iter()
        .filter(|m| matches_query(m, query.provider_kind, needle.as_deref()))
        .cloned()
        .collect();

    let total = matched.len();
    let offset = query.offset.unwrap_or(0).min(total);
    let limit = query.limit.unwrap_or(total.saturating_sub(offset)).min(2_000);
    let end = offset.saturating_add(limit).min(total);
    CatalogPage {
        total,
        offset,
        limit,
        entries: matched.drain(offset..end).collect(),
    }
}

fn matches_query(entry: &ModelCatalogEntry, kind: Option<ProviderKind>, needle: Option<&str>) -> bool {
    if let Some(k) = kind
        && entry.provider_kind != k
    {
        return false;
    }
    let Some(q) = needle else {
        return true;
    };
    entry.id.to_ascii_lowercase().contains(q)
        || entry.display_name.to_ascii_lowercase().contains(q)
        || entry.provider_kind.slug().contains(q)
}

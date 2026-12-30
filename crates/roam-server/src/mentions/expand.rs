//! Worker-side resolve-at-send mention expansion with live authority re-verification.

use super::registry::{MentionRegistry, TargetStatus};
use super::token::{
    MentionKind, MentionRef, escape_xml_attr, escape_xml_text, extract_mention_tokens, truncate_utf8_bytes,
};
use crate::machine::file_stream::{FileStreamError, FileStreamScope, read_preview};
use crate::transfers::TransferService;
use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_MENTIONS: usize = 20;
pub const DEFAULT_MAX_TOTAL_BYTES: usize = 65_536;
pub const DEFAULT_MAX_PER_MENTION_BYTES: usize = 8_192;
pub const DEFAULT_MAX_TOTAL_TOKENS: usize = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpandLimits {
    pub max_mentions: usize,
    pub max_total_bytes: usize,
    pub max_per_mention_bytes: usize,
    pub max_total_tokens: usize,
}

impl Default for ExpandLimits {
    fn default() -> Self {
        Self {
            max_mentions: DEFAULT_MAX_MENTIONS,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            max_per_mention_bytes: DEFAULT_MAX_PER_MENTION_BYTES,
            max_total_tokens: DEFAULT_MAX_TOTAL_TOKENS,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SendMentionContext {
    pub file_scope: Option<FileStreamScope>,
    pub limits: ExpandLimits,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MentionResolution {
    Expanded {
        index: usize,
        mention: MentionRef,
        content: String,
        truncated: bool,
        bytes_used: usize,
    },
    Refused {
        index: usize,
        mention: MentionRef,
        code: String,
        reason: String,
    },
    OverLimit {
        index: usize,
        mention: MentionRef,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTraceEntry {
    pub index: usize,
    pub kind: MentionKind,
    pub target_id: String,
    pub display_label: String,
    pub status: String,
    pub code: Option<String>,
    pub reason: Option<String>,
    pub bytes_used: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpandOutcome {
    pub prompt_text: String,
    pub rendered_xml: String,
    pub resolutions: Vec<MentionResolution>,
    pub refusals: Vec<ResolvedTraceEntry>,
    pub trace: Vec<ResolvedTraceEntry>,
    pub total_bytes: usize,
    pub total_tokens: usize,
    pub refused_count: usize,
}

/// Resolves every mention token in `draft` (plus any explicit `extra_mentions`) strictly at
/// send time against live `MentionRegistry` and `TransferService` permissions.
pub fn resolve_mentions_at_send(
    registry: &MentionRegistry,
    transfers: &TransferService,
    draft: &str,
    extra_mentions: &[MentionRef],
    ctx: &SendMentionContext,
) -> ExpandOutcome {
    let (prompt_text, mut mentions) = extract_mention_tokens(draft);
    for extra in extra_mentions {
        mentions.push(extra.clone());
    }

    let mut resolutions = Vec::with_capacity(mentions.len());
    let mut refusals = Vec::new();
    let mut trace = Vec::with_capacity(mentions.len());
    let mut xml_blocks = Vec::with_capacity(mentions.len());
    let mut total_bytes = 0usize;
    let mut total_tokens = 0usize;
    let mut refused_count = 0usize;

    for (pos, mention) in mentions.into_iter().enumerate() {
        let index = pos + 1;

        if index > ctx.limits.max_mentions {
            let reason = format!(
                "mention limit exceeded (max {} mentions per send)",
                ctx.limits.max_mentions
            );
            xml_blocks.push(render_over_limit_xml(index, &mention, &reason));
            trace.push(ResolvedTraceEntry {
                index,
                kind: mention.kind.clone(),
                target_id: mention.target_id.clone(),
                display_label: mention.display_label.clone(),
                status: "over_limit".to_owned(),
                code: Some("mention_count_limit".to_owned()),
                reason: Some(reason.clone()),
                bytes_used: 0,
            });
            resolutions.push(MentionResolution::OverLimit { index, mention, reason });
            continue;
        }

        if total_bytes >= ctx.limits.max_total_bytes || total_tokens >= ctx.limits.max_total_tokens {
            let reason = "context expansion budget exhausted".to_owned();
            xml_blocks.push(render_over_limit_xml(index, &mention, &reason));
            trace.push(ResolvedTraceEntry {
                index,
                kind: mention.kind.clone(),
                target_id: mention.target_id.clone(),
                display_label: mention.display_label.clone(),
                status: "over_limit".to_owned(),
                code: Some("context_budget_exhausted".to_owned()),
                reason: Some(reason.clone()),
                bytes_used: 0,
            });
            resolutions.push(MentionResolution::OverLimit { index, mention, reason });
            continue;
        }

        match resolve_single_live(registry, transfers, &mention, ctx.file_scope.as_ref()) {
            Ok(raw_body) => {
                let remaining_bytes = ctx.limits.max_total_bytes.saturating_sub(total_bytes);
                let remaining_tokens = ctx.limits.max_total_tokens.saturating_sub(total_tokens);
                let token_byte_cap = remaining_tokens.saturating_mul(4);
                let per_cap = ctx
                    .limits
                    .max_per_mention_bytes
                    .min(remaining_bytes)
                    .min(token_byte_cap);
                let (sliced, truncated) = truncate_utf8_bytes(&raw_body, per_cap);
                let content = sliced.to_owned();
                let bytes_used = content.len();
                let tokens_used = estimate_tokens(&content);
                total_bytes = total_bytes.saturating_add(bytes_used);
                total_tokens = total_tokens.saturating_add(tokens_used);

                xml_blocks.push(render_expanded_xml(index, &mention, &content, truncated));
                trace.push(ResolvedTraceEntry {
                    index,
                    kind: mention.kind.clone(),
                    target_id: mention.target_id.clone(),
                    display_label: mention.display_label.clone(),
                    status: "expanded".to_owned(),
                    code: None,
                    reason: None,
                    bytes_used,
                });
                resolutions.push(MentionResolution::Expanded {
                    index,
                    mention,
                    content,
                    truncated,
                    bytes_used,
                });
            }
            Err((code, reason)) => {
                refused_count = refused_count.saturating_add(1);
                xml_blocks.push(render_refused_xml(index, &mention, &code, &reason));
                let entry = ResolvedTraceEntry {
                    index,
                    kind: mention.kind.clone(),
                    target_id: mention.target_id.clone(),
                    display_label: mention.display_label.clone(),
                    status: "refused".to_owned(),
                    code: Some(code.clone()),
                    reason: Some(reason.clone()),
                    bytes_used: 0,
                };
                refusals.push(entry.clone());
                trace.push(entry);
                resolutions.push(MentionResolution::Refused {
                    index,
                    mention,
                    code,
                    reason,
                });
            }
        }
    }

    let rendered_xml = xml_blocks.join("\n");
    ExpandOutcome {
        prompt_text,
        rendered_xml,
        resolutions,
        refusals,
        trace,
        total_bytes,
        total_tokens,
        refused_count,
    }
}

fn resolve_single_live(
    registry: &MentionRegistry,
    transfers: &TransferService,
    mention: &MentionRef,
    file_scope: Option<&FileStreamScope>,
) -> Result<String, (String, String)> {
    if mention.kind == MentionKind::Path {
        let Some(scope) = file_scope else {
            return Err((
                "access_revoked".to_owned(),
                format!("No active machine file scope to read '{}'.", mention.target_id),
            ));
        };
        let fs_ctx = transfers.context(scope);
        return match read_preview(&fs_ctx, &mention.target_id, 0, Some(DEFAULT_MAX_PER_MENTION_BYTES)) {
            Ok(preview) => {
                let text = preview
                    .text
                    .unwrap_or_else(|| format!("[binary {} ({} bytes)]", preview.mime, preview.total_bytes));
                Ok(text)
            }
            Err(FileStreamError::Forbidden { message }) => Err((
                "access_revoked".to_owned(),
                format!("Access to '{}' was revoked or denied: {message}", mention.target_id),
            )),
            Err(FileStreamError::ProtectedPath { .. }) => Err((
                "protected_path".to_owned(),
                format!("Path '{}' is protected and cannot be expanded.", mention.target_id),
            )),
            Err(FileStreamError::NotFound { .. }) => Err((
                "not_found".to_owned(),
                format!("File '{}' was moved or deleted before send.", mention.target_id),
            )),
            Err(err) => Err((
                "unavailable".to_owned(),
                format!("Could not read '{}' at send time: {err}", mention.target_id),
            )),
        };
    }

    let Some(record) = registry.get_record(&mention.kind, &mention.target_id) else {
        return Err((
            "not_found".to_owned(),
            format!(
                "Target '{}' ({}) no longer exists and was not expanded.",
                mention.display_label, mention.target_id
            ),
        ));
    };

    match record.status {
        TargetStatus::Active => Ok(record.expansion_body),
        TargetStatus::Revoked => Err((
            "access_revoked".to_owned(),
            record.revocation_reason.unwrap_or_else(|| {
                format!(
                    "Access to '{}' ({}) was revoked before send.",
                    mention.display_label, mention.target_id
                )
            }),
        )),
        TargetStatus::Deleted => Err((
            "deleted".to_owned(),
            record.revocation_reason.unwrap_or_else(|| {
                format!(
                    "Target '{}' ({}) was deleted before send.",
                    mention.display_label, mention.target_id
                )
            }),
        )),
    }
}

fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() { 0 } else { text.len().div_ceil(4) }
}

fn render_expanded_xml(index: usize, mention: &MentionRef, content: &str, truncated: bool) -> String {
    let cut_attr = if truncated { " cut=\"truncated_to_budget\"" } else { "" };
    format!(
        "<mention n=\"{index}\" type=\"{}\" id=\"{}\" label=\"{}\"{cut_attr}>\n{}\n</mention>",
        escape_xml_attr(&mention.kind.as_wire()),
        escape_xml_attr(&mention.target_id),
        escape_xml_attr(&mention.display_label),
        escape_xml_text(content),
    )
}

fn render_refused_xml(index: usize, mention: &MentionRef, code: &str, reason: &str) -> String {
    format!(
        "<mention n=\"{index}\" type=\"{}\" id=\"{}\" label=\"{}\" available=\"false\" code=\"{}\" reason=\"{}\" />",
        escape_xml_attr(&mention.kind.as_wire()),
        escape_xml_attr(&mention.target_id),
        escape_xml_attr(&mention.display_label),
        escape_xml_attr(code),
        escape_xml_attr(reason),
    )
}

fn render_over_limit_xml(index: usize, mention: &MentionRef, reason: &str) -> String {
    format!(
        "<mention n=\"{index}\" type=\"{}\" id=\"{}\" label=\"{}\" over=\"{}\" />",
        escape_xml_attr(&mention.kind.as_wire()),
        escape_xml_attr(&mention.target_id),
        escape_xml_attr(&mention.display_label),
        escape_xml_attr(reason),
    )
}

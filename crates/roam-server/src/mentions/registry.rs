//! Typed mention source registry and fast paged lookup across 10,000+ candidates.

use super::token::{
    MentionKind, MentionRef, MentionTokenError, is_valid_plugin_kind, sanitize_display_label, sanitize_target_id,
};
use crate::machine::file_stream::{FileStreamScope, lookup_mentions as lookup_file_mentions};
use crate::transfers::TransferService;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

pub const DEFAULT_LOOKUP_LIMIT: usize = 20;
pub const MAX_LOOKUP_LIMIT: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetStatus {
    Active,
    Revoked,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MentionCandidate {
    pub kind: MentionKind,
    pub target_id: String,
    pub display_label: String,
    pub secondary_label: Option<String>,
    pub workspace_hint: Option<String>,
    pub openable: bool,
    pub token: String,
}

#[derive(Clone, Debug)]
pub struct MentionRecord {
    pub kind: MentionKind,
    pub target_id: String,
    pub display_label: String,
    pub secondary_label: Option<String>,
    pub workspace_hint: Option<String>,
    pub openable: bool,
    pub expansion_body: String,
    pub status: TargetStatus,
    pub revocation_reason: Option<String>,
    /// Pre-lowercased search key for sub-millisecond scanning of 10,000+ items.
    pub search_label_lower: String,
    pub search_secondary_lower: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MentionSourceDescriptor {
    pub kind: MentionKind,
    pub title: String,
    pub plugin_id: String,
    pub built_in: bool,
}

#[derive(Clone, Debug)]
pub struct MentionLookupQuery {
    pub query: String,
    pub kind_filter: Option<MentionKind>,
    pub offset: usize,
    pub limit: usize,
    pub request_seq: u64,
}

impl Default for MentionLookupQuery {
    fn default() -> Self {
        Self {
            query: String::new(),
            kind_filter: None,
            offset: 0,
            limit: DEFAULT_LOOKUP_LIMIT,
            request_seq: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MentionLookupPage {
    pub request_seq: u64,
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
    pub items: Vec<MentionCandidate>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterCandidateInput {
    pub kind: MentionKind,
    pub target_id: String,
    pub display_label: String,
    #[serde(default)]
    pub secondary_label: Option<String>,
    #[serde(default)]
    pub workspace_hint: Option<String>,
    #[serde(default = "default_true")]
    pub openable: bool,
    #[serde(default)]
    pub expansion_body: Option<String>,
}

fn default_true() -> bool {
    true
}

struct RegistryState {
    sources: BTreeMap<String, MentionSourceDescriptor>,
    records: Vec<MentionRecord>,
    index_by_key: BTreeMap<(String, String), usize>,
}

impl RegistryState {
    fn new() -> Self {
        let mut sources = BTreeMap::new();
        for (kind, title, plugin_id) in [
            (MentionKind::Person, "People", "pi.mentions"),
            (MentionKind::Agent, "Agents", "pi.mentions"),
            (MentionKind::Thing, "Things", "pi.things"),
            (MentionKind::Path, "Files & Paths", "pi.files"),
        ] {
            sources.insert(
                kind.as_wire(),
                MentionSourceDescriptor {
                    kind,
                    title: title.to_owned(),
                    plugin_id: plugin_id.to_owned(),
                    built_in: true,
                },
            );
        }
        Self {
            sources,
            records: Vec::new(),
            index_by_key: BTreeMap::new(),
        }
    }
}

#[derive(Clone)]
pub struct MentionRegistry {
    state: Arc<RwLock<RegistryState>>,
    transfers: Arc<TransferService>,
}

impl MentionRegistry {
    pub fn new(transfers: Arc<TransferService>) -> Self {
        let registry = Self {
            state: Arc::new(RwLock::new(RegistryState::new())),
            transfers,
        };
        // Seed default session agent so `@pi` is always discoverable.
        let _ = registry.upsert_candidate(RegisterCandidateInput {
            kind: MentionKind::Agent,
            target_id: "agent-pi".to_owned(),
            display_label: "pi".to_owned(),
            secondary_label: Some("Session agent".to_owned()),
            workspace_hint: None,
            openable: false,
            expansion_body: Some("Session assistant agent (@pi).".to_owned()),
        });
        registry
    }

    pub fn register_plugin_source(
        &self,
        plugin_kind: &str,
        title: &str,
        plugin_id: &str,
    ) -> Result<MentionSourceDescriptor, MentionTokenError> {
        if !is_valid_plugin_kind(plugin_kind) {
            return Err(MentionTokenError::InvalidKind(plugin_kind.to_owned()));
        }
        let kind = MentionKind::Plugin(plugin_kind.to_owned());
        let desc = MentionSourceDescriptor {
            kind: kind.clone(),
            title: sanitize_display_label(title),
            plugin_id: sanitize_display_label(plugin_id),
            built_in: false,
        };
        if let Ok(mut guard) = self.state.write() {
            guard.sources.insert(kind.as_wire(), desc.clone());
        }
        Ok(desc)
    }

    pub fn list_sources(&self) -> Vec<MentionSourceDescriptor> {
        self.state
            .read()
            .map_or_default(|guard| guard.sources.values().cloned().collect())
    }

    pub fn upsert_candidate(&self, input: RegisterCandidateInput) -> Result<MentionCandidate, MentionTokenError> {
        let target_id = sanitize_target_id(&input.target_id)?;
        let display_label = sanitize_display_label(&input.display_label);
        let secondary_label = input.secondary_label.as_deref().map(sanitize_display_label);
        let workspace_hint = input.workspace_hint.as_deref().map(sanitize_display_label);
        let mref = MentionRef::new(input.kind.clone(), target_id.clone(), display_label.clone())?;
        let token = mref.encode_token()?;
        let body = input
            .expansion_body
            .unwrap_or_else(|| format!("{} ({})", display_label, target_id));

        let record = MentionRecord {
            kind: input.kind.clone(),
            target_id: target_id.clone(),
            display_label: display_label.clone(),
            secondary_label: secondary_label.clone(),
            workspace_hint: workspace_hint.clone(),
            openable: input.openable,
            expansion_body: body,
            status: TargetStatus::Active,
            revocation_reason: None,
            search_label_lower: display_label.to_lowercase(),
            search_secondary_lower: secondary_label.as_deref().unwrap_or("").to_lowercase(),
        };

        if let Ok(mut guard) = self.state.write() {
            if let MentionKind::Plugin(ref ns) = input.kind {
                let wire = input.kind.as_wire();
                guard.sources.entry(wire).or_insert_with(|| MentionSourceDescriptor {
                    kind: MentionKind::Plugin(ns.clone()),
                    title: sanitize_display_label(ns),
                    plugin_id: ns.clone(),
                    built_in: false,
                });
            }
            let key = (input.kind.as_wire(), target_id.clone());
            if let Some(&idx) = guard.index_by_key.get(&key) {
                if let Some(slot) = guard.records.get_mut(idx) {
                    *slot = record;
                }
            } else {
                let idx = guard.records.len();
                guard.records.push(record);
                guard.index_by_key.insert(key, idx);
            }
        }

        Ok(MentionCandidate {
            kind: input.kind,
            target_id,
            display_label,
            secondary_label,
            workspace_hint,
            openable: input.openable,
            token,
        })
    }

    pub fn revoke_target(
        &self,
        kind: &MentionKind,
        target_id: &str,
        status: TargetStatus,
        reason: Option<String>,
    ) -> bool {
        let Ok(mut guard) = self.state.write() else {
            return false;
        };
        let key = (kind.as_wire(), target_id.to_owned());
        if let Some(&idx) = guard.index_by_key.get(&key)
            && let Some(rec) = guard.records.get_mut(idx)
        {
            rec.status = status;
            rec.revocation_reason = reason;
            return true;
        }
        false
    }

    pub fn get_record(&self, kind: &MentionKind, target_id: &str) -> Option<MentionRecord> {
        let guard = self.state.read().ok()?;
        let key = (kind.as_wire(), target_id.to_owned());
        let &idx = guard.index_by_key.get(&key)?;
        guard.records.get(idx).cloned()
    }

    pub fn active_candidate_count(&self) -> usize {
        self.state.read().map_or(0, |g| {
            g.records.iter().filter(|r| r.status == TargetStatus::Active).count()
        })
    }

    /// Paged prefix/fuzzy lookup returning up to `limit` (capped at `MAX_LOOKUP_LIMIT`) items.
    /// Designed to scan 10,000+ candidates in single-digit milliseconds without allocating
    /// tokens for non-returned rows.
    pub fn lookup(&self, query: &MentionLookupQuery, file_scope: Option<&FileStreamScope>) -> MentionLookupPage {
        let limit = query.limit.clamp(1, MAX_LOOKUP_LIMIT);
        let needle = query.query.trim().to_lowercase();
        let mut scored: Vec<(u8, u8, usize, bool)> = Vec::new();
        let mut path_candidates: Vec<(u8, MentionCandidate)> = Vec::new();

        if let Ok(guard) = self.state.read() {
            for (idx, rec) in guard.records.iter().enumerate() {
                if rec.status != TargetStatus::Active {
                    continue;
                }
                if let Some(ref filter) = query.kind_filter
                    && &rec.kind != filter
                {
                    continue;
                }
                if let Some(rank) = score_match(&needle, &rec.search_label_lower, &rec.search_secondary_lower) {
                    scored.push((rank, rec.kind.sort_priority(), idx, false));
                }
            }

            let want_paths = query.kind_filter.as_ref().is_none_or(|k| *k == MentionKind::Path);
            if want_paths && let Some(scope) = file_scope {
                let ctx = self.transfers.context(scope);
                let fetch_limit = (query.offset.saturating_add(limit)).min(MAX_LOOKUP_LIMIT);
                if let Ok(file_hits) = lookup_file_mentions(&ctx, query.query.trim(), fetch_limit) {
                    let mut seen_paths = BTreeSet::new();
                    for hit in file_hits {
                        if !seen_paths.insert(hit.path.clone()) {
                            continue;
                        }
                        let label = sanitize_display_label(&hit.path);
                        let rank = score_match(&needle, &label.to_lowercase(), &hit.name.to_lowercase()).unwrap_or(4);
                        if let Ok(mref) = MentionRef::new(MentionKind::Path, hit.path.clone(), label.clone())
                            && let Ok(token) = mref.encode_token()
                        {
                            path_candidates.push((
                                rank,
                                MentionCandidate {
                                    kind: MentionKind::Path,
                                    target_id: hit.path,
                                    display_label: label,
                                    secondary_label: Some(if hit.is_dir {
                                        "folder".to_owned()
                                    } else {
                                        "file".to_owned()
                                    }),
                                    workspace_hint: Some(scope.machine_id.clone()),
                                    openable: true,
                                    token,
                                },
                            ));
                        }
                    }
                }
            }

            let total = scored.len().saturating_add(path_candidates.len());
            let need = query.offset.saturating_add(limit);

            // Sort only what we need using select_nth_unstable when registry is large.
            let cmp_rec = |a: &(u8, u8, usize, bool), b: &(u8, u8, usize, bool)| {
                a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| {
                    let ra = &guard.records[a.2];
                    let rb = &guard.records[b.2];
                    ra.search_label_lower
                        .cmp(&rb.search_label_lower)
                        .then_with(|| ra.target_id.cmp(&rb.target_id))
                })
            };

            if scored.len() > need && need > 0 {
                scored.select_nth_unstable_by(need, cmp_rec);
                scored.truncate(need);
            }
            scored.sort_by(cmp_rec);

            let mut merged: Vec<(u8, u8, String, String, MentionCandidate)> =
                Vec::with_capacity(scored.len().min(need) + path_candidates.len());

            for (rank, prio, idx, _) in scored.into_iter().take(need) {
                let rec = &guard.records[idx];
                if let Ok(mref) = MentionRef::new(rec.kind.clone(), rec.target_id.clone(), rec.display_label.clone())
                    && let Ok(token) = mref.encode_token()
                {
                    merged.push((
                        rank,
                        prio,
                        rec.search_label_lower.clone(),
                        rec.target_id.clone(),
                        MentionCandidate {
                            kind: rec.kind.clone(),
                            target_id: rec.target_id.clone(),
                            display_label: rec.display_label.clone(),
                            secondary_label: rec.secondary_label.clone(),
                            workspace_hint: rec.workspace_hint.clone(),
                            openable: rec.openable,
                            token,
                        },
                    ));
                }
            }

            for (rank, cand) in path_candidates {
                merged.push((
                    rank,
                    MentionKind::Path.sort_priority(),
                    cand.display_label.to_lowercase(),
                    cand.target_id.clone(),
                    cand,
                ));
            }

            merged.sort_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
                    .then_with(|| a.3.cmp(&b.3))
            });

            let items: Vec<MentionCandidate> = merged
                .into_iter()
                .skip(query.offset)
                .take(limit)
                .map(|(_, _, _, _, cand)| cand)
                .collect();
            let has_more = query.offset.saturating_add(items.len()) < total;

            return MentionLookupPage {
                request_seq: query.request_seq,
                total,
                offset: query.offset,
                limit,
                has_more,
                items,
            };
        }

        MentionLookupPage {
            request_seq: query.request_seq,
            total: 0,
            offset: query.offset,
            limit,
            has_more: false,
            items: Vec::new(),
        }
    }
}

/// Lower score is better: 0 = exact prefix, 1 = word-boundary prefix, 2 = substring,
/// 3 = secondary match, 4 = subsequence fuzzy match.
fn score_match(needle: &str, label_lower: &str, secondary_lower: &str) -> Option<u8> {
    if needle.is_empty() {
        return Some(0);
    }
    if label_lower.starts_with(needle) {
        return Some(0);
    }
    if label_lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|part| part.starts_with(needle))
    {
        return Some(1);
    }
    if label_lower.contains(needle) {
        return Some(2);
    }
    if !secondary_lower.is_empty() && secondary_lower.contains(needle) {
        return Some(3);
    }
    if is_subsequence(needle, label_lower) {
        return Some(4);
    }
    None
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut h_chars = haystack.chars();
    for n_ch in needle.chars() {
        if !h_chars.any(|h_ch| h_ch == n_ch) {
            return false;
        }
    }
    true
}

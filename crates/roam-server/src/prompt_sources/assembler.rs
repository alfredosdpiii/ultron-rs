use super::discovery::{
    AGENTS_FILENAMES, DiscoveredSkill, SKILL_FILENAME, ancestor_dirs_root_to_leaf, content_revision,
    discover_agents_files, discover_skills, discover_templates, file_stat_revision, hex_prefix, push_diag,
    skill_search_roots, sorted_dir_entries,
};
use super::frontmatter::{TemplateExpansion, expand_template_command};
use super::types::{
    AssembledPrompt, AssembledSegment, InstructionEntry, PromptAssemblyRequest, PromptDiagnostic, PromptOrigin,
    PromptSourceKind, SkippedReason, TrustLabel, estimate_prompt_tokens,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::RwLock;
use std::time::{Instant, UNIX_EPOCH};

const DEFAULT_CACHE_CAPACITY: usize = 64;
const TRUNCATION_MARKER: &str = "\n...[truncated]";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCacheStats {
    pub entries: usize,
    pub hits: u64,
    pub misses: u64,
}

#[derive(Default)]
struct CacheState {
    entries: BTreeMap<String, AssembledPrompt>,
    hits: u64,
    misses: u64,
}

pub struct PromptAssembler {
    cache: RwLock<CacheState>,
    capacity: usize,
}

impl Default for PromptAssembler {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_CAPACITY)
    }
}

impl PromptAssembler {
    pub fn new(capacity: usize) -> Self {
        Self {
            cache: RwLock::new(CacheState::default()),
            capacity: capacity.max(1),
        }
    }

    pub fn cache_stats(&self) -> PromptCacheStats {
        match self.cache.read() {
            Ok(guard) => PromptCacheStats {
                entries: guard.entries.len(),
                hits: guard.hits,
                misses: guard.misses,
            },
            Err(_) => PromptCacheStats::default(),
        }
    }

    pub fn clear_cache(&self) {
        if let Ok(mut guard) = self.cache.write() {
            guard.entries.clear();
        }
    }

    pub fn expand_template(&self, req: &PromptAssemblyRequest, command_input: &str) -> TemplateExpansion {
        let (templates, _) = discover_templates(&req.target, &req.switches, req.max_file_bytes);
        expand_template_command(command_input, &templates)
    }

    pub fn assemble(&self, req: &PromptAssemblyRequest) -> AssembledPrompt {
        let started = Instant::now();
        let fingerprint = compute_request_fingerprint(req);

        if let Ok(mut guard) = self.cache.write()
            && let Some(cached) = guard.entries.get(&fingerprint).cloned()
        {
            guard.hits += 1;
            let mut hit = cached;
            hit.cache_hit = true;
            hit.assembly_duration_us = started.elapsed().as_micros() as u64;
            return hit;
        }

        let mut builder = AssemblyBuilder::new(req);
        let assembled = builder.build(fingerprint.clone(), started);

        if let Ok(mut guard) = self.cache.write() {
            guard.misses += 1;
            if guard.entries.len() >= self.capacity
                && let Some(oldest_key) = guard.entries.keys().next().cloned()
            {
                guard.entries.remove(&oldest_key);
            }
            guard.entries.insert(fingerprint, assembled.clone());
        }

        assembled
    }
}

struct SegmentInput {
    kind: PromptSourceKind,
    source_id: String,
    display_path: Option<String>,
    plugin_id: Option<String>,
    trust: TrustLabel,
    revision: String,
    heading: String,
    content: String,
}

struct AssemblyBuilder<'a> {
    req: &'a PromptAssemblyRequest,
    segments: Vec<AssembledSegment>,
    diagnostics: Vec<PromptDiagnostic>,
}

impl<'a> AssemblyBuilder<'a> {
    fn new(req: &'a PromptAssemblyRequest) -> Self {
        Self {
            req,
            segments: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    fn push_segment(&mut self, input: SegmentInput) {
        let bytes = input.content.len();
        let estimated_tokens = estimate_prompt_tokens(&input.content);
        self.segments.push(AssembledSegment {
            origin: PromptOrigin {
                kind: input.kind,
                source_id: input.source_id,
                display_path: input.display_path,
                plugin_id: input.plugin_id,
                trust: input.trust,
                revision: input.revision,
                bytes,
                estimated_tokens,
                truncated: false,
            },
            heading: input.heading,
            content: input.content,
        });
    }

    fn build(&mut self, fingerprint: String, started: Instant) -> AssembledPrompt {
        self.collect_system();
        self.collect_workspace_instructions();
        self.collect_agents_files();
        self.collect_skills_and_invocations();
        self.collect_plugin_guidance();

        let raw = std::mem::take(&mut self.segments);
        let (segments, truncated) = apply_token_budget(raw, self.req.token_budget, &mut self.diagnostics);
        let rendered = segments
            .iter()
            .map(|s| s.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let total_bytes = rendered.len();
        let total_tokens = segments.iter().map(|s| s.origin.estimated_tokens).sum();

        AssembledPrompt {
            rendered,
            segments,
            diagnostics: std::mem::take(&mut self.diagnostics),
            total_bytes,
            total_tokens,
            truncated,
            cache_hit: false,
            fingerprint,
            assembly_duration_us: started.elapsed().as_micros() as u64,
        }
    }

    fn collect_system(&mut self) {
        let Some(sys) = self.req.system_instruction.as_deref().filter(|s| !s.trim().is_empty()) else {
            return;
        };
        if self.req.switches.disabled_sources.contains("system") {
            push_diag(
                &mut self.diagnostics,
                PromptSourceKind::SystemInstruction,
                "system",
                None,
                SkippedReason::Disabled,
                "system instruction disabled".to_owned(),
            );
            return;
        }
        self.push_segment(SegmentInput {
            kind: PromptSourceKind::SystemInstruction,
            source_id: "system".to_owned(),
            display_path: None,
            plugin_id: None,
            trust: TrustLabel::System,
            revision: content_revision(sys.as_bytes(), None),
            heading: "System Instructions".to_owned(),
            content: sys.to_owned(),
        });
    }

    fn collect_workspace_instructions(&mut self) {
        let mut active: Vec<InstructionEntry> = match &self.req.switches.override_instructions {
            Some(overrides) => {
                for inherited in &self.req.workspace_instructions {
                    push_diag(
                        &mut self.diagnostics,
                        PromptSourceKind::WorkspaceInstruction,
                        &inherited.id,
                        None,
                        SkippedReason::Overridden,
                        "replaced by place-level instruction override".to_owned(),
                    );
                }
                overrides.clone()
            }
            None => self.req.workspace_instructions.clone(),
        };
        active.sort_by(|a, b| a.scope_rank.cmp(&b.scope_rank).then_with(|| a.id.cmp(&b.id)));
        for entry in active {
            if !self.req.switches.instructions_enabled
                || entry.disabled
                || self.req.switches.disabled_sources.contains(&entry.id)
            {
                push_diag(
                    &mut self.diagnostics,
                    PromptSourceKind::WorkspaceInstruction,
                    &entry.id,
                    None,
                    SkippedReason::Disabled,
                    "workspace instruction disabled".to_owned(),
                );
                continue;
            }
            let body = format!(
                "<instructions id=\"{}\" name=\"{}\">\n{}\n</instructions>",
                entry.id, entry.name, entry.text
            );
            let rev = format!("r{}:{}", entry.revision, content_revision(body.as_bytes(), None));
            self.push_segment(SegmentInput {
                kind: PromptSourceKind::WorkspaceInstruction,
                source_id: entry.id,
                display_path: None,
                plugin_id: None,
                trust: TrustLabel::GlobalUser,
                revision: rev,
                heading: format!("Workspace Instruction: {}", entry.name),
                content: body,
            });
        }
    }

    fn collect_agents_files(&mut self) {
        let (files, diags) = discover_agents_files(&self.req.target, &self.req.switches, self.req.max_file_bytes);
        self.diagnostics.extend(diags);
        for af in files {
            let path_str = af.path.to_string_lossy().into_owned();
            let body = format!(
                "<project_instructions path=\"{path_str}\">\n{}\n</project_instructions>",
                af.content
            );
            self.push_segment(SegmentInput {
                kind: PromptSourceKind::AgentsFile,
                source_id: path_str.clone(),
                display_path: Some(path_str.clone()),
                plugin_id: None,
                trust: af.trust,
                revision: af.revision,
                heading: format!("AGENTS Instructions: {path_str}"),
                content: body,
            });
        }
    }

    fn collect_skills_and_invocations(&mut self) {
        let (skills, diags) = discover_skills(&self.req.target, &self.req.switches, self.req.max_file_bytes);
        self.diagnostics.extend(diags);
        self.collect_skill_catalog(&skills);
        self.collect_invoked_skills(&skills);
    }

    fn collect_skill_catalog(&mut self, skills: &[DiscoveredSkill]) {
        let mut lines = Vec::new();
        let mut rev_parts = Vec::new();
        for sk in skills {
            if sk.disable_model_invocation {
                let p = sk.path.to_string_lossy().into_owned();
                push_diag(
                    &mut self.diagnostics,
                    PromptSourceKind::SkillCatalog,
                    &sk.name,
                    Some(&p),
                    SkippedReason::ModelInvocationDisabled,
                    "omitted from model skill catalog; available via explicit invocation".to_owned(),
                );
                continue;
            }
            lines.push(format!("- {} ({}): {}", sk.name, sk.path.display(), sk.description));
            rev_parts.push(format!("{}={}", sk.name, sk.revision));
        }
        if lines.is_empty() {
            return;
        }
        self.push_segment(SegmentInput {
            kind: PromptSourceKind::SkillCatalog,
            source_id: "skills.catalog".to_owned(),
            display_path: None,
            plugin_id: None,
            trust: TrustLabel::ProjectTrusted,
            revision: content_revision(rev_parts.join(";").as_bytes(), None),
            heading: "Available Skills".to_owned(),
            content: format!("<available_skills>\n{}\n</available_skills>", lines.join("\n")),
        });
    }

    fn collect_invoked_skills(&mut self, skills: &[DiscoveredSkill]) {
        let skill_map: BTreeMap<&str, &DiscoveredSkill> = skills.iter().map(|s| (s.name.as_str(), s)).collect();
        let mut seen = BTreeSet::new();
        for name in &self.req.invoked_skills {
            if !seen.insert(name.clone()) {
                continue;
            }
            if self.req.switches.disabled_skills.contains(name) || self.req.switches.disabled_sources.contains(name) {
                push_diag(
                    &mut self.diagnostics,
                    PromptSourceKind::SkillInvocation,
                    name,
                    None,
                    SkippedReason::Disabled,
                    "invoked skill is disabled".to_owned(),
                );
                continue;
            }
            let Some(sk) = skill_map.get(name.as_str()) else {
                push_diag(
                    &mut self.diagnostics,
                    PromptSourceKind::SkillInvocation,
                    name,
                    None,
                    SkippedReason::Unreadable,
                    format!("invoked skill `{name}` was not found"),
                );
                continue;
            };
            let path_str = sk.path.to_string_lossy().into_owned();
            let body = format!(
                "<skill name=\"{}\" location=\"{path_str}\">\n{}\n</skill>",
                sk.name, sk.body
            );
            self.push_segment(SegmentInput {
                kind: PromptSourceKind::SkillInvocation,
                source_id: format!("skill:{}", sk.name),
                display_path: Some(path_str),
                plugin_id: None,
                trust: sk.trust,
                revision: sk.revision.clone(),
                heading: format!("Invoked Skill: {}", sk.name),
                content: body,
            });
        }
    }

    fn collect_plugin_guidance(&mut self) {
        let mut guidance = self.req.plugin_guidance.clone();
        guidance.sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));
        for g in guidance {
            if !self.req.switches.plugin_guidance_enabled
                || !g.active
                || self.req.switches.disabled_plugins.contains(&g.plugin_id)
                || self.req.switches.disabled_sources.contains(&g.plugin_id)
            {
                push_diag(
                    &mut self.diagnostics,
                    PromptSourceKind::PluginGuidance,
                    &g.plugin_id,
                    None,
                    SkippedReason::Disabled,
                    "plugin guidance inactive or disabled".to_owned(),
                );
                continue;
            }
            let body = format!(
                "<plugin_guidance plugin=\"{}\" title=\"{}\">\n{}\n</plugin_guidance>",
                g.plugin_id, g.title, g.text
            );
            let rev = format!("r{}:{}", g.revision, content_revision(body.as_bytes(), None));
            self.push_segment(SegmentInput {
                kind: PromptSourceKind::PluginGuidance,
                source_id: format!("plugin:{}", g.plugin_id),
                display_path: None,
                plugin_id: Some(g.plugin_id),
                trust: g.trust,
                revision: rev,
                heading: format!("Plugin Guidance: {}", g.title),
                content: body,
            });
        }
    }
}

fn apply_token_budget(
    segments: Vec<AssembledSegment>,
    budget: Option<usize>,
    diagnostics: &mut Vec<PromptDiagnostic>,
) -> (Vec<AssembledSegment>, bool) {
    let Some(max_tokens) = budget else {
        return (segments, false);
    };
    let mut remaining = max_tokens;
    let mut kept = Vec::with_capacity(segments.len());
    let mut any_truncated = false;

    for mut seg in segments {
        if remaining == 0 {
            any_truncated = true;
            push_diag(
                diagnostics,
                seg.origin.kind,
                &seg.origin.source_id,
                seg.origin.display_path.as_deref(),
                SkippedReason::BudgetExhausted,
                format!("omitted because token budget ({max_tokens}) was exhausted"),
            );
            continue;
        }
        if seg.origin.estimated_tokens <= remaining {
            remaining -= seg.origin.estimated_tokens;
            kept.push(seg);
        } else {
            any_truncated = true;
            let truncated_content = truncate_utf8_with_marker(&seg.content, remaining.saturating_mul(4));
            seg.origin.bytes = truncated_content.len();
            seg.origin.estimated_tokens = estimate_prompt_tokens(&truncated_content).min(remaining);
            seg.origin.truncated = true;
            seg.content = truncated_content;
            remaining = 0;
            kept.push(seg);
        }
    }
    (kept, any_truncated)
}

fn truncate_utf8_with_marker(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let marker_len = TRUNCATION_MARKER.len();
    if max_bytes <= marker_len {
        let mut end = max_bytes.min(text.len());
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_owned();
    }
    let mut cut = max_bytes - marker_len;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = String::with_capacity(cut + marker_len);
    out.push_str(&text[..cut]);
    out.push_str(TRUNCATION_MARKER);
    out
}

fn compute_request_fingerprint(req: &PromptAssemblyRequest) -> String {
    let mut hasher = Sha256::new();
    if let Ok(json_req) = serde_json::to_vec(req) {
        hasher.update(&json_req);
    }
    hasher.update(b"|fs|");

    let target = &req.target;
    let server_pi = target.server_home.join(".config/pi");
    let machine_pi = target.machine_home.join(".config/pi");
    hash_agents_dir(&mut hasher, &server_pi);
    if machine_pi != server_pi || target.is_remote {
        hash_agents_dir(&mut hasher, &machine_pi);
    }
    for dir in ancestor_dirs_root_to_leaf(&target.working_dir, target.git_root.as_deref()) {
        hash_agents_dir(&mut hasher, &dir);
    }
    for (root, _, _) in skill_search_roots(target, &req.switches) {
        hash_skills_root(&mut hasher, &root);
    }
    hex_prefix(&hasher.finalize(), 16)
}

fn hash_agents_dir(hasher: &mut Sha256, dir: &Path) {
    hasher.update(dir.to_string_lossy().as_bytes());
    hasher.update(b":");
    for name in AGENTS_FILENAMES {
        if let Some(rev) = file_stat_revision(&dir.join(name)) {
            hasher.update(name.as_bytes());
            hasher.update(b"=");
            hasher.update(rev.as_bytes());
            hasher.update(b";");
        }
    }
    hasher.update(b"|");
}

fn hash_skills_root(hasher: &mut Sha256, root: &Path) {
    hasher.update(root.to_string_lossy().as_bytes());
    hasher.update(b":");
    let Ok(meta) = fs::metadata(root) else {
        hasher.update(b"-|");
        return;
    };
    let dir_mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    hasher.update(dir_mtime.to_le_bytes());

    for entry in sorted_dir_entries(root) {
        let skill_path = entry.join(SKILL_FILENAME);
        if let Some(rev) = file_stat_revision(&skill_path) {
            hasher.update(entry.file_name().unwrap_or_default().to_string_lossy().as_bytes());
            hasher.update(b"=");
            hasher.update(rev.as_bytes());
            hasher.update(b";");
        }
    }
    hasher.update(b"|");
}

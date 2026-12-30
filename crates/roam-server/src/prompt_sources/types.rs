use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;

pub const DEFAULT_MAX_SOURCE_BYTES: usize = 512 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptSourceKind {
    SystemInstruction,
    WorkspaceInstruction,
    AgentsFile,
    SkillCatalog,
    SkillInvocation,
    PluginGuidance,
    PromptTemplate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustLabel {
    System,
    GlobalUser,
    MachineGlobal,
    ProjectTrusted,
    ProjectUntrusted,
    PluginBuiltin,
    PluginInstalled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkippedReason {
    Disabled,
    Overridden,
    Unreadable,
    NonUtf8,
    ExcessiveSize,
    Collision,
    MissingDescription,
    InvalidName,
    BudgetExhausted,
    ModelInvocationDisabled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptOrigin {
    pub kind: PromptSourceKind,
    pub source_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    pub trust: TrustLabel,
    pub revision: String,
    pub bytes: usize,
    pub estimated_tokens: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssembledSegment {
    pub origin: PromptOrigin,
    pub heading: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptDiagnostic {
    pub kind: PromptSourceKind,
    pub source_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub reason: SkippedReason,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineTarget {
    pub machine_id: String,
    pub server_home: PathBuf,
    pub machine_home: PathBuf,
    pub working_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_root: Option<PathBuf>,
    #[serde(default)]
    pub is_remote: bool,
    #[serde(default = "default_true")]
    pub project_trusted: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstructionEntry {
    pub id: String,
    pub name: String,
    pub text: String,
    #[serde(default)]
    pub scope_rank: u32,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginGuidanceEntry {
    pub plugin_id: String,
    pub title: String,
    pub text: String,
    pub trust: TrustLabel,
    #[serde(default = "default_true")]
    pub active: bool,
    #[serde(default)]
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptSwitches {
    #[serde(default = "default_true")]
    pub instructions_enabled: bool,
    #[serde(default = "default_true")]
    pub agents_server_home_enabled: bool,
    #[serde(default = "default_true")]
    pub agents_machine_home_enabled: bool,
    #[serde(default = "default_true")]
    pub agents_project_ancestors_enabled: bool,
    #[serde(default = "default_true")]
    pub skills_home_enabled: bool,
    #[serde(default = "default_true")]
    pub skills_project_enabled: bool,
    #[serde(default = "default_true")]
    pub templates_home_enabled: bool,
    #[serde(default = "default_true")]
    pub templates_project_enabled: bool,
    #[serde(default = "default_true")]
    pub plugin_guidance_enabled: bool,
    #[serde(default)]
    pub disabled_sources: BTreeSet<String>,
    #[serde(default)]
    pub disabled_plugins: BTreeSet<String>,
    #[serde(default)]
    pub disabled_skills: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_instructions: Option<Vec<InstructionEntry>>,
}

impl Default for PromptSwitches {
    fn default() -> Self {
        Self {
            instructions_enabled: true,
            agents_server_home_enabled: true,
            agents_machine_home_enabled: true,
            agents_project_ancestors_enabled: true,
            skills_home_enabled: true,
            skills_project_enabled: true,
            templates_home_enabled: true,
            templates_project_enabled: true,
            plugin_guidance_enabled: true,
            disabled_sources: BTreeSet::new(),
            disabled_plugins: BTreeSet::new(),
            disabled_skills: BTreeSet::new(),
            override_instructions: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptAssemblyRequest {
    pub target: MachineTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_instruction: Option<String>,
    #[serde(default)]
    pub workspace_instructions: Vec<InstructionEntry>,
    #[serde(default)]
    pub plugin_guidance: Vec<PluginGuidanceEntry>,
    #[serde(default)]
    pub switches: PromptSwitches,
    #[serde(default)]
    pub invoked_skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<usize>,
    #[serde(default = "default_max_source_bytes")]
    pub max_file_bytes: usize,
}

fn default_max_source_bytes() -> usize {
    DEFAULT_MAX_SOURCE_BYTES
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssembledPrompt {
    pub rendered: String,
    pub segments: Vec<AssembledSegment>,
    pub diagnostics: Vec<PromptDiagnostic>,
    pub total_bytes: usize,
    pub total_tokens: usize,
    pub truncated: bool,
    pub cache_hit: bool,
    pub fingerprint: String,
    pub assembly_duration_us: u64,
}

/// Deterministic token estimate (~4 UTF-8 bytes per token, minimum 1 for non-empty text).
pub fn estimate_prompt_tokens(text: &str) -> usize {
    if text.is_empty() { 0 } else { text.len().div_ceil(4) }
}

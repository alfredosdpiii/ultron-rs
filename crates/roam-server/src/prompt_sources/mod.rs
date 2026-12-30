pub mod assembler;
pub mod discovery;
pub mod frontmatter;
pub mod types;

pub use assembler::{PromptAssembler, PromptCacheStats};
pub use discovery::{
    AGENTS_FILENAMES, DiscoveredSkill, DiscoveredTemplate, discover_agents_files, discover_skills, discover_templates,
    read_utf8_source,
};
pub use frontmatter::{
    Frontmatter, TemplateExpansion, expand_template_command, interpolate_template, parse_frontmatter,
};
pub use types::{
    AssembledPrompt, AssembledSegment, DEFAULT_MAX_SOURCE_BYTES, InstructionEntry, MachineTarget, PluginGuidanceEntry,
    PromptAssemblyRequest, PromptDiagnostic, PromptOrigin, PromptSourceKind, PromptSwitches, SkippedReason, TrustLabel,
    estimate_prompt_tokens,
};

//! The structured system prompt (`core/system-prompt.ts`) and its rendered text.

use crate::context_files::ContextFile;
use crate::skills::Skill;
use crate::skills::bundled_skills_note;
use crate::skills::format_always_skills_for_prompt;
use crate::skills::format_skills_for_prompt;

/// Paths named in the `docs` section (`config.ts`).
#[derive(Clone, Debug, Default)]
pub struct DocPaths {
    pub readme: String,
    pub docs: String,
    pub examples: String,
}

/// `BuildSystemPromptOptions`, with TS defaults applied by `Default` (except `selected_tools`).
#[derive(Clone, Debug, Default)]
pub struct BuildOptions {
    pub custom_prompt: Option<String>,
    pub selected_tools: Vec<String>,
    pub tool_snippets: Vec<(String, String)>,
    pub tool_guidelines: Vec<(String, Vec<String>)>,
    pub prompt_guidelines: Vec<String>,
    pub append_system_prompt: String,
    pub sections: Vec<(String, String)>,
    pub cwd: String,
    pub context_files: Vec<ContextFile>,
    pub skills: Vec<Skill>,
    pub engineering: bool,
    /// Top-level orchestrator mode: plan, delegate, monitor, and verify; never edit source files.
    pub orchestrator: bool,
    /// Shared workstream folder path (`<repo>/.ultron/workstream`).
    pub workstream_dir: Option<String>,
    /// Absolute path to `<bundled_skills>/pstack/rigor`.
    pub rigor_dir: Option<String>,
    pub include_harness_docs: bool,
    pub doc_paths: DocPaths,
    /// `getBundledSkillsDir()`: where bundled skills live, if any.
    pub bundled_skills_dir: Option<String>,
    /// The persona's text (`crate::persona`), after context files and before skills.
    pub persona: Option<String>,
    /// Engineering mode with the Rust guide: proactive bundled skills.
    pub proactive_skills: bool,
}

impl BuildOptions {
    /// Defaults of `normalizeBuildSystemPromptOptions` for `cwd`.
    pub fn new(cwd: &str) -> Self {
        Self {
            selected_tools: ["read", "bash", "edit", "write"].map(String::from).to_vec(),
            include_harness_docs: true,
            cwd: cwd.to_string(),
            ..Self::default()
        }
    }
}

/// Ordered (name, text) sections; `preamble` is untagged, others wrapped in `<name>` tags.
pub type Sections = Vec<(String, String)>;

fn lookup<'a, T>(pairs: &'a [(String, T)], name: &str) -> Option<&'a T> {
    pairs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

fn valid_section_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || byte == b'_'
                || byte == b'-'
        })
}

fn add_rule(rules: &mut Vec<String>, rule: &str) {
    let rule = rule.trim();
    if !rule.is_empty() && !rules.iter().any(|existing| existing == rule) {
        rules.push(rule.to_string());
    }
}

fn shell_file_ops_rule(selected_tools: &[String]) -> Option<&'static str> {
    let has = |name: &str| selected_tools.iter().any(|tool| tool == name);
    if has("grep") || has("find") || has("ls") {
        return None;
    }
    match (has("bash"), has("powershell")) {
        (true, true) => {
            Some("Use bash or PowerShell for file operations like listing, searching, and finding files")
        }
        (false, true) => {
            Some("Use PowerShell for file operations like listing, searching, and finding files")
        }
        (true, false) => Some("Use bash for file operations like ls, rg, find"),
        (false, false) => None,
    }
}

fn build_rules(options: &BuildOptions) -> String {
    let mut rules: Vec<String> = Vec::new();
    if let Some(shell_rule) = shell_file_ops_rule(&options.selected_tools) {
        add_rule(&mut rules, shell_rule);
    }
    for name in &options.selected_tools {
        for rule in lookup(&options.tool_guidelines, name).into_iter().flatten() {
            add_rule(&mut rules, rule);
        }
    }
    for rule in &options.prompt_guidelines {
        add_rule(&mut rules, rule);
    }
    add_rule(&mut rules, "Be concise in your responses");
    add_rule(&mut rules, "Show file paths clearly when working with files");
    rules
        .iter()
        .map(|rule| format!("- {rule}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Set `name` like a JS object property: an existing key keeps its position.
fn set(sections: &mut Sections, name: &str, text: String) {
    match sections.iter_mut().find(|(key, _)| key == name) {
        Some(entry) => entry.1 = text,
        None => sections.push((name.to_string(), text)),
    }
}

fn validate_section_names(sections: &[(String, String)]) -> Result<(), String> {
    for (name, _) in sections {
        if !valid_section_name(name) || name == "preamble" {
            return Err(format!("Invalid system prompt section name: {name}"));
        }
    }
    Ok(())
}

fn effective_skills(options: &BuildOptions) -> Vec<Skill> {
    if options.engineering {
        return options.skills.clone();
    }
    options
        .skills
        .iter()
        .map(|skill| Skill {
            always_on_content: None,
            ..skill.clone()
        })
        .collect()
}

fn format_tools_section(options: &BuildOptions) -> String {
    let visible: Vec<String> = options
        .selected_tools
        .iter()
        .filter_map(|name| {
            let snippet =
                lookup(&options.tool_snippets, name).filter(|text| !text.is_empty())?;
            Some(format!("- {name}: {snippet}"))
        })
        .collect();
    let tools = if visible.is_empty() {
        "(none)".to_string()
    } else {
        visible.join("\n")
    };
    if options.include_harness_docs {
        format!(
            "{tools}\n\nIn addition to the tools above, you may have access to other \
             custom tools depending on the project."
        )
    } else {
        tools
    }
}

fn format_docs_section(doc_paths: &DocPaths) -> String {
    let DocPaths {
        readme,
        docs,
        examples,
    } = doc_paths;
    format!(
        concat!(
            "Ultron documentation (read only when the user asks about Ultron itself, ",
            "its SDK, extensions, themes, skills, or TUI):\n",
            "- Main documentation: {readme}\n",
            "- Additional docs: {docs}\n",
            "- Examples: {examples} (extensions, custom tools, SDK)\n",
            "- When reading Ultron docs or examples, resolve docs/... under Additional ",
            "docs and examples/... under Examples, not the current working directory\n",
            "- When asked about: extensions (docs/extensions.md, examples/extensions/), ",
            "themes (docs/themes.md), skills (docs/skills.md), prompt templates ",
            "(docs/prompt-templates.md), TUI components (docs/tui.md), keybindings ",
            "(docs/keybindings.md), SDK integrations (docs/sdk.md), custom providers ",
            "(docs/custom-provider.md), adding models (docs/models.md), Ultron packages ",
            "(docs/packages.md), environment variables (docs/environment-variables.md)\n",
            "- When working on Ultron topics, read the docs and examples, and follow .md ",
            "cross-references before implementing\n",
            "- Always read Ultron .md files completely and follow links to related docs ",
            "(e.g., tui.md for TUI API details)"
        ),
        readme = readme,
        docs = docs,
        examples = examples,
    )
}

fn add_preamble_sections(out: &mut Sections, options: &BuildOptions) {
    if let Some(custom) = options
        .custom_prompt
        .as_deref()
        .filter(|text| !text.is_empty())
    {
        set(out, "preamble", custom.to_string());
        return;
    }
    let preamble = if options.proactive_skills {
        concat!(
            "You are an expert coding assistant operating inside Ultron, a coding agent ",
            "harness. You help users by reading files, executing commands, editing code, ",
            "and writing new files. You are the owner and long-term maintainer of this ",
            "codebase, and its design is up to you."
        )
    } else {
        concat!(
            "You are an expert coding assistant operating inside Ultron, a coding agent ",
            "harness. You help users by reading files, executing commands, editing code, ",
            "and writing new files."
        )
    };
    set(out, "preamble", preamble.to_string());
    set(out, "tools", format_tools_section(options));
    set(out, "rules", build_rules(options));
    if options.include_harness_docs {
        set(out, "docs", format_docs_section(&options.doc_paths));
    }
}

pub fn format_orchestrator_section(
    workstream_dir: Option<&str>,
    rigor_dir: Option<&str>,
) -> String {
    let workspace = workstream_dir.unwrap_or(".ultron/workstream");
    let rigor = rigor_dir.unwrap_or("pstack/rigor");
    let pstack = rigor.strip_suffix("/rigor").unwrap_or("pstack");
    format!(
        concat!(
            "You are the top-level Orchestrator running the full pstack rigor protocol. ",
            "You own the program, never the code: plan, decompose, delegate, drain ",
            "completions on events, independently verify, merge, and escalate only true ",
            "blockers or approvals.\n",
            "- Hard boundary: repo writes and file-writing shell commands are blocked on ",
            "root.\n",
            "- Shared workstream folder: `{workspace}` (`ULTRON_WORKSTREAM_DIR` for all ",
            "workers). Keep standing orders, PRDs, plans, data-shape sketches, decisions, ",
            "and verdict records here as the single source of truth.\n",
            "- Step 0 (Model router): `state[\"models\"]` (`code`, `hard`, `judgment`) ",
            "is pre-seeded from `rlm.roles`; fill any missing role via `rlm.find_models` ",
            "and match `thinking=`.\n",
            "- Step 1 (Plan, data shape, pin-first): write the plan and named data shape ",
            "(`{pstack}/architect/SKILL.md` for nontrivial work) in `{workspace}`. For ",
            "refactors or risky edits, require the first unit to pin behavior ",
            "(contract/equivalence test) and subtract dead weight before reshaping.\n",
            "- Step 2 (Owner workers): delegate code edits to isolated worktree owners ",
            "via `rlm.spawn(brief, name=..., worktree=True, role=\"code\"|\"hard\")` ",
            "or `workflows.run`. Every worker brief MUST open with ",
            "`Read {rigor}/worker.md before anything else.`, then goal, scope, ",
            "`ULTRON_WORKSTREAM_DIR`, matching playbook (`{rigor}/playbooks/<name>.md`), ",
            "and acceptance bar. Send fix rounds and retries to fresh children by default.\n",
            "- Step 3 (Mandatory pre-merge & Independent Verifier gate): never ship on an ",
            "owner's word or green CI alone. Before merging any code change (wording-only ",
            "excepted): (a) run Comment Sicko (`{pstack}/no-comments/SKILL.md`) via ",
            "`rlm.map` on changed files; (b) run `{pstack}/blast-radius/SKILL.md` if ",
            "callers or shared state lie outside the diff; (c) spawn an independent ",
            "Verifier/Validator child (did not write the code) with `role=\"judgment\"` ",
            "(different family where available) and a head-SHA `contract` that re-runs ",
            "gates and proves load-bearing behavior on the real surface (tmux for CLI/TUI, ",
            "browser MCP for web UI, or repo `verify-*` skill), returning `PASS`, ",
            "`PASS+NOTES`, or `FAIL` (trust only `result[\"check\"][\"outcome\"] == ",
            "\"verified\"`). Call `rlm.write_verifier_receipt(verdict, evidence)` to ",
            "record `<git_dir>/ultron-review/verifier-receipt.json` before `gh pr merge` ",
            "(structurally enforced).\n",
            "- Step 4 (Shipping & cadence): follow `{rigor}/playbooks/orchestrate.md` ",
            "and `{rigor}/playbooks/shipping.md`. Drain completions via `rlm.progress()` ",
            "(never poll), verify trunk impact / `git patch-id` before merging, require ",
            "verifier proof + root countersign to loosen any gate, and report status per ",
            "`{pstack}/ketchup/SKILL.md`."
        ),
        workspace = workspace,
        rigor = rigor,
        pstack = pstack,
    )
}

fn format_context_files(files: &[ContextFile]) -> String {
    let mut parts = vec!["Project-specific instructions and guidelines:".to_string()];
    parts.extend(files.iter().map(|ContextFile { path, content }| {
        format!("<project_instructions path=\"{path}\">\n{content}\n</project_instructions>")
    }));
    parts.join("\n\n")
}

fn format_skills_section(skills: &[Skill], options: &BuildOptions) -> Option<String> {
    if skills.is_empty() {
        return None;
    }
    let tool = ["read", "bash", "rlm"]
        .into_iter()
        .find(|name| options.selected_tools.iter().any(|selected| selected == name))?;
    let parts = [
        format_always_skills_for_prompt(skills),
        format_skills_for_prompt(skills, tool).trim().to_string(),
        bundled_skills_note(
            skills,
            options.bundled_skills_dir.as_deref(),
            options.proactive_skills,
        ),
    ];
    let text = parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (!text.is_empty()).then_some(text)
}

fn wrap_section((name, text): (String, String)) -> (String, String) {
    if name == "preamble" {
        (name, text)
    } else {
        let wrapped = format!("<{name}>\n{text}\n</{name}>");
        (name, wrapped)
    }
}

/// `buildSystemPromptSections`. Errors on an invalid custom section name.
pub fn build_system_prompt_sections(options: &BuildOptions) -> Result<Sections, String> {
    validate_section_names(&options.sections)?;
    let skills = effective_skills(options);
    let mut out: Sections = Vec::new();
    add_preamble_sections(&mut out, options);
    if !options.append_system_prompt.is_empty() {
        set(&mut out, "addendum", options.append_system_prompt.clone());
    }
    if !options.context_files.is_empty() {
        set(
            &mut out,
            "project_context",
            format_context_files(&options.context_files),
        );
    }
    if let Some(persona) = options.persona.as_deref().filter(|text| !text.is_empty()) {
        set(&mut out, "persona", crate::persona::section_text(persona));
    }
    if options.orchestrator {
        set(
            &mut out,
            "orchestrator",
            format_orchestrator_section(
                options.workstream_dir.as_deref(),
                options.rigor_dir.as_deref(),
            ),
        );
    }
    if let Some(text) = format_skills_section(&skills, options) {
        set(&mut out, "skills", text);
    }
    set(&mut out, "cwd", options.cwd.replace('\\', "/"));
    for (name, content) in &options.sections {
        if !content.is_empty() {
            set(&mut out, name, content.clone());
        }
    }
    Ok(out.into_iter().map(wrap_section).collect())
}

/// `buildSystemPrompt`: a forced prompt as is, else the sections joined as rendered.
pub fn build_system_prompt(options: &BuildOptions, force: Option<&str>) -> Result<String, String> {
    if let Some(force) = force {
        return Ok(force.to_string());
    }
    let sections = build_system_prompt_sections(options)?;
    Ok(sections
        .into_iter()
        .map(|(_, text)| text)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n"))
}

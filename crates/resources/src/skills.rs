//! Skills: discovery (with `.gitignore`/`.ignore`/`.fdignore` rules), frontmatter validation,
//! always-on skills and their system prompt listing (`core/skills.ts`).

use crate::Diagnostic;
use crate::frontmatter;
use crate::ignore::{Ignore, add_ignore_rules};
use crate::paths::{canonicalize, resolve_path};
use jsrt::path::{basename, dirname, relative, resolve};
use std::collections::HashSet;
use std::fs;
use ultron_json::JsonValue;

const MAX_NAME_LENGTH: usize = 64;
const MAX_DESCRIPTION_LENGTH: usize = 1024;
/// Most characters of always-on skill text in one system prompt.
pub const ALWAYS_SKILLS_MAX_CHARS: usize = 24_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub file_path: String,
    pub base_dir: String,
    /// "user", "project", "path" or another source id.
    pub source: String,
    pub disable_model_invocation: bool,
    /// The skill body when `alwaysSkills` puts it in every system prompt.
    pub always_on_content: Option<String>,
}

#[derive(Debug, Default)]
pub struct LoadSkillsResult {
    pub skills: Vec<Skill>,
    pub diagnostics: Vec<Diagnostic>,
}

fn validate_name(name: &str) -> Vec<String> {
    let mut errors = Vec::new();
    if jsrt::utf16::len(name) > MAX_NAME_LENGTH {
        errors.push(format!(
            "name exceeds {MAX_NAME_LENGTH} characters ({})",
            jsrt::utf16::len(name)
        ));
    }
    let valid_chars = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if !valid_chars {
        errors.push(
            "name contains invalid characters (must be lowercase a-z, 0-9, hyphens only)"
                .to_string(),
        );
    }
    if name.starts_with('-') || name.ends_with('-') {
        errors.push("name must not start or end with a hyphen".to_string());
    }
    if name.contains("--") {
        errors.push("name must not contain consecutive hyphens".to_string());
    }
    errors
}

fn validate_description(description: Option<&str>) -> Vec<String> {
    match description {
        Some(text) if !text.trim().is_empty() => {
            if jsrt::utf16::len(text) > MAX_DESCRIPTION_LENGTH {
                vec![format!(
                    "description exceeds {MAX_DESCRIPTION_LENGTH} characters ({})",
                    jsrt::utf16::len(text)
                )]
            } else {
                vec![]
            }
        }
        _ => vec!["description is required".to_string()],
    }
}

fn load_skill_from_file(file_path: &str, source: &str) -> (Option<Skill>, Vec<Diagnostic>) {
    let mut diagnostics = Vec::new();
    let declared = basename(file_path) == "SKILL.md";
    let raw = match fs::read_to_string(file_path) {
        Ok(raw) => raw,
        Err(error) => {
            diagnostics.push(Diagnostic::warning(error.to_string(), Some(file_path)));
            return (None, diagnostics);
        }
    };
    let fm = match frontmatter::parse(&raw) {
        Ok(parsed) => parsed.frontmatter,
        Err(message) => {
            if declared {
                diagnostics.push(Diagnostic::warning(message, Some(file_path)));
            }
            return (None, diagnostics);
        }
    };
    let description = frontmatter::string_field(&fm, "description");
    let has_description = description.is_some_and(|desc| !desc.trim().is_empty());
    if !declared && !has_description {
        return (None, diagnostics);
    }
    let skill_dir = dirname(file_path);
    for error in validate_description(description) {
        diagnostics.push(Diagnostic::warning(error, Some(file_path)));
    }
    let name = match frontmatter::string_field(&fm, "name") {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => basename(&skill_dir).to_string(),
    };
    for error in validate_name(&name) {
        diagnostics.push(Diagnostic::warning(error, Some(file_path)));
    }
    let Some(description) = description.filter(|_| has_description) else {
        return (None, diagnostics);
    };
    let disable = fm.get("disable-model-invocation") == Some(&JsonValue::Bool(true));
    let skill = Skill {
        name,
        description: description.to_string(),
        file_path: file_path.to_string(),
        base_dir: skill_dir,
        source: source.to_string(),
        disable_model_invocation: disable,
        always_on_content: None,
    };
    (Some(skill), diagnostics)
}

/// Directory entries sorted by name, as Node's `readdirSync` (libuv scandir) returns them.
fn sorted_entries(dir: &str) -> Vec<(String, fs::FileType)> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(String, fs::FileType)> = read
        .filter_map(Result::ok)
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.file_type().ok()?)))
        .collect();
    entries.sort_by(|lhs, rhs| lhs.0.as_bytes().cmp(rhs.0.as_bytes()));
    entries
}

/// (is_dir, is_file), following symlinks; `None` for a broken link.
fn kind(path: &str, file_type: &fs::FileType) -> Option<(bool, bool)> {
    if file_type.is_symlink() {
        let meta = fs::metadata(path).ok()?;
        return Some((meta.is_dir(), meta.is_file()));
    }
    Some((file_type.is_dir(), file_type.is_file()))
}

/// Load skills from a directory: a dir with SKILL.md is a skill root (no recursion); otherwise
/// direct `.md` children of the top directory are skills, and subdirectories are searched.
pub fn load_skills_from_dir(dir: &str, source: &str) -> LoadSkillsResult {
    load_dir(dir, source, true)
}

fn load_dir(dir: &str, source: &str, include_root_files: bool) -> LoadSkillsResult {
    load_dir_with(dir, source, include_root_files, &mut Ignore::new(), dir)
}

fn load_declared_skill(
    dir: &str,
    entries: &[(String, fs::FileType)],
    source: &str,
    ignore: &Ignore,
    root: &str,
) -> Option<LoadSkillsResult> {
    let (name, file_type) = entries.iter().find(|(name, _)| name == "SKILL.md")?;
    let full = jsrt::path::join(&[dir, name]);
    if !kind(&full, file_type).is_some_and(|(_, is_file)| is_file)
        || ignore.ignores(&relative(root, &full))
    {
        return None;
    }
    let (skill, diagnostics) = load_skill_from_file(&full, source);
    Some(LoadSkillsResult {
        skills: skill.into_iter().collect(),
        diagnostics,
    })
}

fn is_ignored_entry(ignore: &Ignore, root: &str, full: &str, is_dir: bool) -> bool {
    let rel = relative(root, full);
    ignore.ignores(&if is_dir { format!("{rel}/") } else { rel })
}

fn is_root_skill_file(name: &str, is_file: bool, include_root_files: bool) -> bool {
    is_file && include_root_files && name.ends_with(".md")
}

struct SkillWalk<'a> {
    source: &'a str,
    ignore: &'a mut Ignore,
    root: &'a str,
}

impl SkillWalk<'_> {
    fn load_dir(&mut self, dir: &str, include_root_files: bool) -> LoadSkillsResult {
        let mut result = LoadSkillsResult::default();
        if !std::path::Path::new(dir).exists() {
            return result;
        }
        add_ignore_rules(self.ignore, dir, self.root);
        let entries = sorted_entries(dir);
        if let Some(declared) =
            load_declared_skill(dir, &entries, self.source, self.ignore, self.root)
        {
            return declared;
        }
        for (name, file_type) in &entries {
            self.load_entry(dir, name, file_type, include_root_files, &mut result);
        }
        result
    }

    fn load_entry(
        &mut self,
        dir: &str,
        name: &str,
        file_type: &fs::FileType,
        include_root_files: bool,
        result: &mut LoadSkillsResult,
    ) {
        if name.starts_with('.') || name == "node_modules" {
            return;
        }
        let full = jsrt::path::join(&[dir, name]);
        let Some((is_dir, is_file)) = kind(&full, file_type) else {
            return;
        };
        if is_ignored_entry(self.ignore, self.root, &full, is_dir) {
            return;
        }
        if is_dir {
            let sub = self.load_dir(&full, false);
            result.skills.extend(sub.skills);
            result.diagnostics.extend(sub.diagnostics);
            return;
        }
        if is_root_skill_file(name, is_file, include_root_files) {
            let (skill, diagnostics) = load_skill_from_file(&full, self.source);
            result.skills.extend(skill);
            result.diagnostics.extend(diagnostics);
        }
    }
}

fn load_dir_with(
    dir: &str,
    source: &str,
    include_root_files: bool,
    ignore: &mut Ignore,
    root: &str,
) -> LoadSkillsResult {
    SkillWalk {
        source,
        ignore,
        root,
    }
    .load_dir(dir, include_root_files)
}

/// Options of `loadSkills`.
pub struct LoadSkillsOptions<'a> {
    pub cwd: &'a str,
    pub agent_dir: &'a str,
    /// What a leading `~` names.
    pub home: &'a str,
    pub skill_paths: &'a [String],
    pub include_defaults: bool,
}

#[derive(Default)]
struct SkillCollector {
    skills: Vec<Skill>,
    real_paths: HashSet<String>,
    diagnostics: Vec<Diagnostic>,
    collisions: Vec<Diagnostic>,
}

impl SkillCollector {
    fn add(&mut self, result: LoadSkillsResult) {
        self.diagnostics.extend(result.diagnostics);
        for skill in result.skills {
            self.add_one(skill);
        }
    }

    fn add_one(&mut self, skill: Skill) {
        let real = canonicalize(&skill.file_path);
        if self.real_paths.contains(&real) {
            return;
        }
        if let Some(existing) = self.skills.iter().find(|item| item.name == skill.name) {
            let pair = (existing.file_path.clone(), skill.file_path.clone());
            self.collisions.push(Diagnostic {
                kind: "collision",
                message: format!("name \"{}\" collision", skill.name),
                path: Some(skill.file_path),
                collision: Some(pair),
            });
            return;
        }
        self.real_paths.insert(real);
        self.skills.push(skill);
    }

    fn load_explicit(&mut self, path: &str, source: &str) {
        let Ok(meta) = fs::metadata(path) else {
            self.diagnostics
                .push(Diagnostic::warning("skill path does not exist", Some(path)));
            return;
        };
        if meta.is_dir() {
            self.add(load_dir(path, source, true));
        } else if meta.is_file() && path.ends_with(".md") {
            let (skill, found) = load_skill_from_file(path, source);
            self.add(LoadSkillsResult {
                skills: skill.into_iter().collect(),
                diagnostics: found,
            });
        } else {
            self.diagnostics.push(Diagnostic::warning(
                "skill path is not a markdown file",
                Some(path),
            ));
        }
    }

    fn finish(mut self) -> LoadSkillsResult {
        self.diagnostics.extend(self.collisions);
        LoadSkillsResult {
            skills: self.skills,
            diagnostics: self.diagnostics,
        }
    }
}

fn is_under(target: &str, root: &str) -> bool {
    target == root || target.starts_with(&format!("{root}/"))
}

fn explicit_skill_source(
    path: &str,
    user_dir: &str,
    project_dir: &str,
    include_defaults: bool,
) -> &'static str {
    if include_defaults {
        return "path";
    }
    if is_under(path, user_dir) {
        "user"
    } else if is_under(path, project_dir) {
        "project"
    } else {
        "path"
    }
}

/// Load skills from the agent dir, the project's `.pi/skills` and explicit paths; first wins.
pub fn load_skills(options: &LoadSkillsOptions) -> LoadSkillsResult {
    let cwd = resolve_path(options.cwd, "/", options.home, false);
    let agent_dir = resolve_path(options.agent_dir, &cwd, options.home, false);
    let user_dir = jsrt::path::join(&[&agent_dir, "skills"]);
    let project_dir = resolve(&cwd, &format!("{}/skills", config::paths::CONFIG_DIR_NAME));

    let mut collector = SkillCollector::default();
    if options.include_defaults {
        collector.add(load_dir(&user_dir, "user", true));
        collector.add(load_dir(&project_dir, "project", true));
    }
    for raw in options.skill_paths {
        let path = resolve_path(raw, &cwd, options.home, true);
        let source =
            explicit_skill_source(&path, &user_dir, &project_dir, options.include_defaults);
        collector.load_explicit(&path, source);
    }
    collector.finish()
}

/// Mark the named skills always-on (body read once), in order, up to `ALWAYS_SKILLS_MAX_CHARS`.
pub fn apply_always_skills(skills: &mut [Skill], names: &[String]) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let mut used = 0;
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(name) {
            continue;
        }
        let Some(skill) = skills.iter_mut().find(|item| &item.name == name) else {
            diagnostics.push(Diagnostic::warning(
                format!("alwaysSkills: no skill named \"{name}\" is loaded"),
                None,
            ));
            continue;
        };
        let body = fs::read_to_string(&skill.file_path)
            .map_err(|err| err.to_string())
            .and_then(|raw| frontmatter::strip(&raw));
        let body = match body {
            Ok(body) => body.trim().to_string(),
            Err(reason) => {
                diagnostics.push(Diagnostic::warning(
                    format!("alwaysSkills: cannot read {name}: {reason}"),
                    Some(&skill.file_path),
                ));
                continue;
            }
        };
        let len = jsrt::utf16::len(&body);
        if used + len > ALWAYS_SKILLS_MAX_CHARS {
            let msg = format!(
                concat!(
                    "alwaysSkills: {name} ({len} chars) would pass the ",
                    "{limit}-char limit for always-on skills; it stays a listed skill"
                ),
                name = name,
                len = len,
                limit = ALWAYS_SKILLS_MAX_CHARS,
            );
            diagnostics.push(Diagnostic::warning(msg, Some(&skill.file_path)));
            continue;
        }
        used += len;
        skill.always_on_content = Some(body);
    }
    diagnostics
}

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The always-on skills' full text for the system prompt, or "" when none is set.
pub fn format_always_skills_for_prompt(skills: &[Skill]) -> String {
    let always: Vec<String> = skills
        .iter()
        .filter_map(|skill| {
            let content = skill.always_on_content.as_ref()?;
            Some(format!(
                "<skill name=\"{}\" location=\"{}\">\n\
                 References are relative to {}.\n\n{content}\n</skill>",
                escape_xml(&skill.name),
                escape_xml(&skill.file_path),
                escape_xml(&skill.base_dir)
            ))
        })
        .collect();
    if always.is_empty() {
        return String::new();
    }
    let intro = concat!(
        "Always-on skills: the user set these to apply to every task. ",
        "Follow them without being asked; their text is below, so do not read their files."
    );
    let mut parts = vec![intro.to_string()];
    parts.extend(always);
    parts.join("\n\n")
}

/// The `<available_skills>` listing; `file_read_tool` is "read", "bash" or "rlm".
pub fn format_skills_for_prompt(skills: &[Skill], file_read_tool: &str) -> String {
    let visible: Vec<&Skill> = skills
        .iter()
        .filter(|item| !item.disable_model_invocation && item.always_on_content.is_none())
        .collect();
    if visible.is_empty() {
        return String::new();
    }
    let how = match file_read_tool {
        "read" => {
            "Use the read tool to load a skill's file when the task matches its description."
        }
        "rlm" => concat!(
            "Load a skill's file in the rlm tool (`print(Path(location).read_text())`) ",
            "when the task matches its description."
        ),
        _ => "Use bash to load a skill's file when the task matches its description.",
    };
    let resolve_note = concat!(
        "When a skill file references a relative path, resolve it against the skill directory ",
        "(parent of SKILL.md / dirname of the path) and use that absolute path in tool commands."
    );
    let mut lines = vec![
        "\n\nThe following skills provide specialized instructions for specific tasks.".to_string(),
        how.to_string(),
        resolve_note.to_string(),
        String::new(),
        "<available_skills>".to_string(),
    ];
    for skill in visible {
        lines.push("  <skill>".to_string());
        lines.push(format!("    <name>{}</name>", escape_xml(&skill.name)));
        let desc = if skill.description.chars().count() > 200 {
            short_purpose(&skill.description, 200)
        } else {
            skill.description.clone()
        };
        lines.push(format!("    <description>{}</description>", escape_xml(&desc)));
        lines.push(format!(
            "    <location>{}</location>",
            escape_xml(&skill.file_path)
        ));
        lines.push("  </skill>".to_string());
    }
    lines.push("</available_skills>".to_string());
    lines.join("\n")
}

/// The first sentence of a description, at most `max` characters.
fn short_purpose(description: &str, max: usize) -> String {
    let flat = jsrt::string::flatten(description);
    let sentence = match flat.find(". ") {
        Some(idx) => &flat[..=idx],
        None => flat.as_str(),
    };
    if sentence.chars().count() > max {
        format!(
            "{}…",
            sentence.chars().take(max - 1).collect::<String>().trim_end()
        )
    } else {
        sentence.to_string()
    }
}

fn is_hidden_bundled(skill: &Skill, prefix: &str) -> bool {
    skill.disable_model_invocation
        && skill.always_on_content.is_none()
        && skill.file_path.starts_with(prefix)
}

fn bundled_header(bundled: &str, proactive: bool) -> String {
    let guidance = if proactive {
        concat!(
            "Use them on your own: when a task fits one, read it and follow it without ",
            "being asked, and say which in one line."
        )
    } else {
        concat!(
            "Read one only when the user asks for it or the task plainly calls for that ",
            "workflow; ordinary coding needs none."
        )
    };
    format!(
        concat!(
            "Bundled skills in {bundled} (<source>/<name>/SKILL.md). {guidance} ",
            "The principles pstack's skills cite are pstack/principle-<name>/SKILL.md."
        ),
        bundled = bundled,
        guidance = guidance,
    )
}

fn bundled_principles_line(skills: &[Skill], prefix: &str) -> Option<String> {
    if skills
        .iter()
        .any(|item| item.name == "situational-principles" && item.always_on_content.is_some())
    {
        return None;
    }
    let principles: Vec<&str> = skills
        .iter()
        .filter(|item| is_hidden_bundled(item, prefix))
        .filter_map(|item| item.name.strip_prefix("principle-"))
        .collect();
    (!principles.is_empty()).then(|| format!("pstack principles: {}", principles.join(", ")))
}

/// Index of bundled skills that are loaded but hidden from the listing; "" when none.
pub fn bundled_skills_note(skills: &[Skill], bundled: Option<&str>, proactive: bool) -> String {
    let Some(bundled) = bundled else {
        return String::new();
    };
    let prefix = format!("{bundled}/");
    let listed: Vec<String> = skills
        .iter()
        .filter(|item| is_hidden_bundled(item, &prefix) && !item.name.starts_with("principle-"))
        .map(|item| {
            format!(
                "- {}: {}",
                relative(bundled, &dirname(&item.file_path)),
                short_purpose(&item.description, 80)
            )
        })
        .collect();
    if listed.is_empty() {
        return String::new();
    }
    let mut lines = vec![bundled_header(bundled, proactive)];
    lines.extend(listed);
    if proactive && let Some(line) = bundled_principles_line(skills, &prefix) {
        lines.push(line);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(name: &str, description: &str) -> Skill {
        Skill {
            name: name.into(),
            description: description.into(),
            file_path: format!("/tmp/{name}/SKILL.md"),
            base_dir: format!("/tmp/{name}"),
            source: "user".into(),
            disable_model_invocation: false,
            always_on_content: None,
        }
    }

    #[test]
    fn skills_trim_only_long_descriptions() {
        let short = "Short skill. Two sentences.";
        let long = format!(
            "First sentence explains the purpose. {}",
            "Extra detail that bloats the prompt. ".repeat(10)
        );
        let out = format_skills_for_prompt(
            &[skill("short", short), skill("long", &long)],
            "read",
        );
        assert!(out.contains(&format!("<description>{short}</description>")));
        assert!(out.contains("<description>First sentence explains the purpose.</description>"));
    }
}

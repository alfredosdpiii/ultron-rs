//! Prompt templates: `/name args` expansion from markdown files (`core/prompt-templates.ts`).

use crate::paths::resolve_path;
use crate::{Diagnostic, frontmatter};
use config::paths::CONFIG_DIR_NAME;
use jsrt::path::{basename, resolve};
use std::fs;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptTemplate {
    pub name: String,
    pub description: String,
    pub argument_hint: Option<String>,
    pub content: String,
    /// "user", "project" or "path".
    pub scope: &'static str,
    pub file_path: String,
}

#[derive(Debug, Default)]
pub struct LoadPromptTemplatesResult {
    pub templates: Vec<PromptTemplate>,
    pub diagnostics: Vec<Diagnostic>,
}

fn push_unquoted_char(
    ch: char,
    quote: &mut Option<char>,
    current: &mut String,
    out: &mut Vec<String>,
) {
    if ch == '"' || ch == '\'' {
        *quote = Some(ch);
    } else if jsrt::string::is_space(ch) {
        if !current.is_empty() {
            out.push(std::mem::take(current));
        }
    } else {
        current.push(ch);
    }
}

/// Split arguments bash-style: whitespace separates, single or double quotes group.
pub fn parse_command_args(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in args.chars() {
        match quote {
            Some(active) if ch == active => quote = None,
            Some(_) => current.push(ch),
            None => push_unquoted_char(ch, &mut quote, &mut current, &mut out),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn digits(text: &str) -> usize {
    text.bytes().take_while(u8::is_ascii_digit).count()
}

/// JS `parseInt` of a digit run, saturating (an index past any argument list).
fn number(text: &str) -> usize {
    text.parse().unwrap_or(usize::MAX)
}

fn arg_at(args: &[String], index: usize) -> Option<String> {
    index.checked_sub(1).and_then(|idx| args.get(idx)).cloned()
}

fn default_target(inner: &str) -> Option<&str> {
    match digits(inner) {
        0 if inner.starts_with("ARGUMENTS") => Some("ARGUMENTS"),
        0 if inner.starts_with('@') => Some("@"),
        0 => None,
        count => Some(&inner[..count]),
    }
}

fn braced_default(inner: &str, args: &[String], all: &str) -> Option<(usize, String)> {
    let target = default_target(inner)?;
    let rest = inner[target.len()..].strip_prefix(":-")?;
    let end = rest.find('}')?;
    let value = if target == "@" || target == "ARGUMENTS" {
        Some(all.to_string())
    } else {
        arg_at(args, number(target))
    };
    let replacement = value
        .filter(|val| !val.is_empty())
        .unwrap_or_else(|| rest[..end].to_string());
    Some((2 + target.len() + 2 + end + 1, replacement))
}

fn slice_length(after: &str) -> Option<(Option<usize>, usize)> {
    if let Some(rest) = after.strip_prefix(':') {
        let len_digits = digits(rest);
        if len_digits > 0 && rest[len_digits..].starts_with('}') {
            return Some((Some(number(&rest[..len_digits])), 1 + len_digits));
        }
        return None;
    }
    after.starts_with('}').then_some((None, 0))
}

fn braced_slice(inner: &str, args: &[String]) -> Option<(usize, String)> {
    let rest = inner.strip_prefix("@:")?;
    let count = digits(rest);
    if count == 0 {
        return None;
    }
    let start = number(&rest[..count]).saturating_sub(1);
    let (length, used) = slice_length(&rest[count..])?;
    let end = args
        .len()
        .min(length.map_or(usize::MAX, |len| start.saturating_add(len)));
    let slice = args.get(start..end.max(start)).unwrap_or(&[]);
    Some((2 + 2 + count + used + 1, slice.join(" ")))
}

/// One placeholder at the start of `text` (which begins with `$`): (bytes consumed, replacement).
fn placeholder(text: &str, args: &[String], all: &str) -> Option<(usize, String)> {
    if let Some(inner) = text.strip_prefix("${") {
        return braced_default(inner, args, all).or_else(|| braced_slice(inner, args));
    }
    let rest = &text[1..];
    if rest.starts_with("ARGUMENTS") {
        return Some((1 + 9, all.to_string()));
    }
    if rest.starts_with('@') {
        return Some((2, all.to_string()));
    }
    match digits(rest) {
        0 => None,
        count => Some((1 + count, arg_at(args, number(&rest[..count])).unwrap_or_default())),
    }
}

/// Replace `$1`, `$@`, `$ARGUMENTS`, `${N:-default}`, `${@:-default}`, `${@:N}`, `${@:N:L}`.
pub fn substitute_args(content: &str, args: &[String]) -> String {
    let all = args.join(" ");
    let mut out = String::new();
    let mut pos = 0;
    while let Some(offset) = content[pos..].find('$') {
        let at = pos + offset;
        out.push_str(&content[pos..at]);
        match placeholder(&content[at..], args, &all) {
            Some((used, replacement)) => {
                out.push_str(&replacement);
                pos = at + used;
            }
            None => {
                out.push('$');
                pos = at + 1;
            }
        }
    }
    out.push_str(&content[pos..]);
    out
}

fn load_file(path: &str, scope: &'static str) -> (Option<PromptTemplate>, Vec<Diagnostic>) {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) => return (None, vec![Diagnostic::warning(error.to_string(), Some(path))]),
    };
    let parsed = match frontmatter::parse(&raw) {
        Ok(parsed) => parsed,
        Err(message) => return (None, vec![Diagnostic::warning(message, Some(path))]),
    };

    let file = basename(path);
    let name = file.strip_suffix(".md").unwrap_or(file).to_string();
    let mut description = frontmatter::string_field(&parsed.frontmatter, "description")
        .unwrap_or("")
        .to_string();

    if description.is_empty()
        && let Some(first) = parsed
            .body
            .split('\n')
            .find(|line| !jsrt::string::trim(line).is_empty())
    {
        description = first.chars().take(60).collect();
        if first.chars().count() > 60 {
            description.push_str("...");
        }
    }

    let argument_hint = frontmatter::string_field(&parsed.frontmatter, "argument-hint")
        .filter(|hint| !hint.is_empty())
        .map(String::from);
    let template = PromptTemplate {
        name,
        description,
        argument_hint,
        content: parsed.body,
        scope,
        file_path: path.to_string(),
    };
    (Some(template), Vec::new())
}

fn load_dir(
    dir: &str,
    scope_of: &dyn Fn(&str) -> &'static str,
    result: &mut LoadPromptTemplatesResult,
) {
    let Ok(read) = fs::read_dir(dir) else { return };
    let mut names: Vec<String> = read
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort_by(|lhs, rhs| lhs.as_bytes().cmp(rhs.as_bytes()));
    for name in names {
        let full = jsrt::path::join(&[dir, &name]);
        if name.ends_with(".md") && fs::metadata(&full).is_ok_and(|meta| meta.is_file()) {
            let (template, diagnostics) = load_file(&full, scope_of(&full));
            result.templates.extend(template);
            result.diagnostics.extend(diagnostics);
        }
    }
}

/// Load templates from `agent_dir/prompts`, `cwd/.pi/prompts` and explicit paths (`~` = `home`).
pub fn load_prompt_templates(
    cwd: &str,
    agent_dir: &str,
    home: &str,
    prompt_paths: &[String],
    include_defaults: bool,
) -> LoadPromptTemplatesResult {
    let cwd = resolve_path(cwd, "/", home, false);
    let agent_dir = resolve_path(agent_dir, &cwd, home, false);
    let global = jsrt::path::join(&[&agent_dir, "prompts"]);
    let project = resolve(&cwd, &format!("{CONFIG_DIR_NAME}/prompts"));
    let under =
        |target: &str, root: &str| target == root || target.starts_with(&format!("{root}/"));
    let scope_of = |path: &str| -> &'static str {
        if under(path, &global) {
            "user"
        } else if under(path, &project) {
            "project"
        } else {
            "path"
        }
    };
    let mut result = LoadPromptTemplatesResult::default();
    if include_defaults {
        load_dir(&global, &scope_of, &mut result);
        load_dir(&project, &scope_of, &mut result);
    }
    for raw in prompt_paths {
        let path = resolve_path(raw, &cwd, home, true);
        let Ok(meta) = fs::metadata(&path) else { continue };
        if meta.is_dir() {
            load_dir(&path, &scope_of, &mut result);
        } else if meta.is_file() && path.ends_with(".md") {
            let (template, diagnostics) = load_file(&path, scope_of(&path));
            result.templates.extend(template);
            result.diagnostics.extend(diagnostics);
        }
    }
    result
}

/// Expand `/name args` when `name` is a loaded template; any other text is returned unchanged.
pub fn expand_prompt_template(text: &str, templates: &[PromptTemplate]) -> String {
    let Some(rest) = text.strip_prefix('/') else {
        return text.to_string();
    };
    let name_len = rest.find(jsrt::string::is_space).unwrap_or(rest.len());
    if name_len == 0 {
        return text.to_string();
    }
    let (name, args) = rest.split_at(name_len);
    match templates.iter().find(|tpl| tpl.name == name) {
        Some(template) => substitute_args(
            &template.content,
            &parse_command_args(args.trim_start_matches(jsrt::string::is_space)),
        ),
        None => text.to_string(),
    }
}

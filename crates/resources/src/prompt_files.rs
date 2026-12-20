//! SYSTEM.md / APPEND_SYSTEM.md discovery and prompt inputs
//! (`DefaultResourceLoader` in `core/resource-loader.ts`).

use crate::paths::{resolve_path, strip_bom};
use config::paths::CONFIG_DIR_NAME;
use std::fs;
use std::path::Path;

/// A prompt input is a file path when that file exists (relative to process cwd), else literal.
/// An unreadable file falls back to the input text.
pub fn resolve_prompt_input(input: Option<&str>) -> Option<String> {
    let input = input.filter(|text| !text.is_empty())?;
    if Path::new(input).exists() {
        let resolved = fs::read_to_string(input)
            .map_or_else(|_| input.to_string(), |text| strip_bom(&text).to_string());
        return Some(resolved);
    }
    Some(input.to_string())
}

/// `<cwd>/.pi/<name>` when the project is trusted and it exists, else `<agent_dir>/<name>`.
fn discover(cwd: &str, agent_dir: &str, name: &str, project_trusted: bool) -> Option<String> {
    let project = jsrt::path::join(&[cwd, CONFIG_DIR_NAME, name]);
    if project_trusted && Path::new(&project).exists() {
        return Some(project);
    }
    let global = jsrt::path::join(&[agent_dir, name]);
    Path::new(&global).exists().then_some(global)
}

/// The resolved base system prompt and append prompts, with the source paths that exist.
#[derive(Debug, PartialEq, Eq)]
pub struct PromptFiles {
    pub system_prompt: Option<String>,
    pub system_prompt_source: Option<String>,
    pub append_system_prompt: Vec<String>,
    pub append_sources: Vec<String>,
}

/// Explicit inputs win; otherwise SYSTEM.md and APPEND_SYSTEM.md are discovered.
pub fn load_prompt_files(
    cwd: &str,
    agent_dir: &str,
    home: &str,
    project_trusted: bool,
    system_prompt: Option<&str>,
    append_system_prompt: Option<&[String]>,
) -> PromptFiles {
    let discovered = discover(cwd, agent_dir, "SYSTEM.md", project_trusted);
    let source = system_prompt.map(String::from).or(discovered);
    let appends: Vec<String> = match append_system_prompt {
        Some(list) => list.to_vec(),
        None => discover(cwd, agent_dir, "APPEND_SYSTEM.md", project_trusted)
            .into_iter()
            .collect(),
    };
    let cwd_now = process_cwd();
    let existing = |path: &String| {
        Path::new(path)
            .exists()
            .then(|| resolve_path(path, &cwd_now, home, false))
    };
    PromptFiles {
        system_prompt: resolve_prompt_input(source.as_deref()),
        system_prompt_source: source.as_ref().and_then(existing),
        append_system_prompt: appends
            .iter()
            .filter_map(|item| resolve_prompt_input(Some(item)))
            .collect(),
        append_sources: appends.iter().filter_map(existing).collect(),
    }
}

fn process_cwd() -> String {
    std::env::current_dir()
        .map_or_else(|_| "/".to_string(), |dir| dir.to_string_lossy().into_owned())
}

use super::protocol::{
    DEFAULT_MAX_LIST_ENTRIES, DEFAULT_MAX_READ_BYTES, DEFAULT_MAX_SEARCH_MATCHES, ListFilesEntry, MachineError,
    MachineSearchMatch, StatEntry,
};
use regex::Regex;
use roam_core::machine::{ProtectedPaths, normalize_lexical_path, resolve_best_effort};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// Resolves a client path relative to `root`, refusing any path inside `protected` (including
/// symlink escapes and `..` traversal).
pub fn resolve_safe_path(root: &Path, protected: &ProtectedPaths, raw: &str) -> Result<PathBuf, MachineError> {
    if raw.contains('\0') {
        return Err(MachineError::InvalidRequest {
            message: "path contains NUL byte".to_owned(),
        });
    }
    let req_path = Path::new(raw);
    let joined = if req_path.is_absolute() {
        req_path.to_path_buf()
    } else {
        root.join(req_path)
    };
    let lexical = normalize_lexical_path(&joined);
    if protected.is_protected(&lexical) {
        return Err(MachineError::ProtectedPath { path: raw.to_owned() });
    }
    let resolved = resolve_best_effort(&lexical);
    if protected.is_protected(&resolved) {
        return Err(MachineError::ProtectedPath { path: raw.to_owned() });
    }
    Ok(resolved)
}

#[derive(Clone, Debug, Default)]
struct IgnoreRules {
    patterns: Vec<String>,
}

impl IgnoreRules {
    fn from_dir(dir: &Path) -> Self {
        let mut patterns = vec![".git".to_owned()];
        if let Ok(text) = fs::read_to_string(dir.join(".gitignore")) {
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
                    continue;
                }
                patterns.push(trimmed.trim_end_matches('/').to_owned());
            }
        }
        Self { patterns }
    }

    fn is_ignored(&self, rel: &Path) -> bool {
        let rel_str = rel.to_string_lossy();
        for pat in &self.patterns {
            if matches_ignore_pattern(&rel_str, rel, pat) {
                return true;
            }
        }
        false
    }
}

fn matches_ignore_pattern(rel_str: &str, rel: &Path, pat: &str) -> bool {
    if let Some(ext) = pat.strip_prefix("*.") {
        return rel
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.ends_with(&format!(".{ext}")));
    }
    if rel_str == pat || rel_str.starts_with(&format!("{pat}/")) {
        return true;
    }
    rel.components()
        .any(|c| c.as_os_str().to_str().is_some_and(|seg| seg == pat))
}

pub fn stat_path(root: &Path, protected: &ProtectedPaths, raw: &str) -> Result<StatEntry, MachineError> {
    let target = resolve_safe_path(root, protected, raw)?;
    let meta = fs::symlink_metadata(&target).map_err(|err| map_fs_error(raw, &err))?;
    Ok(StatEntry {
        path: target.to_string_lossy().into_owned(),
        is_dir: meta.is_dir(),
        is_file: meta.is_file(),
        is_symlink: meta.file_type().is_symlink(),
        size: meta.len(),
    })
}

pub fn list_files(
    root: &Path,
    protected: &ProtectedPaths,
    raw: &str,
    max_entries: Option<usize>,
) -> Result<Vec<ListFilesEntry>, MachineError> {
    let base = resolve_safe_path(root, protected, raw)?;
    if !base.exists() {
        return Err(MachineError::NotFound {
            message: format!("directory not found: {raw}"),
        });
    }
    let rules = IgnoreRules::from_dir(&base);
    let limit = max_entries.unwrap_or(DEFAULT_MAX_LIST_ENTRIES);
    let mut entries = Vec::new();
    let walker = WalkDir::new(&base).follow_links(false).sort_by_file_name();
    for entry in walker.into_iter().filter_entry(|e| {
        if e.depth() == 0 {
            return true;
        }
        if protected.is_protected(e.path()) {
            return false;
        }
        e.path().strip_prefix(&base).map_or(true, |rel| !rules.is_ignored(rel))
    }) {
        let Ok(entry) = entry else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        if protected.is_protected(entry.path()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&base) else {
            continue;
        };
        let size = entry.metadata().map_or(0, |m| m.len());
        entries.push(ListFilesEntry {
            path: rel.to_string_lossy().into_owned(),
            is_dir: entry.file_type().is_dir(),
            size,
        });
        if entries.len() >= limit {
            break;
        }
    }
    Ok(entries)
}

pub fn read_file(
    root: &Path,
    protected: &ProtectedPaths,
    raw: &str,
    max_bytes: Option<usize>,
) -> Result<(String, bool), MachineError> {
    let target = resolve_safe_path(root, protected, raw)?;
    let limit = max_bytes.unwrap_or(DEFAULT_MAX_READ_BYTES);
    let file = fs::File::open(&target).map_err(|err| map_fs_error(raw, &err))?;
    let mut buf = Vec::new();
    file.take((limit + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| map_fs_error(raw, &err))?;
    let truncated = buf.len() > limit;
    if truncated {
        buf.truncate(limit);
    }
    let content = String::from_utf8_lossy(&buf).into_owned();
    Ok((content, truncated))
}

pub fn write_file(root: &Path, protected: &ProtectedPaths, raw: &str, content: &str) -> Result<usize, MachineError> {
    let target = resolve_safe_path(root, protected, raw)?;
    if let Some(parent) = target.parent() {
        if protected.is_protected(parent) {
            return Err(MachineError::ProtectedPath { path: raw.to_owned() });
        }
        fs::create_dir_all(parent).map_err(|err| map_fs_error(raw, &err))?;
    }
    fs::write(&target, content.as_bytes()).map_err(|err| map_fs_error(raw, &err))?;
    Ok(content.len())
}

pub fn search_files(
    root: &Path,
    protected: &ProtectedPaths,
    raw: &str,
    query: &str,
    is_regex: bool,
    max_matches: Option<usize>,
) -> Result<Vec<MachineSearchMatch>, MachineError> {
    if query.is_empty() {
        return Err(MachineError::InvalidRequest {
            message: "search query must not be empty".to_owned(),
        });
    }
    let base = resolve_safe_path(root, protected, raw)?;
    let pattern = if is_regex {
        query.to_owned()
    } else {
        regex::escape(query)
    };
    let re = Regex::new(&pattern).map_err(|err| MachineError::InvalidRequest {
        message: format!("invalid search regex: {err}"),
    })?;
    let limit = max_matches.unwrap_or(DEFAULT_MAX_SEARCH_MATCHES);
    let rules = IgnoreRules::from_dir(&base);
    let mut matches = Vec::new();
    for entry in WalkDir::new(&base).follow_links(false).sort_by_file_name() {
        let Ok(entry) = entry else {
            continue;
        };
        if !entry.file_type().is_file() || protected.is_protected(entry.path()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(&base) else {
            continue;
        };
        if rules.is_ignored(rel) {
            continue;
        }
        let Ok(text) = fs::read_to_string(entry.path()) else {
            continue;
        };
        collect_file_matches(&re, rel, &text, limit, &mut matches);
        if matches.len() >= limit {
            break;
        }
    }
    Ok(matches)
}

fn collect_file_matches(re: &Regex, rel: &Path, text: &str, limit: usize, out: &mut Vec<MachineSearchMatch>) {
    let rel_str = rel.to_string_lossy().into_owned();
    for (idx, line) in text.lines().enumerate() {
        if re.is_match(line) {
            out.push(MachineSearchMatch {
                path: rel_str.clone(),
                line_number: idx + 1,
                line: line.to_owned(),
            });
            if out.len() >= limit {
                break;
            }
        }
    }
}

fn map_fs_error(raw: &str, err: &std::io::Error) -> MachineError {
    if err.kind() == std::io::ErrorKind::NotFound {
        MachineError::NotFound {
            message: format!("{raw}: {err}"),
        }
    } else {
        MachineError::Io {
            message: format!("{raw}: {err}"),
        }
    }
}

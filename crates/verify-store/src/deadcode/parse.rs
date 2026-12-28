//! Parsers for dead-code tool output: every finding is keyed on its path relative to the repository root, so one
//! baseline serves every worktree and clone of the repository.

use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Component, Path};

pub(super) type Symbols = BTreeSet<String>;

fn join_relative(path: &Path) -> String {
    let parts: Vec<_> = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

/// `raw` relative to `repo_root` with `/` separators and no leading `./`. An absolute path outside the root is
/// returned unchanged.
pub fn relativize_path(raw: &str, repo_root: &Path) -> String {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return join_relative(path);
    }
    let roots = [
        std::fs::canonicalize(repo_root).ok(),
        std::path::absolute(repo_root).ok(),
        Some(repo_root.to_path_buf()),
    ];
    let candidates = [Some(path.to_path_buf()), std::fs::canonicalize(path).ok()];
    for candidate in candidates.iter().flatten() {
        for root in roots.iter().flatten() {
            if let Ok(rel) = candidate.strip_prefix(root) {
                return join_relative(rel);
            }
        }
    }
    raw.to_string()
}

/// A `cargo-machete` crate header: `name -- <manifest path>` or just a path.
fn relativize_crate(raw: &str, repo_root: &Path) -> String {
    match raw.split_once(" -- ") {
        Some((name, path)) => format!("{name} -- {}", relativize_path(path, repo_root)),
        None => relativize_path(raw, repo_root),
    }
}

/// `entry` of a baseline written before findings were keyed on relative paths, with its path made relative; `None`
/// when that path is absolute and lies outside `repo_root`.
pub(super) fn relativize_entry(entry: &str, repo_root: &Path) -> Option<String> {
    let mut colons = entry.match_indices(':').map(|(at, _)| at);
    let (Some(first), Some(second)) = (colons.next(), colons.next()) else {
        return Some(entry.to_string());
    };
    let start = second + 1;
    let end = match (&entry[..first], &entry[first + 1..second]) {
        ("knip", "file") => entry.len(),
        ("knip" | "ruff" | "skylos" | "machete" | "mix", kind) if kind != "unused-dep" => {
            colons.next().unwrap_or(entry.len())
        }
        _ => return Some(entry.to_string()),
    };
    let field = &entry[start..end];
    let rel = if entry.starts_with("machete:") {
        relativize_crate(field, repo_root)
    } else {
        relativize_path(field, repo_root)
    };
    let path_part = if entry.starts_with("machete:") {
        rel.split_once(" -- ").map_or(rel.as_str(), |(_, p)| p)
    } else {
        rel.as_str()
    };
    (!path_part.starts_with('/')).then(|| format!("{}{rel}{}", &entry[..start], &entry[end..]))
}

pub(super) fn relativize_xref_line(line: &str, repo_root: &Path) -> String {
    match line.split_once(':') {
        Some((path, rest)) => format!("{}:{rest}", relativize_path(path.trim(), repo_root)),
        None => line.to_string(),
    }
}

fn parse_doc(stdout: &str, what: &str, object: bool) -> Result<Value, String> {
    let doc: Value = serde_json::from_str(stdout).map_err(|err| format!("{what} output is not JSON: {err}"))?;
    if doc.is_object() == object && doc.is_array() != object {
        Ok(doc)
    } else {
        Err(format!(
            "{what} output is not a JSON {}",
            if object { "object" } else { "array" }
        ))
    }
}

fn str_field<'a>(item: &'a Value, key: &str, default: &'a str) -> &'a str {
    item[key].as_str().unwrap_or(default)
}

fn collect_knip_issue(issue: &Value, repo_root: &Path, syms: &mut Symbols) {
    let file = relativize_path(str_field(issue, "file", "<unknown>"), repo_root);
    for field in ["exports", "types", "dependencies", "devDependencies"] {
        let Some(items) = issue[field].as_array() else {
            continue;
        };
        for name in items.iter().filter_map(|entry| entry["name"].as_str()) {
            syms.insert(format!("knip:{field}:{file}:{name}"));
        }
    }
}

pub(super) fn parse_knip_symbols(stdout: &str, repo_root: &Path) -> Result<Symbols, String> {
    let doc = parse_doc(stdout, "knip", true)?;
    let mut syms = Symbols::new();
    for path in doc["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        syms.insert(format!("knip:file:{}", relativize_path(path, repo_root)));
    }
    for issue in doc["issues"].as_array().into_iter().flatten() {
        collect_knip_issue(issue, repo_root, &mut syms);
    }
    Ok(syms)
}

pub(super) fn parse_ruff_unused(stdout: &str, repo_root: &Path) -> Result<Symbols, String> {
    let doc = parse_doc(stdout, "ruff", false)?;
    Ok(doc
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            let file = relativize_path(str_field(item, "filename", "<unknown>"), repo_root);
            format!(
                "ruff:{}:{file}:{}",
                str_field(item, "code", "F401"),
                str_field(item, "message", "")
            )
        })
        .collect())
}

pub(super) fn parse_skylos_symbols(stdout: &str, repo_root: &Path) -> Result<Symbols, String> {
    let doc = parse_doc(stdout, "skylos", true)?;
    let mut syms = Symbols::new();
    for section in [
        "unused_functions",
        "unused_classes",
        "unused_imports",
        "unused_variables",
    ] {
        for item in doc[section].as_array().into_iter().flatten() {
            let file = relativize_path(str_field(item, "file", "<unknown>"), repo_root);
            syms.insert(format!("skylos:{section}:{file}:{}", str_field(item, "name", "<anon>")));
        }
    }
    Ok(syms)
}

pub(super) fn parse_machete_symbols(stdout: &str, repo_root: &Path) -> Result<Symbols, String> {
    let mut syms = Symbols::new();
    let mut current_crate = String::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            current_crate.clear();
        } else if trimmed.ends_with(':') && !trimmed.starts_with("cargo-machete") {
            current_crate = relativize_crate(trimmed.trim_end_matches(':'), repo_root);
        } else if !current_crate.is_empty() {
            let dep = trimmed.strip_prefix("-- ").unwrap_or(trimmed);
            syms.insert(format!("machete:dep:{current_crate}:{dep}"));
        }
    }
    Ok(syms)
}

pub(super) fn parse_go_deadcode(stdout: &str, _repo_root: &Path) -> Result<Symbols, String> {
    if stdout.trim().is_empty() {
        return Ok(Symbols::new());
    }
    let doc = parse_doc(stdout, "deadcode", false)?;
    let mut syms = Symbols::new();
    for pkg in doc.as_array().into_iter().flatten() {
        let pkg_path = str_field(pkg, "Path", "");
        for name in pkg["Funcs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["Name"].as_str())
        {
            syms.insert(format!("deadcode:func:{pkg_path}:{name}"));
        }
    }
    Ok(syms)
}

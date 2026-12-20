//! Dependency discovery for prepared test environments (`autoreview/prepare.ts`): which ecosystems a repository has
//! and the files that define them, the toolchain versions it asks for, the content hash that names its cache entry,
//! and the mise binary to use. Building the environment (uv, npm, mise install) runs processes and stays with the
//! host's process supervision; everything here only reads files.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use ultron_json::impl_json_struct;
use ultron_regex::Regex;

use crate::settings::Mise;

const PYTHON: [&str; 6] = [
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements.txt",
    "requirements-dev.txt",
    "dev-requirements.txt",
];
const PYTHON_LOCKS: [&str; 5] = [
    "uv.lock",
    "poetry.lock",
    "requirements.txt",
    "requirements-dev.txt",
    "dev-requirements.txt",
];
const NODE: [&str; 1] = ["package.json"];
pub const NODE_LOCKS: [&str; 4] = [
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "npm-shrinkwrap.json",
];
const TOOLS: [&str; 6] = [
    "mise.toml",
    ".mise.toml",
    ".tool-versions",
    ".python-version",
    ".nvmrc",
    ".node-version",
];

/// Directories the walk for nested requirements files and pyprojects does not enter (hidden ones neither).
const NOT_A_SERVICE_DIR: [&str; 12] = [
    "node_modules",
    "venv",
    "dist",
    "build",
    "vendor",
    "docs",
    "mockups",
    "requirements",
    "site-packages",
    "__pycache__",
    "target",
    "coverage",
];
/// How many directory levels below the root the walk goes.
const NESTED_DEPTH: usize = 4;

/// A file's text, decoded lossily; none when it cannot be read (missing, a directory).
fn read(path: &Path) -> Option<String> {
    fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// The files that define each ecosystem, relative to the repository root.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ecosystems {
    pub python: Vec<String>,
    pub node: Vec<String>,
    pub tools: Vec<String>,
}

impl_json_struct!(Ecosystems {
    required python: "python",
    required node: "node",
    required tools: "tools",
});

/// Which ecosystems a repository has, and the files that define them. Services kept below the root (`backend/`,
/// `services/api/`) with their own requirements files or pyprojects are found by a bounded walk that leaves out
/// build, vendor and hidden directories; everything found is installed into the one environment and hashed into
/// its key.
pub fn detect_ecosystems(repo: &Path) -> Ecosystems {
    let present = |names: &[&str]| -> Vec<String> {
        names
            .iter()
            .filter(|name| repo.join(name).exists())
            .map(std::string::ToString::to_string)
            .collect()
    };
    let requirements_dir = repo.join("requirements");
    let mut extra: Vec<String> = Vec::new();
    if requirements_dir.exists() {
        let mut names: Vec<String> = fs::read_dir(&requirements_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        extra = names
            .into_iter()
            .filter(|name| name.ends_with(".txt"))
            .map(|name| format!("requirements/{name}"))
            .collect();
    }
    let nested = collect_nested(repo);
    let mut python = present(&PYTHON);
    python.extend(present(&PYTHON_LOCKS));
    python.extend(extra);
    python.extend(nested.python);
    let mut node = present(&NODE);
    node.extend(present(&NODE_LOCKS));
    node.extend(nested.node);
    Ecosystems {
        python: dedup_preserve_order(python),
        node: dedup_preserve_order(node),
        tools: present(&TOOLS),
    }
}

const NESTED_PYTHON: [&str; 4] = ["pyproject.toml", "setup.py", "poetry.lock", "uv.lock"];
const NESTED_NODE: [&str; 5] = [
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "npm-shrinkwrap.json",
];

#[derive(Default)]
struct NestedManifests {
    python: Vec<String>,
    node: Vec<String>,
}

fn dedup_preserve_order(items: Vec<String>) -> Vec<String> {
    let mut unique: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        if !unique.contains(&item) {
            unique.push(item);
        }
    }
    unique
}

fn is_service_dir(name: &str) -> bool {
    !name.starts_with('.') && !NOT_A_SERVICE_DIR.contains(&name)
}

fn is_nested_python_manifest(name: &str) -> bool {
    NESTED_PYTHON.contains(&name) || (name.starts_with("requirements") && name.ends_with(".txt"))
}

fn collect_nested(repo: &Path) -> NestedManifests {
    let mut nested = NestedManifests::default();
    let mut stack: Vec<(String, usize)> = fs::read_dir(repo)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| is_service_dir(name))
        .map(|name| (name, 1))
        .collect();
    while let Some((dir, depth)) = stack.pop() {
        walk_dir(repo, &dir, depth, &mut stack, &mut nested);
    }
    nested.python.sort_by(|a, b| jsrt::utf16::cmp(a, b));
    nested.node.sort_by(|a, b| jsrt::utf16::cmp(a, b));
    nested
}

fn walk_dir(repo: &Path, dir: &str, depth: usize, stack: &mut Vec<(String, usize)>, nested: &mut NestedManifests) {
    let Ok(entries) = fs::read_dir(repo.join(dir)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = format!("{dir}/{name}");
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_dir && depth < NESTED_DEPTH && is_service_dir(&name) {
            stack.push((relative, depth + 1));
        } else if !is_dir && is_nested_python_manifest(&name) {
            nested.python.push(relative);
        } else if !is_dir && NESTED_NODE.contains(&name.as_str()) {
            nested.node.push(relative);
        }
    }
}

/// What the repository asks for: a Python and a Node version constraint, if any.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolchainRequests {
    pub python: Option<String>,
    pub node: Option<String>,
}

impl_json_struct!(ToolchainRequests {
    optional python: "python",
    optional node: "node",
});

/// JavaScript's `\s` as a regex class.
const S: &str = "[\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}]";

fn regex(pattern: &str) -> Regex {
    Regex::new(&pattern.replace(r"\s", S)).unwrap_or_else(|error| panic!("pattern {pattern}: {error}"))
}

fn apply_mise_toml(repo: &Path, out: &mut ToolchainRequests) {
    let toml = read(&repo.join("mise.toml")).or_else(|| read(&repo.join(".mise.toml")));
    let Some(toml) = toml.filter(|text| !text.is_empty()) else {
        return;
    };
    let tools = regex(r"(?s)\[tools\](.*?)(?:\n\[|\z)")
        .captures(&toml)
        .and_then(|found| found.get(1))
        .map_or_else(Default::default, |matched| matched.as_str().to_string());
    let value = |pattern: &str| {
        regex(pattern)
            .captures(&tools)
            .and_then(|found| found.get(1))
            .map(|matched| matched.as_str().to_string())
    };
    out.python = value(r#"(?m)^\s*python\s*=\s*["']([^"']+)["']"#);
    out.node = value(r#"(?m)^\s*node(?:js)?\s*=\s*["']([^"']+)["']"#);
}

fn apply_tool_versions(repo: &Path, out: &mut ToolchainRequests) {
    let Some(versions) = read(&repo.join(".tool-versions")).filter(|text| !text.is_empty()) else {
        return;
    };
    for line in versions.split('\n') {
        let mut words = jsrt::string::trim(line)
            .split(jsrt::string::is_space)
            .filter(|word| !word.is_empty());
        let (tool, Some(version)) = (words.next().unwrap_or(""), words.next()) else {
            continue;
        };
        if tool == "python" && out.python.is_none() {
            out.python = Some(version.to_string());
        }
        if (tool == "node" || tool == "nodejs") && out.node.is_none() {
            out.node = Some(version.to_string());
        }
    }
}

fn pyproject_python_minor(text: &str) -> Option<(u32, u32)> {
    let poetry = regex(r"(?ms)^\[tool\.poetry\.dependencies\]\s*\n([^\[]*)")
        .captures(text)
        .and_then(|section| section.get(1))
        .map(|matched| matched.as_str().to_string());
    let requires = regex(r#"(?m)^\s*requires-python\s*=\s*["']([^"']+)["']"#)
        .captures(text)
        .and_then(|found| found.get(1))
        .map(|matched| matched.as_str().to_string())
        .or_else(|| {
            regex(r#"(?m)^\s*python\s*=\s*["']([^"']+)["']"#)
                .captures(poetry.as_deref().unwrap_or_default())
                .and_then(|found| found.get(1))
                .map(|matched| matched.as_str().to_string())
        })?;
    let version = regex(r"([0-9]+)\.([0-9]+)").captures(&requires)?;
    Some((
        version.get(1)?.as_str().parse::<u32>().ok()?,
        version.get(2)?.as_str().parse::<u32>().ok()?,
    ))
}

fn fallback_python_from_pyproject(repo: &Path) -> Option<String> {
    // ponytail: highest named minor, not a full constraint intersection; installers reject conflicts.
    detect_ecosystems(repo)
        .python
        .iter()
        .filter(|name| name.ends_with("pyproject.toml"))
        .filter_map(|name| read(&repo.join(name)))
        .filter_map(|text| pyproject_python_minor(&text))
        .max()
        .map(|(major, minor)| format!("{major}.{minor}"))
}

fn fallback_node_from_package_json(repo: &Path) -> Option<String> {
    let package = read(&repo.join("package.json")).filter(|text| !text.is_empty())?;
    let parsed = ultron_json::parse(&package).ok()?;
    let engines = parsed
        .get("engines")
        .and_then(|engines| engines.get("node"))
        .filter(|node| jsrt::value::truthy(Some(node)))?;
    let text = jsrt::value::string(Some(engines));
    let major = regex("([0-9]+)").captures(&text)?;
    Some(major.get(1)?.as_str().to_string())
}

/// The version requests, first source wins: `mise.toml` (or `.mise.toml`) `[tools]`, `.tool-versions`,
/// `.python-version`, `.nvmrc` (or `.node-version`), `requires-python` (its lowest named minor), `engines.node`
/// (its first number).
pub fn toolchain_requests(repo: &Path) -> ToolchainRequests {
    let mut out = ToolchainRequests::default();
    apply_mise_toml(repo, &mut out);
    apply_tool_versions(repo, &mut out);
    if out.python.is_none()
        && let Some(text) = read(&repo.join(".python-version"))
    {
        let first = jsrt::string::trim(jsrt::string::trim(&text).split('\n').next().unwrap_or(""));
        if !first.is_empty() {
            out.python = Some(first.to_string());
        }
    }
    if out.node.is_none()
        && let Some(text) = read(&repo.join(".nvmrc")).or_else(|| read(&repo.join(".node-version")))
    {
        let version = jsrt::string::trim(&text);
        let version = version.strip_prefix('v').unwrap_or(version);
        if !version.is_empty() {
            out.node = Some(version.to_string());
        }
    }
    if out.python.is_none() {
        out.python = fallback_python_from_pyproject(repo);
    }
    if out.node.is_none() {
        out.node = fallback_node_from_package_json(repo);
    }
    out
}

/// The content hash that names the cache entry: every detected file's name and text (sorted by name), and the
/// explicit Python. The first 16 hex digits of a SHA-256.
pub fn environment_hash(repo: &Path, python: Option<&str>) -> String {
    let found = detect_ecosystems(repo);
    let mut names: Vec<&String> = found.python.iter().chain(&found.node).chain(&found.tools).collect();
    names.sort_by(|a, b| jsrt::utf16::cmp(a, b));
    let mut hasher = ultron_hash::Sha256::new();
    for name in names {
        hasher.update(format!("{name}\n").as_bytes());
        hasher.update(read(&repo.join(name)).unwrap_or_default().as_bytes());
        hasher.update(b"\n");
    }
    hasher.update(format!("python={}\n", python.unwrap_or("")).as_bytes());
    let digest = hasher.finalize();
    digest[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The mise binary to use: the setting as a path, else the first `mise` on PATH, under `~/.local/bin`, or in
/// `/usr/bin` or `/usr/local/bin`. None when the setting is `false` or nothing is found.
pub fn find_mise(env: &HashMap<String, String>, home: &str, setting: Option<&Mise>) -> Option<String> {
    match setting {
        Some(Mise::Enabled(false)) => return None,
        Some(Mise::Path(path)) if !jsrt::string::trim(path).is_empty() && path != "true" => return Some(path.clone()),
        _ => {}
    }
    let path = env.get("PATH").map_or("", String::as_str);
    path.split(':')
        .map(|dir| jsrt::path::join(&[dir, "mise"]))
        .chain([
            jsrt::path::join(&[home, ".local", "bin", "mise"]),
            "/usr/bin/mise".into(),
            "/usr/local/bin/mise".into(),
        ])
        .find(|candidate| candidate != "mise" && Path::new(candidate).exists())
}

/// One toolchain the sandbox binds: the version and the exact install prefix.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolchainEntry {
    pub tool: String,
    pub version: String,
    pub path: String,
    /// `mise`, `system` or `uv`.
    pub source: String,
    /// True when `mise install` ran for it during this prepare.
    pub installed: Option<bool>,
}

impl_json_struct!(ToolchainEntry {
    required tool: "tool",
    required version: "version",
    required path: "path",
    required source: "source",
    optional installed: "installed",
});

/// One line per toolchain entry: the version and where it came from.
pub fn describe_toolchain(entries: &[ToolchainEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| {
            format!(
                "{} {} from {}{}: {}",
                entry.tool,
                if entry.version.is_empty() {
                    "(version not pinned)"
                } else {
                    &entry.version
                },
                entry.source,
                if entry.installed == Some(true) {
                    " (installed by prepare)"
                } else {
                    ""
                },
                entry.path
            )
        })
        .collect()
}

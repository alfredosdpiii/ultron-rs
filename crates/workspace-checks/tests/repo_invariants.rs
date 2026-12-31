use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn is_dep_section(section: &str, is_root: bool) -> bool {
    if is_root {
        return section == "[workspace.dependencies]";
    }
    matches!(
        section,
        "[dependencies]" | "[dev-dependencies]" | "[build-dependencies]"
    ) || section.ends_with(".dependencies]")
        || section.ends_with(".dev-dependencies]")
        || section.ends_with(".build-dependencies]")
}

fn is_exempt_or_exact_dep(dep: &str, rhs: &str) -> bool {
    const EXEMPT: [&str; 4] = ["workspace = true", "workspace=true", "path =", "path="];
    const EXACT: [&str; 2] = ["version = \"=", "version=\"="];
    if dep.ends_with(".workspace") && rhs.starts_with("true") {
        return true;
    }
    EXEMPT.iter().any(|m| rhs.contains(m)) || rhs.starts_with("\"=") || EXACT.iter().any(|m| rhs.contains(m))
}

fn collect_unpinned_deps(path: &Path, rel: &str, is_root: bool, violations: &mut Vec<String>) {
    let text = fs::read_to_string(path).unwrap();
    let mut section = String::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed.to_string();
            continue;
        }
        if !is_dep_section(&section, is_root) {
            continue;
        }
        let Some((lhs, rhs)) = trimmed.split_once('=') else {
            continue;
        };
        let dep = lhs.trim();
        if !is_exempt_or_exact_dep(dep, rhs.trim()) {
            violations.push(format!("{rel}:{}: {dep}", idx + 1));
        }
    }
}

/// Every direct external dependency in root `[workspace.dependencies]` and `crates/*/Cargo.toml`
/// (`[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`) must use an exact `=` version pin.
#[test]
fn every_direct_external_dep_is_pinned_exact() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let crates = root.join("crates");
    let mut violations = Vec::new();
    collect_unpinned_deps(&root.join("Cargo.toml"), "Cargo.toml", true, &mut violations);
    for entry in fs::read_dir(&crates).unwrap() {
        let dir = entry.unwrap().path();
        let manifest = dir.join("Cargo.toml");
        if manifest.is_file() {
            let krate = dir.file_name().unwrap().to_string_lossy();
            let rel = format!("crates/{krate}/Cargo.toml");
            collect_unpinned_deps(&manifest, &rel, false, &mut violations);
        }
    }
    violations.sort();
    assert!(
        violations.is_empty(),
        "unpinned external dependencies found (use exact `=` version pins):\n{}",
        violations.join("\n")
    );
}

/// Integration tests in `crates/*/tests` must use the kernel interpreter helper (`ULTRON_PYTHON` /
/// `/usr/bin/python3`) instead of invoking bare `Command::new("python3")`.
#[test]
fn no_bare_python3_in_tests() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for entry in fs::read_dir(&crates).unwrap() {
        super::rust_files(&entry.unwrap().path().join("tests"), &mut files);
    }
    let mut hits = Vec::new();
    for file in files {
        let rel = file.strip_prefix(&crates).unwrap_or(&file).display();
        let text = fs::read_to_string(&file).unwrap();
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("///") || trimmed.starts_with("//!") || trimmed.starts_with("//") {
                continue;
            }
            if line.contains("Command::new(\"python3\")") {
                hits.push(format!("crates/{rel}:{}: {}", idx + 1, trimmed));
            }
        }
    }
    hits.sort();
    assert!(
        hits.is_empty(),
        "bare Command::new(\"python3\") in tests (use ULTRON_PYTHON / /usr/bin/python3):\n{}",
        hits.join("\n")
    );
}

fn text_files(dir: &Path, exts: &[&str], skip_dir: &Path, out: &mut Vec<PathBuf>) {
    if dir == skip_dir {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            text_files(&path, exts, skip_dir, out);
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| exts.contains(&ext))
        {
            out.push(path);
        }
    }
}

/// True when `line` contains a hardcoded user home path (`/home/<ident>/` or `/Users/<ident>/`).
pub(super) fn contains_hardcoded_home_path(line: &str) -> bool {
    for prefix in ["/home/", "/Users/"] {
        let mut rest = line;
        while let Some(pos) = rest.find(prefix) {
            let after = &rest[pos + prefix.len()..];
            let ident_len = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                .count();
            if ident_len > 0 && after.as_bytes().get(ident_len) == Some(&b'/') {
                return true;
            }
            rest = after;
        }
    }
    false
}

/// Repo docs, skills, and scripts must not commit hardcoded user home paths (`/home/<user>/` or `/Users/<user>/`).
#[test]
fn no_hardcoded_home_paths_in_docs_and_skills() {
    const EXTS: [&str; 7] = ["md", "sh", "py", "yaml", "yml", "toml", "json"];
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let skip_workstream = root.join(".ultron/workstream");
    let mut files = Vec::new();
    let agents_md = root.join("AGENTS.md");
    if agents_md.is_file() {
        files.push(agents_md);
    }
    for dir in [".agents", ".pi", ".ultron", "scripts"] {
        let path = root.join(dir);
        if path.is_dir() {
            text_files(&path, &EXTS, &skip_workstream, &mut files);
        }
    }
    let mut hits = Vec::new();
    for file in files {
        let rel = file.strip_prefix(&root).unwrap_or(&file).display();
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            if contains_hardcoded_home_path(line) {
                hits.push(format!("{rel}:{}: {}", idx + 1, line.trim()));
            }
        }
    }
    hits.sort();
    assert!(hits.is_empty(), "hardcoded user home paths found:\n{}", hits.join("\n"));
}

pub(super) fn skill_frontmatter_field(text: &str, key: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let prefix = format!("{key}:");
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            return None;
        }
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            let value = rest.trim().trim_matches(|c| c == '"' || c == '\'').trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// Project skills must live only in discovered directories (`.agents/skills` or `.pi/skills`, never `.ultron/skills`),
/// declare a frontmatter `name:`, and have unique names across directories.
#[test]
fn project_skills_in_discovered_dirs_with_unique_names() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert!(
        !root.join(".ultron/skills").exists(),
        ".ultron/skills is never discovered by Ultron; place project skills in .agents/skills or .pi/skills"
    );
    let mut by_name: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut violations = Vec::new();
    for dir in [".agents/skills", ".pi/skills"] {
        let base = root.join(dir);
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if !path.is_dir() {
                continue;
            }
            let skill_md = path.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let rel = skill_md.strip_prefix(&root).unwrap_or(&skill_md).display().to_string();
            let text = fs::read_to_string(&skill_md).unwrap();
            match skill_frontmatter_field(&text, "name") {
                Some(name) => by_name.entry(name).or_default().push(rel),
                None => violations.push(format!("{rel}: missing frontmatter `name:`")),
            }
        }
    }
    for (name, mut paths) in by_name {
        if paths.len() > 1 {
            paths.sort();
            violations.push(format!("duplicate skill name `{name}` in: {}", paths.join(", ")));
        }
    }
    violations.sort();
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

/// `/tmp` is a tmpfs on the machines Ultron runs on, so shipped code never names it: scratch files go under
/// `jsrt::fs::temp_dir()`. Each exempt line, matched by file and trimmed text, only compares a path against `/tmp`,
/// names it as a mount target, or connects to a socket there; none writes to it.
#[test]
fn no_tmp_literal_in_prod_src() {
    const EXEMPT: [(&str, &str); 7] = [
        // Reads the host /tmp's device and inode to prove the sandbox hides it.
        (
            "sandbox/src/doctor.rs",
            r#"let host_tmp = std::fs::metadata("/tmp").map_or_else(|_| String::new(), |m| format!("{}:{}", m.dev(), m.ino()));"#,
        ),
        // The resolver refuses a `TMPDIR` under `/tmp`.
        ("jsrt/src/fs.rs", r#"normal.starts_with("/tmp")"#),
        // Display only: strips a scratch-root prefix from the shown cwd.
        (
            "interactive/src/status_line/mod.rs",
            r#"let scratch = ["/tmp".to_string(), "/var/tmp".to_string(), format!("{home}/tmp")];"#,
        ),
        // Classifies a refused write as one to the sandbox's private /tmp.
        (
            "sandbox/src/refusal.rs",
            r#"["/tmp", "/var/tmp", "/dev/shm"].iter().any(|dir| path.starts_with(dir))"#,
        ),
        // Mount targets: a disk-backed directory is bound over /tmp inside the sandbox.
        (
            "sandbox/src/launcher.rs",
            r#"out.extend([s("--bind"), p(&self.tmp), s("/tmp")]);"#,
        ),
        ("verify-store/src/hermetic.rs", r#""/tmp".into(),"#),
        // Connect-only probe for a server an older binary runs at its /tmp socket.
        ("daemon/src/instance.rs", r#".chain([PathBuf::from("/tmp")])"#),
    ];
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for entry in fs::read_dir(&crates).unwrap() {
        super::rust_files(&entry.unwrap().path().join("src"), &mut files);
    }
    let mut hits = Vec::new();
    for file in files.into_iter().filter(|file| !super::is_test_only_src(file)) {
        let rel = file.strip_prefix(&crates).unwrap_or(&file).display().to_string();
        let text = fs::read_to_string(&file).unwrap();
        let prod = text.split("\n#[cfg(test)]").next().unwrap_or(&text);
        hits.extend(
            prod.lines()
                .enumerate()
                .filter(|(_, line)| line.contains("\"/tmp") && !line.trim_start().starts_with("//"))
                .filter(|(_, line)| !EXEMPT.contains(&(rel.as_str(), line.trim())))
                .map(|(idx, line)| format!("crates/{rel}:{}: {}", idx + 1, line.trim())),
        );
    }
    hits.sort();
    assert!(
        hits.is_empty(),
        "/tmp in shipped code (use jsrt::fs::temp_dir):\n{}",
        hits.join("\n")
    );
}

#[test]
fn no_legacy_roam_references_in_repo() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = std::process::Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(&root)
        .output()
        .expect("git ls-files -z");
    assert!(
        output.status.success(),
        "git ls-files failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let forbidden_tokens: [&str; 10] = [
        concat!("pi", "-roam"),
        concat!("pi", "_roam"),
        concat!("pi", ".roam"),
        concat!("pi", " roam"),
        concat!("pi", "roam"),
        concat!("/_", "p4/"),
        concat!("/_", "p4\""),
        concat!("/_", "p4'"),
        concat!("/_", "p4)"),
        concat!("/_", "p4\\"),
    ];
    let forbidden_path_tokens: [&str; 5] = [
        concat!("pi", "-roam"),
        concat!("pi", "_roam"),
        concat!("pi", ".roam"),
        concat!("pi", " roam"),
        concat!("pi", "roam"),
    ];

    let mut hits = Vec::new();
    for raw in output.stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let rel = String::from_utf8_lossy(raw);
        let file_name = Path::new(rel.as_ref())
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if file_name == "Cargo.lock" || file_name == "pnpm-lock.yaml" {
            continue;
        }
        let rel_lower = rel.to_ascii_lowercase();
        if forbidden_path_tokens.iter().any(|tok| rel_lower.contains(tok)) {
            hits.push(format!("{rel}:0: forbidden legacy roam path"));
        }
        let full = root.join(rel.as_ref());
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            let lower = line.to_ascii_lowercase();
            if forbidden_tokens.iter().any(|tok| lower.contains(tok)) {
                hits.push(format!("{rel}:{}: {}", idx + 1, line.trim()));
            }
        }
    }
    hits.sort();
    assert!(
        hits.is_empty(),
        "legacy roam brand or route references found ({} hits, showing up to 40):\n{}",
        hits.len(),
        hits.iter().take(40).cloned().collect::<Vec<_>>().join("\n")
    );
}

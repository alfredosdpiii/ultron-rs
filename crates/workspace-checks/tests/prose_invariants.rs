use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::repo_invariants::{contains_hardcoded_home_path, skill_frontmatter_field};

fn collect_all_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_all_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

fn fnv1a_128_update(mut hash: u128, bytes: &[u8]) -> u128 {
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn collect_crate_fixture_digest(crates: &Path) -> (usize, u128) {
    const FNV_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    let mut paths = Vec::new();
    for entry in fs::read_dir(crates).unwrap() {
        let fdir = entry.unwrap().path().join("fixtures");
        if fdir.is_dir() {
            collect_all_files(&fdir, &mut paths);
        }
    }
    let mut keyed: Vec<(String, PathBuf)> = paths
        .into_iter()
        .map(|p| {
            let rel = p
                .strip_prefix(crates)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            (rel, p)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hash = FNV_OFFSET;
    for (rel, path) in &keyed {
        let bytes = fs::read(path).unwrap();
        hash = fnv1a_128_update(hash, rel.as_bytes());
        hash = fnv1a_128_update(hash, &[0]);
        hash = fnv1a_128_update(hash, &(bytes.len() as u64).to_le_bytes());
        hash = fnv1a_128_update(hash, &bytes);
    }
    (keyed.len(), hash)
}

fn find_rust_fixture_writes(crates: &Path) -> Vec<String> {
    let mut rust_src = Vec::new();
    for entry in fs::read_dir(crates).unwrap() {
        let dir = entry.unwrap().path();
        if dir.file_name().is_some_and(|n| n == "workspace-checks") {
            continue;
        }
        super::rust_files(&dir.join("src"), &mut rust_src);
        super::rust_files(&dir.join("tests"), &mut rust_src);
    }
    let mut hits = Vec::new();
    for file in rust_src {
        let rel = file.strip_prefix(crates).unwrap_or(&file).display();
        let text = fs::read_to_string(&file).unwrap();
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if !trimmed.starts_with("//")
                && line.contains("fixtures/")
                && ["fs::write(", "File::create(", "remove_file(", "remove_dir_all("]
                    .iter()
                    .any(|op| line.contains(op))
            {
                hits.push(format!("crates/{rel}:{}: {trimmed}", idx + 1));
            }
        }
    }
    hits.sort();
    hits
}

/// Frozen parity fixtures under `crates/*/fixtures/` must never be regenerated or mutated by tests.
#[test]
fn frozen_fixtures_are_unmodified_and_never_written_by_rust() {
    const EXPECTED_COUNT: usize = 237;
    const EXPECTED_HASH: u128 = 0xfc4f_1a1b_0fa0_575c_8721_625e_eb0c_9cab;

    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let (count, hash) = collect_crate_fixture_digest(&crates);
    assert_eq!(
        count, EXPECTED_COUNT,
        "frozen fixtures count under crates/*/fixtures/ changed (expected {EXPECTED_COUNT}, found {count}); do not regenerate frozen fixtures"
    );
    assert_eq!(
        hash, EXPECTED_HASH,
        "frozen fixtures under crates/*/fixtures/ were modified (expected digest {EXPECTED_HASH:#034x}, got {hash:#034x}); do not regenerate frozen fixtures"
    );
    let write_hits = find_rust_fixture_writes(&crates);
    assert!(
        write_hits.is_empty(),
        "Rust code must not write into frozen crates/*/fixtures/:\n{}",
        write_hits.join("\n")
    );
}

fn test_isolates_ultron_dirs(text: &str) -> bool {
    let harness = ["Sandbox::", "Home::", "tui_harness", "live_support", "common::"]
        .iter()
        .any(|h| text.contains(h));
    let has_server = harness || text.contains("ULTRON_SERVER_DIR") || text.contains("ENV_SERVER_DIR");
    let has_agent = harness || text.contains("ULTRON_CODING_AGENT_DIR") || text.contains("ENV_AGENT_DIR");
    has_server && has_agent
}

/// Every integration test invoking the `ultron` binary must isolate `ULTRON_SERVER_DIR` and
/// `ULTRON_CODING_AGENT_DIR` (directly or through a shared isolated test harness).
#[test]
fn every_ultron_binary_test_isolates_server_and_agent_dirs() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for entry in fs::read_dir(&crates).unwrap() {
        let dir = entry.unwrap().path();
        if !dir.file_name().is_some_and(|n| n == "workspace-checks") {
            super::rust_files(&dir.join("tests"), &mut files);
        }
    }
    let mut missing = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        if text.contains("CARGO_BIN_EXE_ultron\"") && !test_isolates_ultron_dirs(&text) {
            let rel = file.strip_prefix(&crates).unwrap_or(&file).display();
            missing.push(format!(
                "crates/{rel} invokes CARGO_BIN_EXE_ultron without isolating ULTRON_SERVER_DIR and ULTRON_CODING_AGENT_DIR"
            ));
        }
    }
    missing.sort();
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}

fn check_bundled_skill(root: &Path, path: &Path, by_name: &mut BTreeMap<String, Vec<String>>, out: &mut Vec<String>) {
    let rel = path.strip_prefix(root).unwrap_or(path).display().to_string();
    let text = fs::read_to_string(path).unwrap();
    match skill_frontmatter_field(&text, "name") {
        Some(name) => by_name.entry(name).or_default().push(rel.clone()),
        None => out.push(format!("{rel}: missing frontmatter `name:`")),
    }
    if skill_frontmatter_field(&text, "description").is_none() {
        out.push(format!("{rel}: missing frontmatter `description:`"));
    }
    for (idx, line) in text.lines().enumerate() {
        if contains_hardcoded_home_path(line) {
            out.push(format!("{rel}:{}: hardcoded home path: {}", idx + 1, line.trim()));
        }
    }
}

/// Every bundled product skill under `packages/coding-agent/skills` must declare non-empty frontmatter
/// `name:` and `description:`, have a unique name, and contain no hardcoded user home paths.
#[test]
fn bundled_skills_have_valid_unique_frontmatter_and_no_home_paths() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut all = Vec::new();
    collect_all_files(&root.join("packages/coding-agent/skills"), &mut all);
    let mut by_name: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut violations = Vec::new();
    for path in all {
        if path.file_name().is_some_and(|n| n == "SKILL.md") {
            check_bundled_skill(&root, &path, &mut by_name, &mut violations);
        }
    }
    for (name, mut paths) in by_name {
        if paths.len() > 1 {
            paths.sort();
            violations.push(format!("duplicate bundled skill `{name}` in: {}", paths.join(", ")));
        }
    }
    violations.sort();
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

fn check_readme_links(root: &Path, missing: &mut Vec<String>) {
    let readme = fs::read_to_string(root.join("README.md")).unwrap();
    let mut rest = readme.as_str();
    while let Some(open) = rest.find("](") {
        rest = &rest[open + 2..];
        let Some(close) = rest.find(')') else {
            break;
        };
        let target = rest[..close].trim();
        rest = &rest[close + 1..];
        let skip = target.is_empty()
            || target.starts_with("http://")
            || target.starts_with("https://")
            || target.starts_with('#')
            || target.contains(' ');
        if skip {
            continue;
        }
        let file_part = target.split('#').next().unwrap_or(target);
        if !file_part.is_empty() && !root.join(file_part).exists() {
            missing.push(format!("README.md links to missing path `{file_part}`"));
        }
    }
}

fn check_embedded_doc_refs(root: &Path, src: &str, missing: &mut Vec<String>) {
    let docs_dir = root.join("packages/coding-agent/docs");
    let text = fs::read_to_string(root.join(src)).unwrap();
    let mut cursor = text.as_str();
    while let Some(pos) = cursor.find("docs/") {
        cursor = &cursor[pos + 5..];
        let end = cursor
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
            .unwrap_or(cursor.len());
        let name = &cursor[..end];
        if name.ends_with(".md") && !docs_dir.join(name).is_file() {
            missing.push(format!(
                "{src} references missing embedded doc `packages/coding-agent/docs/{name}`"
            ));
        }
    }
}

/// Relative markdown links in `README.md` and embedded `docs/<name>.md` references in `crates/` must exist on disk.
#[test]
fn referenced_docs_exist_on_disk() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut missing = Vec::new();
    check_readme_links(&root, &mut missing);
    for src in [
        "crates/resources/src/system_prompt.rs",
        "crates/cli/src/autoreview_cli/mod.rs",
    ] {
        check_embedded_doc_refs(&root, src, &mut missing);
    }
    let docs_dir = root.join("packages/coding-agent/docs");
    for doc in ["providers.md", "models.md"] {
        if !docs_dir.join(doc).is_file() {
            missing.push(format!(
                "crates/cli/src/list_models.rs references missing embedded doc `packages/coding-agent/docs/{doc}`"
            ));
        }
    }
    missing.sort();
    missing.dedup();
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}

fn parse_test_block(lines: &[&str], start: usize) -> (Option<String>, Option<String>) {
    let mut name = None;
    let mut path = None;
    for line in lines.iter().skip(start + 1) {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            break;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let cleaned = val.trim().trim_matches('"').to_string();
        match key.trim() {
            "name" => name = Some(cleaned),
            "path" => path = Some(cleaned),
            _ => {}
        }
    }
    (name, path)
}

fn check_crate_standalone_tests(crate_dir: &Path, legacy_allowed: &[(&str, &str)], violations: &mut Vec<String>) {
    if !crate_dir.join("tests/it.rs").is_file() {
        return;
    }
    let crate_name = crate_dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let Ok(text) = fs::read_to_string(crate_dir.join("Cargo.toml")) else {
        return;
    };
    let lines: Vec<&str> = text.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        if line.trim() != "[[test]]" {
            continue;
        }
        let (Some(test_name), rel_path) = parse_test_block(&lines, idx) else {
            continue;
        };
        if test_name == "it" || legacy_allowed.contains(&(crate_name, test_name.as_str())) {
            continue;
        }
        let has_comment = idx > 0 && lines[idx - 1].trim_start().starts_with('#');
        let test_file = crate_dir.join(rel_path.unwrap_or_else(|| format!("tests/{test_name}.rs")));
        let body = fs::read_to_string(&test_file).unwrap_or_default();
        if !has_comment && !body.contains("current_exe") && !body.contains("process::exit") {
            violations.push(format!(
                "crates/{crate_name}/Cargo.toml adds standalone [[test]] `{test_name}` without `#` justification or current_exe/process::exit; wire it into crates/{crate_name}/tests/it.rs instead"
            ));
        }
    }
}

/// Crates with `tests/it.rs` must not add new unjustified standalone `[[test]]` binaries.
#[test]
fn no_unjustified_standalone_test_binaries() {
    const LEGACY_ALLOWED: &[(&str, &str)] = &[
        ("ai", "claude_code_lane"),
        ("ai", "claude_subscription_admission"),
        ("ai", "claude_subscription_catalog"),
        ("ai", "claude_subscription_client"),
        ("ai", "claude_subscription_fallback"),
        ("ai", "claude_subscription_process"),
        ("ai", "claude_subscription_relay"),
        ("ai", "claude_subscription_usage"),
        ("cli", "daemon_durable_model"),
        ("inference", "claude_code_frames"),
        ("memory-log", "corrupt_snapshot"),
        ("memory-log", "differential"),
        ("session-core", "claude_fallback"),
    ];

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut violations = Vec::new();
    for entry in fs::read_dir(root.join("crates")).unwrap() {
        check_crate_standalone_tests(&entry.unwrap().path(), LEGACY_ALLOWED, &mut violations);
    }
    violations.sort();
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

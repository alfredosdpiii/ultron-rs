//! Deterministic, worktree-safe repository identity and external store directory layout.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Environment override for the external verification store root (defaults to `~/.ultron/verify`).
pub const VERIFY_DIR_ENV: &str = "ULTRON_VERIFY_DIR";

/// Root directory containing all per-repo verification stores.
pub fn store_root() -> PathBuf {
    if let Ok(raw) = std::env::var(VERIFY_DIR_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let home = std::env::var_os("HOME").map_or_else(jsrt::fs::temp_dir, PathBuf::from);
    home.join(".ultron").join("verify")
}

/// Canonicalize a git remote URL so HTTPS, SSH, SCP, and trailing `.git` variants produce one key.
pub fn canonicalize_remote_url(raw: &str) -> String {
    let mut text = raw.trim().to_string();
    for prefix in ["https://", "http://", "ssh://", "git://"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.to_string();
            break;
        }
    }
    if let Some(at_pos) = text.find('@') {
        let slash_pos = text.find('/').unwrap_or(text.len());
        if at_pos < slash_pos {
            text = text[at_pos + 1..].to_string();
        }
    }
    // Convert SCP syntax `host:org/repo` or strip `:port` before `/`.
    if let Some(colon) = text.find(':') {
        let slash = text.find('/').unwrap_or(text.len());
        if colon < slash {
            let after = &text[colon + 1..];
            let digits_end = after.bytes().take_while(u8::is_ascii_digit).count();
            if digits_end > 0 && after.as_bytes().get(digits_end) == Some(&b'/') {
                text = format!("{}{}", &text[..colon], &after[digits_end..]);
            } else {
                text = format!("{}/{}", &text[..colon], after);
            }
        }
    }
    while text.ends_with('/') {
        text.pop();
    }
    if let Some(stripped) = text.strip_suffix(".git") {
        text = stripped.to_string();
    }
    text.to_ascii_lowercase()
}

fn sanitize_slug(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            slug.push(ch.to_ascii_lowercase());
        } else {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "repo".to_string()
    } else {
        trimmed.to_string()
    }
}

fn git_stdout(repo_root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn run_git(args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn git: {err}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "git {} failed: {}",
        args.join(" "),
        stderr.lines().next().unwrap_or("")
    ))
}

/// Commit where `HEAD` forked from `base`, or `base` itself when the two share no history.
pub(crate) fn resolve_merge_base(repo_root: &Path, base: &str) -> Result<String, String> {
    let root = repo_root.to_string_lossy();
    run_git(&["-C", &root, "merge-base", "HEAD", base])
        .or_else(|_| run_git(&["-C", &root, "rev-parse", "--verify", base]))
}

/// Point the store's detached verification worktree at `rev`, creating it when absent.
pub(crate) fn ensure_detached_worktree_at(repo_root: &Path, worktree: &Path, rev: &str) -> Result<(), String> {
    let root = repo_root.to_string_lossy();
    let sha = run_git(&["-C", &root, "rev-parse", "--verify", rev])?;
    let tree = worktree.to_string_lossy();
    if worktree.join(".git").exists() {
        run_git(&["-C", &tree, "checkout", "--force", "--detach", &sha])?;
    } else {
        run_git(&["-C", &root, "worktree", "add", "--force", "--detach", &tree, &sha])?;
    }
    Ok(())
}

fn first_remote_url(repo_root: &Path) -> Option<String> {
    if let Some(origin) = git_stdout(repo_root, &["config", "--get", "remote.origin.url"]) {
        return Some(origin);
    }
    let remotes = git_stdout(repo_root, &["remote"])?;
    let mut names: Vec<&str> = remotes.lines().filter(|line| !line.is_empty()).collect();
    names.sort_unstable();
    let first = names.first()?;
    let key = format!("remote.{first}.url");
    git_stdout(repo_root, &["config", "--get", &key])
}

fn slug_from_path(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map_or_else(|| "repo".to_string(), sanitize_slug)
}

/// Deterministic, worktree-safe `<repo-id>` for `repo_root`.
///
/// The human-readable slug is derived from the canonical remote repository name (or the main
/// repository directory backing `--git-common-dir` for local-only repos), never from a linked
/// worktree's directory name, so every worktree of a repository shares one store directory.
pub fn repo_id_for(repo_root: &Path) -> String {
    let canonical = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());

    if let Some(remote) = first_remote_url(&canonical) {
        let norm = canonicalize_remote_url(&remote);
        let slug = norm
            .rsplit('/')
            .find(|seg| !seg.is_empty())
            .map_or_else(|| slug_from_path(&canonical), sanitize_slug);
        let hash = loki::compat::sha256_hex(norm.as_bytes());
        return format!("{slug}-{}", &hash[..12]);
    }

    if let Some(common) = git_stdout(&canonical, &["rev-parse", "--git-common-dir"]) {
        let common_path = PathBuf::from(&common);
        let resolved = if common_path.is_absolute() {
            common_path
        } else {
            canonical.join(common_path)
        };
        let real = std::fs::canonicalize(&resolved).unwrap_or(resolved);
        let slug_target = if real.file_name().and_then(|n| n.to_str()) == Some(".git") {
            real.parent().unwrap_or(real.as_path())
        } else {
            real.as_path()
        };
        let slug = slug_from_path(slug_target);
        let hash = loki::compat::sha256_hex(real.to_string_lossy().as_bytes());
        return format!("{slug}-local-{}", &hash[..12]);
    }

    let slug = slug_from_path(&canonical);
    let hash = loki::compat::sha256_hex(canonical.to_string_lossy().as_bytes());
    format!("{slug}-dir-{}", &hash[..12])
}

/// All standard paths inside one repository's external verification store.
#[derive(Debug, Clone)]
pub struct StorePaths {
    pub root: PathBuf,
    pub repo_json: PathBuf,
    pub formal: PathBuf,
    pub formal_manifest: PathBuf,
    pub formal_tla: PathBuf,
    pub formal_tla_ts: PathBuf,
    pub formal_tla_py: PathBuf,
    pub formal_quint: PathBuf,
    pub formal_smt: PathBuf,
    pub formal_alloy: PathBuf,
    pub formal_lean: PathBuf,
    pub formal_lynx: PathBuf,
    pub formal_kani: PathBuf,
    pub formal_anneal: PathBuf,
    pub generative: PathBuf,
    pub pbt: PathBuf,
    pub pbt_tear: PathBuf,
    pub fuzz: PathBuf,
    pub ui_fuzz: PathBuf,
    pub ui_fuzz_manifest: PathBuf,
    pub ui_fuzz_specs: PathBuf,
    pub ui_fuzz_traces: PathBuf,
    pub mutants: PathBuf,
    pub codemods: PathBuf,
    pub codemods_config: PathBuf,
    pub codemods_rules: PathBuf,
    pub codemods_tests: PathBuf,
    pub baselines: PathBuf,
    pub contracts: PathBuf,
    pub replay: PathBuf,
    pub rule_evals: PathBuf,
    pub worktree: PathBuf,
    pub cache: PathBuf,
}

impl StorePaths {
    pub fn new(root: PathBuf) -> Self {
        let formal = root.join("formal");
        let generative = root.join("generative");
        let pbt = generative.join("pbt");
        let ui_fuzz = generative.join("ui-fuzz");
        let codemods = root.join("codemods");
        Self {
            repo_json: root.join("repo.json"),
            formal_manifest: formal.join("manifest.toml"),
            formal_tla: formal.join("tla"),
            formal_tla_ts: formal.join("tla-ts"),
            formal_tla_py: formal.join("tla-py"),
            formal_quint: formal.join("quint"),
            formal_smt: formal.join("smt"),
            formal_alloy: formal.join("alloy"),
            formal_lean: formal.join("lean"),
            formal_lynx: formal.join("lynx"),
            formal_kani: formal.join("kani"),
            formal_anneal: formal.join("anneal"),
            formal,
            pbt_tear: pbt.join("tear"),
            pbt,
            fuzz: generative.join("fuzz"),
            ui_fuzz_manifest: ui_fuzz.join("manifest.toml"),
            ui_fuzz_specs: ui_fuzz.join("specs"),
            ui_fuzz_traces: ui_fuzz.join("traces"),
            ui_fuzz,
            mutants: generative.join("mutants"),
            generative,
            codemods_config: codemods.join("sgconfig.yml"),
            codemods_rules: codemods.join("rules"),
            codemods_tests: codemods.join("tests"),
            codemods,
            baselines: root.join("baselines"),
            contracts: root.join("contracts"),
            replay: root.join("replay"),
            rule_evals: root.join("rule-evals"),
            worktree: root.join("worktree"),
            cache: root.join("cache"),
            root,
        }
    }

    /// Create all store subdirectories (idempotent; does not create `worktree/` until needed).
    pub fn ensure_layout(&self) -> Result<(), String> {
        let dirs = [
            &self.root,
            &self.formal,
            &self.formal_tla,
            &self.formal_tla_ts,
            &self.formal_tla_py,
            &self.formal_quint,
            &self.formal_smt,
            &self.formal_alloy,
            &self.formal_lean,
            &self.formal_lynx,
            &self.formal_kani,
            &self.formal_anneal,
            &self.generative,
            &self.pbt,
            &self.pbt_tear,
            &self.fuzz,
            &self.ui_fuzz,
            &self.ui_fuzz_specs,
            &self.ui_fuzz_traces,
            &self.mutants,
            &self.codemods,
            &self.codemods_rules,
            &self.codemods_tests,
            &self.baselines,
            &self.contracts,
            &self.replay,
            &self.rule_evals,
            &self.cache,
        ];
        for dir in dirs {
            std::fs::create_dir_all(dir).map_err(|err| format!("create verify-store dir {}: {err}", dir.display()))?;
        }
        Ok(())
    }
}

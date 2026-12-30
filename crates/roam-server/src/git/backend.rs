use super::parser::{hash_line_content, parse_unified_diff, synthesize_untracked_file_diff};
use super::types::{
    BaseResolution, FileDiff, GitReviewError, RepoStack, RepoTarget, RevisionEntry, RevisionQuery, STACK_MAX,
    VcsBackendKind, VcsRevisionKind, WorkingSummary,
};
use std::path::{Component, Path};
use std::process::Command;

pub trait VcsBackend: Send + Sync {
    fn kind(&self) -> VcsBackendKind;
    fn resolve_stack(&self, target: &RepoTarget) -> Result<RepoStack, GitReviewError>;
    fn read_diff(&self, target: &RepoTarget, query: &RevisionQuery) -> Result<Vec<FileDiff>, GitReviewError>;
    fn read_file_lines(
        &self,
        target: &RepoTarget,
        rel_path: &str,
        revision: &str,
    ) -> Result<Option<Vec<String>>, GitReviewError>;
}

#[derive(Clone, Debug, Default)]
pub struct GitVcsBackend;

struct GitOutput {
    ok: bool,
    stdout: String,
    stderr: String,
}

fn run_git(repo: &Path, args: &[&str]) -> Result<GitOutput, GitReviewError> {
    let output = Command::new("git")
        .arg("--no-pager")
        .arg("-c")
        .arg("diff.mnemonicPrefix=false")
        .arg("-c")
        .arg("core.quotepath=false")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|err| GitReviewError::GitFailed(format!("failed to invoke git: {err}")))?;
    Ok(GitOutput {
        ok: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

pub fn validate_relative_path(raw: &str) -> Result<&str, GitReviewError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains('\0') {
        return Err(GitReviewError::InvalidRequest(
            "invalid repository relative path".to_owned(),
        ));
    }
    for comp in Path::new(trimmed).components() {
        if matches!(comp, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
            return Err(GitReviewError::InvalidRequest(
                "path traversal is not allowed".to_owned(),
            ));
        }
    }
    Ok(trimmed)
}

pub fn normalize_remote_path(raw: &str) -> Result<String, GitReviewError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("..") || trimmed.contains('\0') {
        return Err(GitReviewError::InvalidRequest("invalid remote path".to_owned()));
    }
    let valid = trimmed.starts_with("ssh://") || (trimmed.contains(":/") && !trimmed.contains(' '));
    if !valid {
        return Err(GitReviewError::InvalidRequest(
            "remote path must be ssh://host/path or host:/path".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn ensure_git_repo(repo: &Path) -> Result<String, GitReviewError> {
    if !repo.is_dir() {
        return Err(GitReviewError::NotFound(format!(
            "repository directory not found: {}",
            repo.display()
        )));
    }
    let top = run_git(repo, &["rev-parse", "--show-toplevel"])?;
    if !top.ok {
        return Err(GitReviewError::GitFailed(format!(
            "not a git repository: {}",
            top.stderr.trim()
        )));
    }
    Ok(top.stdout.trim().to_owned())
}

fn try_merge_base(repo: &Path, candidate: &str) -> Result<Option<String>, GitReviewError> {
    let exists = run_git(repo, &["rev-parse", "--verify", "--quiet", candidate])?;
    if !exists.ok {
        return Ok(None);
    }
    let mb = run_git(repo, &["merge-base", candidate, "HEAD"])?;
    let oid = mb.stdout.trim();
    Ok((mb.ok && !oid.is_empty()).then(|| oid.to_owned()))
}

pub(crate) fn resolve_base(
    repo: &Path,
    requested: Option<&str>,
    has_head: bool,
) -> Result<BaseResolution, GitReviewError> {
    if !has_head {
        return Ok(BaseResolution {
            requested: requested.map(ToOwned::to_owned),
            resolved_ref: None,
            merge_base_oid: None,
            missing: requested.is_some(),
            warning: Some("repository has an unborn HEAD".to_owned()),
        });
    }
    if let Some(req_ref) = requested {
        let oid = try_merge_base(repo, req_ref)?;
        let missing = oid.is_none();
        return Ok(BaseResolution {
            requested: Some(req_ref.to_owned()),
            resolved_ref: (!missing).then(|| req_ref.to_owned()),
            merge_base_oid: oid,
            missing,
            warning: missing.then(|| format!("base ref '{req_ref}' not found or has no common ancestor")),
        });
    }
    for candidate in ["main", "master", "origin/main", "origin/master"] {
        if let Some(oid) = try_merge_base(repo, candidate)? {
            return Ok(BaseResolution {
                requested: None,
                resolved_ref: Some(candidate.to_owned()),
                merge_base_oid: Some(oid),
                missing: false,
                warning: None,
            });
        }
    }
    Ok(BaseResolution {
        requested: None,
        resolved_ref: None,
        merge_base_oid: None,
        missing: true,
        warning: Some("no default base branch found; listing commits from root".to_owned()),
    })
}

fn parse_commit_line(line: &str) -> Option<RevisionEntry> {
    let mut parts = line.split('\x1f');
    let id = parts.next()?.trim().to_owned();
    let short = parts.next()?.trim().to_owned();
    let parents: Vec<String> = parts.next()?.split_whitespace().map(ToOwned::to_owned).collect();
    let title = parts.next()?.trim().to_owned();
    let author = parts.next()?.trim().to_owned();
    let ts_sec: u64 = parts.next()?.trim().parse().unwrap_or(0);
    Some(RevisionEntry {
        id,
        short,
        kind: VcsRevisionKind::Commit,
        title,
        author,
        timestamp_ms: ts_sec.saturating_mul(1000),
        is_merge: parents.len() > 1,
        parents,
    })
}

pub(crate) fn load_commit_stack(
    repo: &Path,
    merge_base: Option<&str>,
) -> Result<(Vec<RevisionEntry>, bool), GitReviewError> {
    let range = merge_base.map_or_else(|| "HEAD".to_owned(), |b| format!("{b}..HEAD"));
    let out = run_git(
        repo,
        &[
            "log",
            "--reverse",
            "--format=%H%x1f%h%x1f%P%x1f%s%x1f%an%x1f%ct",
            &range,
        ],
    )?;
    if !out.ok {
        return Err(GitReviewError::GitFailed(format!(
            "git log failed: {}",
            out.stderr.trim()
        )));
    }
    let mut entries: Vec<RevisionEntry> = out.stdout.lines().filter_map(parse_commit_line).collect();
    let cut = entries.len() > STACK_MAX;
    if cut {
        entries = entries.split_off(entries.len().saturating_sub(STACK_MAX));
    }
    Ok((entries, cut))
}

fn summarize_porcelain(porcelain: &str) -> (WorkingSummary, WorkingSummary) {
    let mut staged = 0usize;
    let mut working = 0usize;
    for line in porcelain.lines() {
        let bytes = line.as_bytes();
        if bytes.len() < 2 {
            continue;
        }
        if bytes[0] == b'?' && bytes[1] == b'?' {
            working = working.saturating_add(1);
            continue;
        }
        staged = staged.saturating_add(usize::from(bytes[0] != b' '));
        working = working.saturating_add(usize::from(bytes[1] != b' '));
    }
    (
        WorkingSummary {
            file_count: staged,
            has_changes: staged > 0,
        },
        WorkingSummary {
            file_count: working,
            has_changes: working > 0,
        },
    )
}

struct HeadState {
    oid: Option<String>,
    branch: String,
    unborn: bool,
    detached: bool,
}

fn read_head_state(repo: &Path) -> Result<HeadState, GitReviewError> {
    let head_res = run_git(repo, &["rev-parse", "--verify", "--quiet", "HEAD"])?;
    let oid = head_res
        .ok
        .then(|| head_res.stdout.trim().to_owned())
        .filter(|s| !s.is_empty());
    let unborn = oid.is_none();
    let sym_res = run_git(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let branch = if sym_res.ok {
        sym_res.stdout.trim().to_owned()
    } else {
        String::new()
    };
    Ok(HeadState {
        oid,
        detached: !unborn && branch.is_empty(),
        branch,
        unborn,
    })
}

fn build_diff_args<'a>(rev: &'a str, filter: Option<&'a str>) -> Result<Vec<&'a str>, GitReviewError> {
    let mut args = match rev {
        "working" | "" => vec!["diff", "-M", "-C", "--no-color"],
        "staged" => vec!["diff", "--cached", "-M", "-C", "--no-color"],
        commit_id => {
            if commit_id.starts_with('-') || commit_id.contains("..") {
                return Err(GitReviewError::InvalidRequest("invalid revision identifier".to_owned()));
            }
            vec![
                "show",
                "--first-parent",
                "-m",
                "--format=",
                "-M",
                "-C",
                "--no-color",
                commit_id,
            ]
        }
    };
    if let Some(path) = filter {
        args.push("--");
        args.push(path);
    }
    Ok(args)
}

fn append_untracked_diffs(
    repo: &Path,
    query: &RevisionQuery,
    filter: Option<&str>,
    files: &mut Vec<FileDiff>,
) -> Result<(), GitReviewError> {
    let mut args = vec!["ls-files", "--others", "--exclude-standard"];
    if let Some(path) = filter {
        args.push("--");
        args.push(path);
    }
    let out = run_git(repo, &args)?;
    if !out.ok {
        return Ok(());
    }
    for rel in out.stdout.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(valid) = validate_relative_path(rel)
            && let Ok(bytes) = std::fs::read(repo.join(valid))
        {
            files.push(synthesize_untracked_file_diff(
                valid,
                &bytes,
                "working",
                query.max_bytes,
                query.max_lines,
            ));
        }
    }
    Ok(())
}

impl VcsBackend for GitVcsBackend {
    fn kind(&self) -> VcsBackendKind {
        VcsBackendKind::Git
    }

    fn resolve_stack(&self, target: &RepoTarget) -> Result<RepoStack, GitReviewError> {
        let repo_root = ensure_git_repo(&target.local_path)?;
        let remote_path = target.remote_path.as_deref().map(normalize_remote_path).transpose()?;
        let head = read_head_state(&target.local_path)?;
        let base = resolve_base(&target.local_path, target.base_ref.as_deref(), !head.unborn)?;
        let (commits, cut) = if head.unborn {
            (Vec::new(), false)
        } else {
            load_commit_stack(&target.local_path, base.merge_base_oid.as_deref())?
        };
        let status_out = run_git(
            &target.local_path,
            &["status", "--porcelain=v1", "--untracked-files=all"],
        )?;
        let (staged, working) = summarize_porcelain(&status_out.stdout);
        let fp = format!("{}|{}", head.oid.as_deref().unwrap_or("unborn"), status_out.stdout);

        Ok(RepoStack {
            backend: VcsBackendKind::Git,
            repo_root,
            remote_path,
            branch: head.branch,
            head_oid: head.oid,
            unborn_head: head.unborn,
            detached_head: head.detached,
            has_merge_commits: commits.iter().any(|c| c.is_merge),
            worktree_changed: staged.has_changes || working.has_changes,
            worktree_fingerprint: hash_line_content(&fp),
            base,
            commits,
            cut,
            staged,
            working,
        })
    }

    fn read_diff(&self, target: &RepoTarget, query: &RevisionQuery) -> Result<Vec<FileDiff>, GitReviewError> {
        let _ = ensure_git_repo(&target.local_path)?;
        let filter = query.file_path.as_deref().map(validate_relative_path).transpose()?;
        let rev = query.revision.trim();
        let args = build_diff_args(rev, filter)?;
        let out = run_git(&target.local_path, &args)?;
        if !out.ok {
            return Err(GitReviewError::GitFailed(format!(
                "git diff failed: {}",
                out.stderr.trim()
            )));
        }
        let rev_label = if rev.is_empty() { "working" } else { rev };
        let mut files = parse_unified_diff(&out.stdout, rev_label, query.max_bytes, query.max_lines);
        if rev_label == "working" {
            append_untracked_diffs(&target.local_path, query, filter, &mut files)?;
        }
        Ok(files)
    }

    fn read_file_lines(
        &self,
        target: &RepoTarget,
        rel_path: &str,
        revision: &str,
    ) -> Result<Option<Vec<String>>, GitReviewError> {
        let _ = ensure_git_repo(&target.local_path)?;
        let clean = validate_relative_path(rel_path)?;
        let rev = revision.trim();
        if rev.is_empty() || rev == "working" {
            return match std::fs::read_to_string(target.local_path.join(clean)) {
                Ok(text) => Ok(Some(text.lines().map(ToOwned::to_owned).collect())),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(GitReviewError::GitFailed(format!("read file failed: {err}"))),
            };
        }
        if rev.starts_with('-') || rev.contains("..") {
            return Err(GitReviewError::InvalidRequest("invalid revision identifier".to_owned()));
        }
        let spec = if rev == "staged" {
            format!(":{clean}")
        } else {
            format!("{rev}:{clean}")
        };
        let out = run_git(&target.local_path, &["show", &spec])?;
        Ok(out.ok.then(|| out.stdout.lines().map(ToOwned::to_owned).collect()))
    }
}

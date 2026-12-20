use delegation::host::merged_setup;
use delegation::worktrees::clove::{
    CloveMode, CloveNewRequest, is_clove_managed, parse_clove_new_path, remove_clove_worktree_with,
    repo_fits_clove, try_create_clove_worktree_with,
};
use delegation::worktrees::{
    CreateWorktreeOptions, WorktreeSetup, create_child_worktree, remove_child_worktree,
};
use std::path::{Path, PathBuf};
use std::process::Command;

fn tempdir() -> crate::common::TempDir {
    crate::common::TempDir::new_in(&jsrt::fs::temp_dir(), "clove")
}

#[cfg(unix)]
fn write_fake_clove(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write fake clove");
    let mut perms = std::fs::metadata(&path)
        .expect("stat fake clove")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod fake clove");
    path
}

#[cfg(unix)]
fn write_fake_managed_clove(
    dir: &Path,
    name: &str,
    log_file: &Path,
    repo: &Path,
    clone_out: &Path,
) -> PathBuf {
    let canonical_repo = std::fs::canonicalize(repo).unwrap();
    write_fake_clove(
        dir,
        name,
        &format!(
            r#"echo "$@" >> "{log}"
case "$1" in
  repos)
    printf '[{{"name":"repo","root":"{root}"}}]\n'
    exit 0
    ;;
  new)
    printf '{{"path":"{clone}","branch":"ultron/s/w"}}\n'
    exit 0
    ;;
  remove)
    exit 0
    ;;
esac
exit 1"#,
            log = log_file.display(),
            root = canonical_repo.display(),
            clone = clone_out.display(),
        ),
    )
}

fn init_git_repo(dir: &Path) {
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test"],
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .expect("git init");
        assert!(status.success(), "git {args:?} failed");
    }
    std::fs::write(dir.join("README.md"), "hello\n").expect("write readme");
    let add = Command::new("git")
        .args(["add", "README.md"])
        .current_dir(dir)
        .status()
        .expect("git add");
    assert!(add.success());
    let commit = Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(dir)
        .status()
        .expect("git commit");
    assert!(commit.success());
}

#[test]
fn clove_mode_parses_known_values_and_rejects_unknown() {
    assert_eq!(CloveMode::default(), CloveMode::Auto);
    assert_eq!(CloveMode::parse("auto"), Some(CloveMode::Auto));
    assert_eq!(CloveMode::parse(" AUTO "), Some(CloveMode::Auto));
    assert_eq!(CloveMode::parse("always"), Some(CloveMode::Always));
    assert_eq!(CloveMode::parse("on"), Some(CloveMode::Always));
    assert_eq!(CloveMode::parse("off"), Some(CloveMode::Off));
    assert_eq!(CloveMode::parse("never"), Some(CloveMode::Off));
    assert_eq!(CloveMode::parse("bogus"), None);
}

#[test]
fn repo_fits_clove_distinguishes_js_monorepo_rust_only_and_worktree_count() {
    let dir = tempdir();
    assert!(!repo_fits_clove(dir.path(), 0));
    assert!(!repo_fits_clove(dir.path(), 4));
    assert!(repo_fits_clove(dir.path(), 5));

    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\n",
    )
    .unwrap();
    assert!(!repo_fits_clove(dir.path(), 0));
    assert!(!repo_fits_clove(dir.path(), 8));

    std::fs::write(dir.path().join("pnpm-lock.yaml"), "lockfileVersion: 9\n").unwrap();
    assert!(repo_fits_clove(dir.path(), 0));

    for marker in [
        "package-lock.json",
        "yarn.lock",
        "bun.lock",
        "bun.lockb",
        "pnpm-workspace.yaml",
        "turbo.json",
    ] {
        let sub = tempdir();
        std::fs::write(sub.path().join(marker), "").unwrap();
        assert!(
            repo_fits_clove(sub.path(), 0),
            "expected {marker} to fit clove"
        );
    }
}

#[test]
fn parse_clove_new_path_handles_supported_json_shapes() {
    assert_eq!(
        parse_clove_new_path(r#"{"path":"/clones/a","branch":"ultron/s/a"}"#),
        Some(PathBuf::from("/clones/a"))
    );
    assert_eq!(
        parse_clove_new_path(r#"{"dir":"/clones/b"}"#),
        Some(PathBuf::from("/clones/b"))
    );
    assert_eq!(
        parse_clove_new_path(r#"{"clone":{"path":"/clones/c"}}"#),
        Some(PathBuf::from("/clones/c"))
    );
    assert_eq!(parse_clove_new_path(r#"{"path":"   "}"#), None);
    assert_eq!(parse_clove_new_path("not json"), None);
}

#[cfg(unix)]
#[test]
fn fake_clove_happy_path_fallback_and_remove() {
    let dir = tempdir();
    let repo = dir.path().join("repo");
    let clone_out = dir.path().join("clove-clone-1");
    let log_file = dir.path().join("clove.log");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&clone_out).unwrap();
    std::fs::write(repo.join("pnpm-lock.yaml"), "").unwrap();

    let canonical_repo = std::fs::canonicalize(&repo).unwrap();
    let fake_ok = write_fake_managed_clove(dir.path(), "clove-ok", &log_file, &repo, &clone_out);

    assert!(is_clove_managed(&fake_ok, &repo));

    let req_off = CloveNewRequest {
        repo_root: &repo,
        id: "id-off",
        branch: "ultron/s/off",
        base: "HEAD",
        mode: CloveMode::Off,
        worktree_count: 0,
    };
    assert_eq!(try_create_clove_worktree_with(&fake_ok, &req_off), None);

    let req_ok = CloveNewRequest {
        repo_root: &repo,
        id: "id-1",
        branch: "ultron/s/w",
        base: "deadbeef",
        mode: CloveMode::Auto,
        worktree_count: 0,
    };
    assert_eq!(
        try_create_clove_worktree_with(&fake_ok, &req_ok),
        Some(clone_out)
    );

    assert!(remove_clove_worktree_with(&fake_ok, &repo, "id-1", false));
    assert!(remove_clove_worktree_with(&fake_ok, &repo, "id-1", true));

    let logged = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        logged.contains("new --no-fetch --json -n id-1 -b deadbeef -C"),
        "unexpected new args: {logged}"
    );
    assert!(
        logged.contains("remove --force --purge --keep-branch -C"),
        "expected --keep-branch when delete_branch=false: {logged}"
    );
    assert!(
        logged
            .lines()
            .any(|l| l.starts_with("remove --force --purge -C ")),
        "expected no --keep-branch when delete_branch=true: {logged}"
    );

    let fake_fail = write_fake_clove(
        dir.path(),
        "clove-fail",
        &format!(
            r#"case "$1" in
  repos)
    printf '[{{"name":"repo","root":"{root}"}}]
'
    exit 0
    ;;
  new)
    exit 1
    ;;
  remove)
    exit 1
    ;;
esac
exit 1"#,
            root = canonical_repo.display(),
        ),
    );
    assert_eq!(try_create_clove_worktree_with(&fake_fail, &req_ok), None);
    assert!(!remove_clove_worktree_with(&fake_fail, &repo, "id-1", true));

    let fake_unmanaged = write_fake_clove(dir.path(), "clove-unmanaged", "exit 1");
    let req_always = CloveNewRequest {
        repo_root: &repo,
        id: "id-2",
        branch: "ultron/s/w2",
        base: "HEAD",
        mode: CloveMode::Always,
        worktree_count: 10,
    };
    assert_eq!(
        try_create_clove_worktree_with(&fake_unmanaged, &req_always),
        None
    );
}

#[cfg(unix)]
#[test]
fn is_clove_managed_only_checks_repos_and_never_invokes_ls() {
    let dir = tempdir();
    let repo = dir.path().join("unmanaged");
    let other = dir.path().join("other");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let canonical_other = std::fs::canonicalize(&other).unwrap();

    let empty_log = dir.path().join("empty.log");
    let fake_empty = write_fake_clove(
        dir.path(),
        "clove-empty",
        &format!(
            r#"echo "$@" >> "{log}"
case "$1" in
  repos)
    printf '[]
'
    exit 0
    ;;
  ls)
    printf '[]
'
    exit 0
    ;;
esac
exit 1"#,
            log = empty_log.display(),
        ),
    );
    assert!(!is_clove_managed(&fake_empty, &repo));
    let logged = std::fs::read_to_string(&empty_log).unwrap();
    assert_eq!(
        logged.trim(),
        "repos --json",
        "expected only repos --json, got: {logged}"
    );

    let other_log = dir.path().join("other.log");
    let fake_other = write_fake_clove(
        dir.path(),
        "clove-other",
        &format!(
            r#"echo "$@" >> "{log}"
case "$1" in
  repos)
    printf '[{{"name":"other","root":"{root}"}}]
'
    exit 0
    ;;
  ls)
    printf '[]
'
    exit 0
    ;;
esac
exit 1"#,
            log = other_log.display(),
            root = canonical_other.display(),
        ),
    );
    assert!(!is_clove_managed(&fake_other, &repo));
    let logged = std::fs::read_to_string(&other_log).unwrap();
    assert_eq!(
        logged.trim(),
        "repos --json",
        "expected only repos --json, got: {logged}"
    );
}

#[cfg(unix)]
#[test]
fn auto_mode_skips_clove_for_non_fitting_rust_repo_and_always_mode_overrides() {
    let dir = tempdir();
    let repo = dir.path().join("rust-only");
    let clone_out = dir.path().join("clove-rust-clone");
    let log_file = dir.path().join("clove-rust.log");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&clone_out).unwrap();
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    let fake = write_fake_managed_clove(dir.path(), "clove-rust", &log_file, &repo, &clone_out);

    let req_auto = CloveNewRequest {
        repo_root: &repo,
        id: "id-rust-auto",
        branch: "ultron/s/ra",
        base: "HEAD",
        mode: CloveMode::Auto,
        worktree_count: 10,
    };
    assert_eq!(try_create_clove_worktree_with(&fake, &req_auto), None);
    assert!(
        !log_file.exists(),
        "Auto mode on non-fitting Rust-only repo must not spawn clove"
    );

    let req_always = CloveNewRequest {
        repo_root: &repo,
        id: "id-rust-always",
        branch: "ultron/s/r",
        base: "HEAD",
        mode: CloveMode::Always,
        worktree_count: 0,
    };
    assert_eq!(
        try_create_clove_worktree_with(&fake, &req_always),
        Some(clone_out)
    );
    let logged = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        logged.contains("repos --json"),
        "expected repos check: {logged}"
    );
    assert!(
        logged.contains("new --no-fetch --json -n id-rust-always"),
        "expected new call: {logged}"
    );
}

#[test]
fn merged_setup_allows_explicit_auto_to_override_off_or_always() {
    let default_off = WorktreeSetup {
        clove: Some(CloveMode::Off),
        ..WorktreeSetup::default()
    };
    let spawn_auto = WorktreeSetup {
        clove: Some(CloveMode::Auto),
        ..WorktreeSetup::default()
    };
    assert_eq!(
        merged_setup(Some(&default_off), Some(&spawn_auto)).clove,
        Some(CloveMode::Auto)
    );

    let default_always = WorktreeSetup {
        clove: Some(CloveMode::Always),
        ..WorktreeSetup::default()
    };
    assert_eq!(
        merged_setup(Some(&default_always), Some(&spawn_auto)).clove,
        Some(CloveMode::Auto)
    );

    let spawn_unspecified = WorktreeSetup::default();
    assert_eq!(
        merged_setup(Some(&default_off), Some(&spawn_unspecified)).clove,
        Some(CloveMode::Off)
    );
}

#[test]
fn create_child_worktree_falls_back_to_git_when_unmanaged_by_clove() {
    let dir = tempdir();
    init_git_repo(dir.path());
    let setup = WorktreeSetup {
        clove: Some(CloveMode::Auto),
        ..WorktreeSetup::default()
    };
    let record = create_child_worktree(&CreateWorktreeOptions {
        cwd: dir.path(),
        session_id: "sess1",
        name: "worker",
        setup: Some(&setup),
        now: 1.0,
    })
    .expect("fallback to git worktree should succeed");
    assert_eq!(record.clove_name, None);
    assert!(Path::new(&record.path).is_dir());
    remove_child_worktree(&record, true);
    assert!(!Path::new(&record.path).exists());
}

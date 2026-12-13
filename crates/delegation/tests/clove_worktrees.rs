use delegation::worktrees::clove::{
    CloveMode, CloveNewRequest, is_clove_managed, parse_clove_new_path, remove_clove_worktree_with, repo_fits_clove,
    try_create_clove_worktree_with,
};
use delegation::worktrees::{CreateWorktreeOptions, WorktreeSetup, create_child_worktree, remove_child_worktree};
use std::path::{Path, PathBuf};
use std::process::Command;

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(jsrt::fs::temp_dir()).expect("create tempdir")
}

#[cfg(unix)]
fn write_fake_clove(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write fake clove");
    let mut perms = std::fs::metadata(&path).expect("stat fake clove").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod fake clove");
    path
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

    std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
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
        assert!(repo_fits_clove(sub.path(), 0), "expected {marker} to fit clove");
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
    let fake_ok = write_fake_clove(
        dir.path(),
        "clove-ok",
        &format!(
            r#"echo "$@" >> "{log}"
case "$1" in
  repos)
    printf '[{{"name":"repo","root":"{root}"}}]
'
    exit 0
    ;;
  new)
    printf '{{"path":"{clone}","branch":"ultron/s/w"}}
'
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
    );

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
    assert_eq!(try_create_clove_worktree_with(&fake_ok, &req_ok), Some(clone_out));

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
        logged.lines().any(|l| l.starts_with("remove --force --purge -C ")),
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
    assert_eq!(try_create_clove_worktree_with(&fake_unmanaged, &req_always), None);
}

#[test]
fn create_child_worktree_falls_back_to_git_when_unmanaged_by_clove() {
    let dir = tempdir();
    init_git_repo(dir.path());
    let setup = WorktreeSetup {
        clove: CloveMode::Auto,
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

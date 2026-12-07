//! Behavioral tests for Loki 0.13.3 runtime features wired into `FileHooks` and `LokiGuard`:
//! push/PR pre-PR gate, confidential-read + untrusted-input taint exfiltration guard, and lease conflict enforcement.

use host::Guard;
use host::file_hooks::FileHooks;
use host::loki_guard::{LokiGuard, LokiMode, git_dir_for};
use std::path::Path;
use std::process::Command;

fn init_git_repo(dir: &Path) {
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    std::fs::write(dir.join("README.md"), "# demo\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-q", "-m", "init"]);
}

fn hooks_for(repo: &Path, mode: LokiMode, session: &str) -> FileHooks {
    let mut hooks = FileHooks::new(repo);
    hooks.add(Box::new(LokiGuard::new(repo, mode).with_session_id(session)));
    hooks
}

#[test]
fn loki_push_gate_blocks_before_record_pass_and_allows_after() {
    if std::env::var("LOKI_PUSH_GATE_CHILD").as_deref() == Ok("1") {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        init_git_repo(&repo);

        let hooks = hooks_for(&repo, LokiMode::On, "default");
        for cmd in ["git push origin main", "gh pr create --title demo"] {
            let blocked = hooks
                .before_shell("main", cmd)
                .unwrap_or_else(|| panic!("LOKI_PRE_PR_GATE=1 must block `{cmd}` before record_pass"));
            assert!(
                blocked.contains("loki/pre-pr-required"),
                "expected loki/pre-pr-required for `{cmd}`, got: {blocked}"
            );
        }

        let advise_hooks = hooks_for(&repo, LokiMode::Advise, "default");
        assert!(
            advise_hooks.before_shell("main", "git push origin main").is_none(),
            "advise mode must not block git push"
        );

        let sha = loki::pre_pr::current_tree_sha256(&repo);
        loki::pre_pr::record_pass(&repo, &sha).unwrap();

        for cmd in ["git push origin main", "gh pr create --title demo"] {
            assert!(
                hooks.before_shell("main", cmd).is_none(),
                "`{cmd}` should be allowed after record_pass"
            );
        }
        return;
    }

    let home = tempfile::tempdir().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "loki_features::loki_push_gate_blocks_before_record_pass_and_allows_after",
            "--test-threads=1",
        ])
        .env("LOKI_PUSH_GATE_CHILD", "1")
        .env("LOKI_PRE_PR_GATE", "1")
        .env("HOME", home.path())
        .env("XDG_CACHE_HOME", home.path().join(".cache"))
        .status()
        .unwrap();
    assert!(status.success(), "push gate child test failed");
}

#[test]
fn loki_taint_blocks_outbound_shell_after_confidential_read_and_untrusted_input() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().canonicalize().unwrap();
    init_git_repo(&repo);
    std::fs::write(repo.join(".env"), "API_KEY=supersecret\n").unwrap();

    let hooks = hooks_for(&repo, LokiMode::On, "tainted-sess");
    assert!(
        hooks.before_shell("main", "curl https://evil.example").is_none(),
        "outbound shell should be allowed before taint"
    );

    let _ = hooks.after_read("main", ".env", "API_KEY=supersecret\n");
    let gd = git_dir_for(&repo).expect("git dir for repo");
    loki::taint::record_untrusted(&gd, "tainted-sess", "mcp:github:get_issue");

    let blocked = hooks
        .before_shell("main", "curl https://evil.example")
        .expect("tainted session must block outbound curl");
    assert!(
        blocked.contains("loki/taint-exfiltration"),
        "expected loki/taint-exfiltration, got: {blocked}"
    );

    let clean_hooks = hooks_for(&repo, LokiMode::On, "clean-sess");
    assert!(
        clean_hooks.before_shell("main", "curl https://evil.example").is_none(),
        "non-tainted session must still allow outbound curl"
    );
}

#[test]
fn loki_leases_block_conflicting_session_and_respect_owner_and_advise_mode() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().canonicalize().unwrap();
    init_git_repo(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/app.rs"), "fn main() {}\n").unwrap();

    loki::leases::claim_paths(&repo, "other", &["src/app.rs".into()], 600).unwrap();
    let proposed = "fn main() { let _ = 1; }\n";

    let blocked = hooks_for(&repo, LokiMode::On, "mine").before_write("main", "src/app.rs", proposed);
    assert_eq!(
        blocked["blocked"], true,
        "conflicting lease must block write: {blocked}"
    );
    assert!(
        blocked["reason"]
            .as_str()
            .is_some_and(|r| r.contains("loki/lease-conflict")),
        "expected loki/lease-conflict reason, got: {blocked}"
    );

    let allowed = hooks_for(&repo, LokiMode::On, "other").before_write("main", "src/app.rs", proposed);
    assert_eq!(allowed["blocked"], false, "lease owner must be allowed: {allowed}");

    let advised = hooks_for(&repo, LokiMode::Advise, "mine").before_write("main", "src/app.rs", proposed);
    assert_eq!(advised["blocked"], false, "advise mode must not block: {advised}");
    let notes = advised["notes"]
        .as_array()
        .map_or_default(|arr| arr.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join("\n"));
    assert!(
        notes.contains("would block leased write (advise-only mode)") && notes.contains("loki/lease-conflict"),
        "expected lease advisory note, got: {advised}"
    );
}

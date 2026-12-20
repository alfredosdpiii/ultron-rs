//! Integration tests for `ultron loki` CLI subcommands (`pre-pr`, `attest`, `conventions`, `explain`, `leases`).

use crate::json_ext::JsonExt;
use ultron_json::JsonValue as Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn ultron_in(cwd: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ultron"))
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("ULTRON_HINDSIGHT_URL", "off")
        .env("ULTRON_LSP", "off")
        .env("ULTRON_MEMORANTADO_URL", "off")
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(config::paths::ENV_AGENT_DIR, home.join("agent"))
        .env(config::paths::ENV_SERVER_DIR, home.join("server"))
        .output()
        .unwrap()
}

fn setup_repo() -> (crate::test_temp::TempDir, PathBuf, PathBuf) {
    let tmp = crate::test_temp::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&repo)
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
    std::fs::write(repo.join("README.md"), "# demo\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-q", "-m", "init"]);
    (tmp, home, repo)
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn loki_cli_help_lists_subcommands() {
    let tmp = crate::test_temp::tempdir().unwrap();
    let out = ultron_in(tmp.path(), tmp.path(), &["loki", "--help"]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    for sub in ["pre-pr", "attest", "conventions", "explain", "leases"] {
        assert!(text.contains(sub), "help missing `{sub}`:\n{text}");
    }
}

#[test]
fn loki_cli_pre_pr_runs_writes_attestation_and_blocks_unpaired_prod_diff() {
    let (_tmp, home, repo) = setup_repo();

    let pass = ultron_in(&repo, &home, &["loki", "pre-pr", "--base", "HEAD", "--json"]);
    assert_eq!(
        pass.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout(&pass),
        stderr(&pass)
    );
    let doc: Value = ultron_json::from_json_str(&stdout(&pass)).expect("valid pre-pr json");
    assert_eq!(doc.at("passed"), true, "{doc}");
    assert!(
        doc.at("tree_sha256").as_str().is_some_and(|s| !s.is_empty()),
        "missing tree_sha256: {doc}"
    );

    let attestation_path = repo.join(".git/ultron-review/pre-pr-attestation.json");
    assert!(
        attestation_path.is_file(),
        "expected attestation at {}",
        attestation_path.display()
    );
    let envelope: Value = ultron_json::from_json_str(&std::fs::read_to_string(&attestation_path).unwrap()).unwrap();
    let policy_sha = loki::attest::policy_bundle_sha256(&repo);
    let verified = loki::attest::verify_envelope(&envelope, None, Some(&policy_sha)).expect("valid attestation");
    assert!(verified.passed);

    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/feature.rs"),
        "pub fn compute(x: i32) -> Result<i32, &'static str> {\n    if x < 0 {\n        return Err(\"neg\");\n    }\n    Ok(x + 1)\n}\n",
    )
    .unwrap();
    let status = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["add", "src/feature.rs"])
        .status()
        .unwrap();
    assert!(status.success());

    let fail = ultron_in(&repo, &home, &["loki", "pre-pr", "--base", "HEAD"]);
    assert_eq!(
        fail.status.code(),
        Some(2),
        "unpaired production diff must exit 2; stdout: {}\nstderr: {}",
        stdout(&fail),
        stderr(&fail)
    );
    let combined = format!("{}\n{}", stdout(&fail), stderr(&fail));
    assert!(
        combined.contains("BLOCK:"),
        "expected BLOCK: output for unpaired diff, got:\n{combined}"
    );
}

#[test]
fn loki_cli_attest_builds_and_verifies_envelope() {
    let (tmp, home, repo) = setup_repo();
    let out_file = tmp.path().join("attest.json");

    let build = ultron_in(&repo, &home, &["loki", "attest", "--out", out_file.to_str().unwrap()]);
    assert_eq!(
        build.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout(&build),
        stderr(&build)
    );
    assert!(out_file.is_file(), "attestation file should be written");

    let verify = ultron_in(
        &repo,
        &home,
        &["loki", "attest", "--verify", out_file.to_str().unwrap()],
    );
    assert_eq!(
        verify.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout(&verify),
        stderr(&verify)
    );
    assert!(
        stdout(&verify).contains("VERIFIED"),
        "expected VERIFIED output, got: {}",
        stdout(&verify)
    );

    let tampered = tmp.path().join("tampered.json");
    std::fs::write(&tampered, r#"{"payloadType":"wrong","payload":"","signatures":[]}"#).unwrap();
    let bad = ultron_in(
        &repo,
        &home,
        &["loki", "attest", "--verify", tampered.to_str().unwrap()],
    );
    assert_eq!(bad.status.code(), Some(2), "tampered attestation must exit 2");
}

#[test]
fn loki_cli_leases_claim_list_and_release() {
    let (_tmp, home, repo) = setup_repo();

    let claim = ultron_in(
        &repo,
        &home,
        &[
            "loki",
            "leases",
            "claim",
            "--session",
            "agent-a",
            "--ttl",
            "300",
            "src/lib.rs",
        ],
    );
    assert_eq!(claim.status.code(), Some(0), "stderr: {}", stderr(&claim));

    let listed = ultron_in(&repo, &home, &["loki", "leases", "list"]);
    assert_eq!(listed.status.code(), Some(0), "stderr: {}", stderr(&listed));
    let text = stdout(&listed);
    assert!(
        text.contains("src/lib.rs") && text.contains("agent-a"),
        "expected active lease in list output:\n{text}"
    );

    let conflict = ultron_in(
        &repo,
        &home,
        &["loki", "leases", "claim", "--session", "agent-b", "src/lib.rs"],
    );
    assert_eq!(
        conflict.status.code(),
        Some(2),
        "conflicting claim must exit 2; stderr: {}",
        stderr(&conflict)
    );

    let release = ultron_in(
        &repo,
        &home,
        &["loki", "leases", "release", "--session", "agent-a", "src/lib.rs"],
    );
    assert_eq!(release.status.code(), Some(0), "stderr: {}", stderr(&release));

    let after = ultron_in(&repo, &home, &["loki", "leases", "list"]);
    assert_eq!(after.status.code(), Some(0), "stderr: {}", stderr(&after));
    assert!(
        !stdout(&after).contains("src/lib.rs"),
        "released lease should no longer be listed:\n{}",
        stdout(&after)
    );
}

#[test]
fn loki_cli_conventions_and_explain_succeed() {
    let (_tmp, home, repo) = setup_repo();

    let conv = ultron_in(&repo, &home, &["loki", "conventions", "--json"]);
    assert_eq!(conv.status.code(), Some(0), "stderr: {}", stderr(&conv));
    let _: Value = ultron_json::from_json_str(&stdout(&conv)).expect("conventions --json should output valid JSON");

    let explain = ultron_in(&repo, &home, &["loki", "explain", "--limit", "5"]);
    assert_eq!(explain.status.code(), Some(0), "stderr: {}", stderr(&explain));
}

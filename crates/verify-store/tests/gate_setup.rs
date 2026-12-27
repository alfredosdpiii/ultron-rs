use super::{git, write_fake_tear_script};
use std::path::Path;
use std::process::Command;
use verify_store::VerifyStore;

fn write_ci_workflow(repo: &Path, runs: &[&str]) {
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    let steps: String = runs.iter().map(|cmd| format!("      - run: {cmd}\n")).collect();
    std::fs::write(
        repo.join(".github/workflows/ci.yml"),
        format!("jobs:\n  audit:\n    steps:\n{steps}"),
    )
    .unwrap();
}

#[test]
fn hermetic_ci_missing_tool_and_network_step_are_not_checked_while_exit_nonzero_blocks() {
    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    write_ci_workflow(
        repo.path(),
        &[
            "pytestx-missing-tool -q",
            "pip-audit -r requirements.lock",
            "cargo test --manifest-path missing/Cargo.toml",
        ],
    );
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    let outcome = verify_store::hermetic::run_hermetic_ci(repo.path(), &store.paths);
    assert_eq!(
        outcome.blocking.len(),
        1,
        "only the real failure blocks: {:?}",
        outcome.blocking
    );
    assert!(outcome.blocking[0].contains("cargo test"), "{:?}", outcome.blocking);
    assert_eq!(outcome.not_checked.len(), 2, "{:?}", outcome.not_checked);
    assert!(
        outcome
            .not_checked
            .iter()
            .any(|line| line.contains("pytestx-missing-tool")),
        "{:?}",
        outcome.not_checked
    );
    assert!(
        outcome.not_checked.iter().any(|line| line.contains("pip-audit")),
        "{:?}",
        outcome.not_checked
    );
}

#[cfg(unix)]
fn python_repo(repo: &Path, mutmut_body: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(repo.join("src/pkg")).unwrap();
    std::fs::write(repo.join("pyproject.toml"), "[project]\nname = \"pkg\"\n").unwrap();
    std::fs::write(repo.join("src/pkg/app.py"), "def f():\n    return 1\n").unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "base"]);
    std::fs::write(repo.join("src/pkg/app.py"), "def f():\n    return 2\n").unwrap();
    git(repo, &["commit", "-q", "-am", "change"]);
    let bin = repo.join(".venv/bin");
    std::fs::create_dir_all(&bin).unwrap();
    write_fake_tear_script(
        &bin,
        "python",
        &format!("if [ \"$1\" = \"-c\" ]; then exit 0; fi\nprintf '%s\\n' \"$*\" >> \"$0.log\"\n{mutmut_body}"),
    )
}

#[cfg(unix)]
fn mutation_outcome(repo: &Path) -> verify_store::offload::MutationOutcome {
    let store_base = tempfile::tempdir().unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo).unwrap();
    let diff = String::from_utf8(
        Command::new("git")
            .args(["diff", "HEAD~1"])
            .current_dir(repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    verify_store::offload::run_mutation_gate(
        repo,
        &store.paths,
        &store.profile,
        "HEAD~1",
        &diff,
        &["src/pkg/app.py".to_string()],
        &[String::new()],
    )
}

#[cfg(unix)]
#[test]
fn python_mutation_gate_setup_failure_is_not_checked_and_survivor_blocks() {
    let ran = "echo 'Running mutation testing'\necho\necho 'Mutant results'\necho '--------------'";

    let setup = tempfile::tempdir().unwrap();
    python_repo(
        setup.path(),
        "echo 'Traceback (most recent call last):' >&2\n\
         echo '  File \"mutmut/configuration.py\", line 158' >&2\n\
         echo 'FileNotFoundError: Could not figure out where the code to mutate is.' >&2\nexit 1",
    );
    let outcome = mutation_outcome(setup.path());
    assert!(
        outcome.blocking.is_empty(),
        "setup failure must not block: {:?}",
        outcome.blocking
    );
    assert!(
        outcome
            .not_checked
            .iter()
            .any(|line| line.contains("FileNotFoundError")),
        "{:?}",
        outcome.not_checked
    );

    let survived = tempfile::tempdir().unwrap();
    let python = python_repo(
        survived.path(),
        &format!("{ran}\necho '\u{1f389} pkg.app.x_f__mutmut_1'\necho '\u{1f641} pkg.app.x_f__mutmut_2'\nexit 0"),
    );
    let outcome = mutation_outcome(survived.path());
    assert!(
        outcome.blocking.iter().any(|line| line.contains("surviving mutant")),
        "{:?}",
        outcome.blocking
    );
    let log = std::fs::read_to_string(python.with_file_name("python.log")).unwrap_or_default();
    assert!(
        log.contains("-m mutmut run pkg.app.x*"),
        "the repo's own interpreter must run mutmut on the module's mutants, got {log:?}"
    );

    let killed = tempfile::tempdir().unwrap();
    python_repo(
        killed.path(),
        &format!("{ran}\necho '\u{1f389} pkg.app.x_f__mutmut_1'\nexit 0"),
    );
    let outcome = mutation_outcome(killed.path());
    assert!(outcome.blocking.is_empty(), "{:?}", outcome.blocking);
    assert!(outcome.not_checked.is_empty(), "{:?}", outcome.not_checked);
}

#[cfg(unix)]
#[test]
fn verify_gate_carries_hermetic_and_mutmut_not_checked_without_blocking() {
    let repo = tempfile::tempdir().unwrap();
    python_repo(
        repo.path(),
        "echo 'FileNotFoundError: Could not figure out where the code to mutate is.' >&2\nexit 1",
    );
    write_ci_workflow(
        repo.path(),
        &["pytestx-missing-tool -q", "pip-audit -r requirements.lock"],
    );
    let store_base = tempfile::tempdir().unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    let opts = verify_store::gate::VerifyGateOptions {
        base: "HEAD~1".to_string(),
        run_codemods: false,
        run_deadcode: false,
        run_formal: false,
        run_pbt: false,
        run_ui_fuzz: false,
        run_contracts: false,
        run_replay: false,
        run_hermetic_ci: true,
        run_mutations: true,
        run_rule_evals: false,
        offload_hosts: vec![String::new()],
    };
    let report = verify_store::gate::run_verify_gate_with_store(&store, repo.path(), &opts);
    assert!(report.blocking.is_empty(), "{:?}", report.blocking);
    assert!(report.passed());
    for needle in ["pytestx-missing-tool", "pip-audit", "FileNotFoundError"] {
        assert!(
            report.not_checked.iter().any(|line| line.contains(needle)),
            "{needle} missing from {:?}",
            report.not_checked
        );
    }
}

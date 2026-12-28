use super::git;
use std::path::Path;
use verify_store::VerifyStore;
use verify_store::gate::{VerifyGateOptions, VerifyGateReport, run_verify_gate_with_store};

fn deadcode_only() -> VerifyGateOptions {
    VerifyGateOptions {
        base: "main".to_string(),
        run_codemods: false,
        run_deadcode: true,
        run_formal: false,
        run_pbt: false,
        run_ui_fuzz: false,
        run_contracts: false,
        run_replay: false,
        run_hermetic_ci: false,
        run_mutations: false,
        run_rule_evals: false,
        offload_hosts: Vec::new(),
    }
}

fn python_repo(repo: &Path, pyproject: &str) {
    std::fs::write(repo.join("pyproject.toml"), pyproject).unwrap();
    std::fs::write(repo.join("app.py"), "def f(unused_arg):\n    return 1\n").unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "base"]);
}

fn gate(store: &VerifyStore, repo: &Path) -> VerifyGateReport {
    run_verify_gate_with_store(store, repo, &deadcode_only())
}

#[test]
fn deadcode_baseline_written_under_one_root_matches_another_root() {
    let root_a = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    python_repo(root_a.path(), "[project]\nname = \"pkg\"\n");
    let store_a = VerifyStore::open_in(store_base.path(), root_a.path()).unwrap();
    let first = gate(&store_a, root_a.path());
    assert!(first.blocking.is_empty(), "{:?}", first.blocking);
    assert!(store_a.paths.baselines.join("deadcode.ruff.json").is_file());

    let parent = tempfile::tempdir().unwrap();
    let root_b = parent.path().join("linked");
    git(
        root_a.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            root_b.to_str().unwrap(),
            "main",
        ],
    );
    let store_b = VerifyStore::open_in(store_base.path(), &root_b).unwrap();
    assert_eq!(store_a.repo_id, store_b.repo_id);
    let second = gate(&store_b, &root_b);
    assert!(second.blocking.is_empty(), "{:?}", second.blocking);
}

#[test]
fn deadcode_failed_or_unparseable_tool_is_not_checked_and_preserves_baseline() {
    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    python_repo(repo.path(), "[tool.ruff\nbroken =");
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    let baseline = store.paths.baselines.join("deadcode.ruff.json");

    let report = gate(&store, repo.path());
    assert!(report.blocking.is_empty(), "{:?}", report.blocking);
    assert!(
        report.not_checked.iter().any(|line| line.contains("ruff")),
        "{:?}",
        report.not_checked
    );
    assert!(!baseline.exists(), "a failed run wrote a baseline");

    let existing = "[\"ruff:ARG001:app.py:kept\"]\n";
    std::fs::write(&baseline, existing).unwrap();
    let again = gate(&store, repo.path());
    assert!(again.not_checked.iter().any(|line| line.contains("ruff")));
    assert_eq!(std::fs::read_to_string(&baseline).unwrap(), existing);
}

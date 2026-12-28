use super::{git, wait_until_executable, write_fake_tear_script};
use loki::pre_pr::{PrePrReport, WorkflowStep};
use std::path::Path;
use verify_store::VerifyStore;
use verify_store::deadcode::{DeadcodeOutcome, relativize_path, run_deadcode_gate_with_resolver};
use verify_store::gate::{VerifyGateOptions, VerifyGateReport, run_verify_gate_with_store};
use verify_store::hermetic::{extract_redirect_targets, reclassify_skipped_input_ci_failures};
use verify_store::tools::ResolvedCommand;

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

const FAKE_RUFF: &str = r#"printf '['; sep=''
for f in *.py; do
  if grep -q UNUSED "$f"; then
    printf '%s{"code":"F401","filename":"%s/%s","message":"m %s"}' "$sep" "$PWD" "$f" "$f"; sep=,
  fi
done
printf ']'"#;

fn fake_tool(dir: &Path, body: &str) -> ResolvedCommand {
    let program = write_fake_tear_script(dir, "fake-tool", body);
    wait_until_executable(&program);
    ResolvedCommand {
        program: program.to_string_lossy().into_owned(),
        prefix_args: Vec::new(),
    }
}

fn fake_ruff(dir: &Path, tail: &str) -> ResolvedCommand {
    fake_tool(dir, &format!("{FAKE_RUFF}\n{tail}"))
}

fn sweep(store: &VerifyStore, repo: &Path, ruff: &ResolvedCommand, base: Option<&str>) -> DeadcodeOutcome {
    run_deadcode_gate_with_resolver(repo, &store.paths, &store.profile, base, &|spec| {
        (spec.binary == "ruff").then(|| ruff.clone())
    })
}

fn commit_file(repo: &Path, name: &str, body: &str) {
    std::fs::write(repo.join(name), body).unwrap();
    git(repo, &["add", name]);
    git(repo, &["commit", "-q", "-m", name]);
}

#[test]
fn legacy_baseline_from_another_root_is_rebuilt_from_merge_base_and_branch_findings_still_block() {
    let repo = tempfile::tempdir().unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    python_repo(repo.path(), "[project]\nname = \"pkg\"\n");
    commit_file(repo.path(), "old.py", "UNUSED\n");
    git(repo.path(), &["checkout", "-q", "-b", "feature"]);
    commit_file(repo.path(), "new.py", "UNUSED\n");
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    let baseline = store.paths.baselines.join("deadcode.ruff.json");
    std::fs::write(&baseline, "[\"ruff:F401:/elsewhere/clone/old.py:m old.py\"]\n").unwrap();

    let ruff = fake_ruff(scripts.path(), "exit 1");
    let outcome = sweep(&store, repo.path(), &ruff, Some("main"));
    assert_eq!(outcome.blocking.len(), 1, "{outcome:?}");
    assert!(outcome.blocking[0].contains("ruff:F401:new.py:"), "{outcome:?}");
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("rebuilt legacy baseline from main"))
    );
    assert!(std::fs::read_to_string(&baseline).unwrap().contains("\"version\": 2"));
}

#[test]
fn legacy_baseline_without_a_base_is_not_checked_and_left_alone() {
    let repo = tempfile::tempdir().unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    python_repo(repo.path(), "[project]\nname = \"pkg\"\n");
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    let baseline = store.paths.baselines.join("deadcode.ruff.json");
    let legacy = "[\"ruff:F401:/elsewhere/clone/app.py:m app.py\"]\n";
    std::fs::write(&baseline, legacy).unwrap();
    let outcome = sweep(&store, repo.path(), &fake_ruff(scripts.path(), "exit 0"), None);
    assert!(
        outcome
            .not_checked
            .iter()
            .any(|line| line.contains("rebuild from base failed")),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read_to_string(&baseline).unwrap(), legacy);
}

#[test]
fn legacy_baseline_under_this_root_is_migrated_and_empty_run_is_a_valid_baseline() {
    let repo = tempfile::tempdir().unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    python_repo(repo.path(), "[project]\nname = \"pkg\"\n");
    commit_file(repo.path(), "old.py", "UNUSED\n");
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    let baseline = store.paths.baselines.join("deadcode.ruff.json");
    let root = std::fs::canonicalize(repo.path()).unwrap();
    std::fs::write(&baseline, format!("[\"ruff:F401:{}/old.py:m old.py\"]", root.display())).unwrap();
    let ruff = fake_ruff(scripts.path(), "exit 1");
    let outcome = sweep(&store, repo.path(), &ruff, None);
    assert!(outcome.blocking.is_empty(), "{outcome:?}");
    assert!(
        outcome.not_checked.iter().all(|line| line.contains("skylos")),
        "{outcome:?}"
    );
    assert!(
        std::fs::read_to_string(&baseline)
            .unwrap()
            .contains("\"ruff:F401:old.py:m old.py\"")
    );

    std::fs::remove_file(repo.path().join("old.py")).unwrap();
    let clean = fake_ruff(scripts.path(), "exit 0");
    assert!(sweep(&store, repo.path(), &clean, None).blocking.is_empty());
    assert!(std::fs::read_to_string(&baseline).unwrap().contains("\"symbols\": []"));
    std::fs::write(repo.path().join("fresh.py"), "UNUSED\n").unwrap();
    let outcome = sweep(&store, repo.path(), &ruff, None);
    assert_eq!(outcome.blocking.len(), 1, "{outcome:?}");
}

#[test]
fn failed_or_unparseable_tool_runs_are_not_checked_and_never_touch_the_baseline() {
    let repo = tempfile::tempdir().unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    python_repo(repo.path(), "[project]\nname = \"pkg\"\n");
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    let baseline = store.paths.baselines.join("deadcode.ruff.json");
    let kept = "{\"version\": 2, \"symbols\": [\"ruff:F401:app.py:kept\"]}\n";
    for (case, body) in [
        ("exit 2", "printf '[]'; exit 2"),
        ("exit 1 empty", "exit 1"),
        ("exit 1 not json", "echo oops; exit 1"),
        ("exit 1 empty array", "printf '[]'; exit 1"),
        ("exit 0 not json", "echo oops"),
        ("exit 0 wrong type", "echo '{}'"),
    ] {
        let ruff = fake_tool(scripts.path(), body);
        for existing in [None, Some(kept)] {
            match existing {
                Some(text) => std::fs::write(&baseline, text).unwrap(),
                None => drop(std::fs::remove_file(&baseline)),
            }
            let outcome = sweep(&store, repo.path(), &ruff, Some("main"));
            assert!(outcome.blocking.is_empty(), "{case}: {outcome:?}");
            assert!(
                outcome.not_checked.iter().any(|line| line.contains("ruff")),
                "{case}: {outcome:?}"
            );
            match existing {
                Some(text) => assert_eq!(std::fs::read_to_string(&baseline).unwrap(), text, "{case}"),
                None => assert!(!baseline.exists(), "{case} wrote a baseline"),
            }
        }
    }
}

fn step(command: &str, local_safe: bool) -> WorkflowStep {
    WorkflowStep {
        workflow: "config-checks.yml".to_string(),
        command: command.to_string(),
        local_safe,
        working_directory: None,
        pinned_version: None,
    }
}

fn failure(command: &str) -> String {
    format!("loki/ci-parity-failed (config-checks.yml): `{command}` in repo root exited 1\ninvalid requirements input")
}

#[test]
fn ci_failures_reading_a_file_a_skipped_step_writes_are_reclassified_only_when_the_file_is_missing() {
    let root = tempfile::tempdir().unwrap();
    let write = "python -c 'print(1)' > runtime-requirements.txt";
    let steps = [
        step(write, false),
        step("pip-audit -r runtime-requirements.txt", true),
        step("pip-audit -r requirements.lock", true),
        step("pytest -q", true),
    ];
    let failing = |report: &mut PrePrReport| {
        report.blocking = steps[1..].iter().map(|s| failure(&s.command)).collect();
    };

    let mut report = PrePrReport::default();
    failing(&mut report);
    assert!(reclassify_skipped_input_ci_failures(root.path(), &steps, &mut report));
    assert_eq!(
        report.blocking,
        vec![failure("pip-audit -r requirements.lock"), failure("pytest -q")]
    );
    assert_eq!(report.not_checked.len(), 1, "{:?}", report.not_checked);
    assert!(
        report.not_checked[0]
            .starts_with("NOT CHECKED CI step (config-checks.yml) `pip-audit -r runtime-requirements.txt`")
    );

    std::fs::write(root.path().join("runtime-requirements.txt"), "x\n").unwrap();
    let mut report = PrePrReport::default();
    failing(&mut report);
    assert!(!reclassify_skipped_input_ci_failures(root.path(), &steps, &mut report));
    assert_eq!(report.blocking.len(), 3);
    assert!(report.not_checked.is_empty());
}

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn pick<'a>(state: &mut u64, items: &[&'a str]) -> &'a str {
    items[usize::try_from(xorshift(state) % items.len() as u64).unwrap()]
}

#[test]
fn fuzz_deadcode_relativize_and_redirect_invariants() {
    let root = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(root.path()).unwrap();
    let root_text = root.to_string_lossy().into_owned();
    let names = ["a", "src", "app.py", "x-y", "z_1", "deep"];
    let commands = [
        "> out.txt",
        ">> ./out.txt",
        "2>/dev/null",
        "&> log",
        ">&2",
        "> /dev/null",
        ">$OUT",
        "> /abs/file",
        "'a > b'",
        "\"c > d\"",
        "> 'quoted name'",
        "-c 'x>y'",
        "echo",
        "|",
    ];
    let mut ops = 0;
    for seed in 1..=64u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        for _ in 0..170 {
            let segments: Vec<&str> = (0..=xorshift(&mut state) % 4)
                .map(|_| pick(&mut state, &names))
                .collect();
            let rel = segments.join("/");
            assert_eq!(relativize_path(&format!("{root_text}/{rel}"), &root), rel);
            assert_eq!(relativize_path(&format!("./{rel}"), &root), rel);
            assert_eq!(relativize_path(&rel, &root), rel);
            let external = format!("/outside-root/{rel}");
            assert_eq!(relativize_path(&external, &root), external);

            let command: Vec<&str> = (0..=xorshift(&mut state) % 5)
                .map(|_| pick(&mut state, &commands))
                .collect();
            for target in extract_redirect_targets(&command.join(" ")) {
                let bad = target.is_empty() || target.starts_with(['/', '$', '-']) || target.contains(['>', '\'', '"']);
                assert!(!bad, "{command:?} -> {target:?}");
            }
            ops += 2;
        }
    }
    assert!(ops >= 10_000, "{ops}");
}

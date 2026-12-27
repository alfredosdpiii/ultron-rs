use super::{git, wait_until_executable, write_fake_tear_script};
use std::path::Path;
use std::process::Command;
use verify_store::StepResult;
use verify_store::VerifyStore;
use verify_store::hermetic::run_step_hermetic;
use verify_store::mutmut::{count_surviving_mutants, mutmut_selectors, run_python_mutation};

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
    let python = write_fake_tear_script(
        &bin,
        "python",
        &format!("if [ \"$1\" = \"-c\" ]; then exit 0; fi\nprintf '%s\\n' \"$*\" >> \"$0.log\"\n{mutmut_body}"),
    );
    wait_until_executable(&python);
    python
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

#[test]
fn hermetic_step_classifies_exit_codes_with_and_without_bwrap() {
    let repo = tempfile::tempdir().unwrap();
    let scratch = repo.path().join("scratch");
    for use_bwrap in [false, true] {
        assert_eq!(
            run_step_hermetic(repo.path(), &scratch, "ultron-no-such-tool-x9 -r reqs.txt", use_bwrap),
            StepResult::NotChecked("ultron-no-such-tool-x9 not available in the sandbox".to_string()),
            "exit 127 means the sandbox lacks the tool (bwrap={use_bwrap})"
        );
        assert_eq!(
            run_step_hermetic(repo.path(), &scratch, "exit 1", use_bwrap),
            StepResult::Failed("exited 1".to_string()),
            "a real non-zero exit still blocks (bwrap={use_bwrap})"
        );
        assert_eq!(
            run_step_hermetic(repo.path(), &scratch, "true", use_bwrap),
            StepResult::Passed
        );
    }
}

#[cfg(unix)]
fn fake_mutmut_python(repo: &Path, can_import: bool, mutmut_body: &str) -> std::path::PathBuf {
    let bin = repo.join(".venv/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let import = i32::from(!can_import);
    let python = write_fake_tear_script(
        &bin,
        "python",
        &format!("if [ \"$1\" = \"-c\" ]; then exit {import}; fi\nprintf '%s\\n' \"$*\" >> \"$0.log\"\n{mutmut_body}"),
    );
    wait_until_executable(&python);
    python
}

#[cfg(unix)]
#[test]
fn run_python_mutation_classifies_setup_survivors_and_loop_crashes() {
    let files = vec!["src/pkg/app.py".to_string(), "tests/test_app.py".to_string()];

    let setup = tempfile::tempdir().unwrap();
    let python = fake_mutmut_python(
        setup.path(),
        true,
        "echo 'Traceback (most recent call last):' >&2\n\
         echo '  File \"mutmut/configuration.py\", line 158' >&2\n\
         echo 'FileNotFoundError: Could not figure out where the code to mutate is.' >&2\nexit 1",
    );
    assert_eq!(
        run_python_mutation(setup.path(), setup.path(), &files),
        StepResult::NotChecked(
            "mutmut tested no mutant: FileNotFoundError: Could not figure out where the code to mutate is.".to_string()
        )
    );
    let log = std::fs::read_to_string(python.with_file_name("python.log")).unwrap();
    assert_eq!(log.trim(), "-m mutmut run pkg.app.x*");

    let survived = tempfile::tempdir().unwrap();
    fake_mutmut_python(
        survived.path(),
        true,
        "echo 'Running mutation testing'\necho 'Mutant results'\necho '\u{1f641} pkg.app.x_f__mutmut_2'\nexit 0",
    );
    assert_eq!(
        run_python_mutation(survived.path(), survived.path(), &files),
        StepResult::Failed("mutmut: 1 surviving mutant(s)".to_string())
    );

    let crashed = tempfile::tempdir().unwrap();
    fake_mutmut_python(crashed.path(), true, "echo 'Running mutation testing'\nexit 3");
    assert_eq!(
        run_python_mutation(crashed.path(), crashed.path(), &files),
        StepResult::Failed("mutmut exited 3".to_string()),
        "a failure inside the mutation loop still blocks"
    );

    let all_indented = tempfile::tempdir().unwrap();
    fake_mutmut_python(all_indented.path(), true, "echo '  only indented' >&2\nexit 1");
    assert_eq!(
        run_python_mutation(all_indented.path(), all_indented.path(), &files),
        StepResult::NotChecked("mutmut tested no mutant: only indented".to_string())
    );
}

#[cfg(unix)]
#[test]
fn run_python_mutation_uses_absolute_venv_python_from_a_relative_repo_root() {
    let repo = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let python = fake_mutmut_python(repo.path(), true, "echo 'Running mutation testing'\nexit 0");
    let cwd = std::env::current_dir().unwrap();
    let relative = pathdiff_from(&cwd, repo.path());
    assert_eq!(
        run_python_mutation(&relative, other.path(), &["src/pkg/app.py".to_string()]),
        StepResult::Passed
    );
    assert!(
        python.with_file_name("python.log").exists(),
        "venv python ran from another workdir"
    );
}

#[cfg(unix)]
fn pathdiff_from(base: &Path, target: &Path) -> std::path::PathBuf {
    let up = base.components().count();
    let mut rel = std::path::PathBuf::new();
    for _ in 0..up {
        rel.push("..");
    }
    rel.join(target.strip_prefix("/").unwrap())
}

#[cfg(unix)]
#[test]
fn run_python_mutation_ignores_a_venv_python_that_cannot_import_mutmut() {
    let repo = tempfile::tempdir().unwrap();
    let python = fake_mutmut_python(repo.path(), false, "exit 0");
    let _ = run_python_mutation(repo.path(), repo.path(), &["src/pkg/app.py".to_string()]);
    assert!(
        !python.with_file_name("python.log").exists(),
        "a venv without mutmut must not be asked to run it"
    );
}

#[test]
fn run_python_mutation_without_python_sources_passes_without_running_python() {
    let repo = tempfile::tempdir().unwrap();
    let files = ["tests/test_app.py", "README.md", "src/pkg/data.json"].map(String::from);
    assert_eq!(
        run_python_mutation(repo.path(), repo.path(), &files),
        StepResult::Passed
    );
    assert_eq!(run_python_mutation(repo.path(), repo.path(), &[]), StepResult::Passed);
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
}

#[test]
fn fuzz_mutmut_parsers_and_step_result_invariants() {
    const DIRS: [&str; 5] = ["", "src/", "pkg/", "src/pkg/", "tests/"];
    const NAMES: [&str; 5] = ["app", "util_test", "__init__", "mod", "contest"];
    const EXTS: [&str; 4] = [".py", ".pyi", ".rs", ".md"];
    const LINES: [&str; 6] = [
        "Mutant results",
        "\u{1f641} pkg.app.x_f__mutmut_1",
        "\u{1f389} pkg.app.x_f__mutmut_2",
        "\u{1f641} before.header",
        "",
        "noise",
    ];
    let mut ops = 0_u64;
    for seed in 1..=64_u64 {
        let mut rng = XorShift(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for _ in 0..200 {
            let files: Vec<String> = (0..rng.next() % 6)
                .map(|_| format!("{}{}{}", rng.pick(&DIRS), rng.pick(&NAMES), rng.pick(&EXTS)))
                .collect();
            let selectors = mutmut_selectors(&files);
            let expected = files
                .iter()
                .filter(|path| path.ends_with(".py") && !path.contains("test"))
                .count();
            assert_eq!(selectors.len(), expected, "{files:?}");
            assert!(
                selectors
                    .iter()
                    .all(|sel| sel.ends_with(".x*") && !sel.contains('/') && !sel.starts_with("src."))
            );

            let lines: Vec<&str> = (0..rng.next() % 8).map(|_| rng.pick(&LINES)).collect();
            let stdout = lines.join("\n");
            let after_header = lines.iter().skip_while(|line| **line != "Mutant results");
            let survivors = after_header.filter(|line| line.starts_with('\u{1f641}')).count();
            assert_eq!(count_surviving_mutants(&stdout), survivors, "{stdout:?}");

            let reason = format!("r{}", rng.next() % 100);
            let result = StepResult::from(Err::<(), String>(if rng.next() % 2 == 0 {
                format!("{reason} not installed")
            } else {
                reason.clone()
            }));
            match result {
                StepResult::NotChecked(msg) => assert!(msg.contains("not installed") && msg.contains(&reason)),
                StepResult::Failed(msg) => assert_eq!(msg, reason),
                StepResult::Passed => panic!("an Err never passes"),
            }
            assert_eq!(StepResult::from(Ok(())), StepResult::Passed);
            ops += 4;
        }
    }
    assert!(ops >= 10_000, "ran {ops} operations");
}

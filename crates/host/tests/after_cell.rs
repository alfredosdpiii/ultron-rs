//! After-cell file hooks (file-hooks.ts `cellStarted` / `cellEnded` / `takePending`, loki.ts `afterCellChanges`),
//! ported from packages/coding-agent/test/ultron-file-hooks.test.ts and ultron-loki.test.ts with their literal
//! expectations: files a cell changed by other means than checked writes reach the guards in the background and
//! their findings arrive with the lane's next cell; Loki's report tiers, its "said once" memory, and the Rust engine
//! catching a secret a shell write introduced.

use host::Guard;
use host::file_hooks::{
    AfterCellReport, AfterOutcome, CellChanges, FileHooks, FileWriteGuard, OutsideChanges, Snapshot, Snapshotter,
};
use host::loki_guard::{LokiGuard, LokiMode};
use loki::CheckError;
use loki::run::Report;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// A picture of `dir`: every file under it (not `.git`) with its content as the signature.
fn snapshotter() -> Snapshotter {
    fn walk(root: &Path, dir: &Path, entries: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, entries);
            } else {
                let relative = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                entries.insert(relative, format!("{:?}", std::fs::read(&path).unwrap_or_default()));
            }
        }
    }
    Arc::new(|dir: &Path| {
        let mut entries = BTreeMap::new();
        walk(dir, dir, &mut entries);
        Ok(Snapshot {
            root: dir.to_path_buf(),
            entries,
            complete: true,
        })
    })
}

/// Records each cell's changes and reports the unchecked files.
struct Watch(Arc<Mutex<Vec<CellChanges>>>, PathBuf);

impl FileWriteGuard for Watch {
    fn name(&self) -> &str {
        "Watch"
    }
    fn watches_cells(&self) -> bool {
        true
    }
    fn after_cell_changes(&self, changes: &CellChanges, _: &Path, _: &str) -> Result<Option<AfterCellReport>, String> {
        self.0.lock().unwrap().push(changes.clone());
        if changes.files.is_empty() {
            return Ok(None);
        }
        let names: Vec<String> = changes
            .files
            .iter()
            .map(|p| p.strip_prefix(&self.1).unwrap().to_string_lossy().into_owned())
            .collect();
        Ok(Some(AfterCellReport {
            message: Some(format!("unchecked writes: {}", names.join(", "))),
            outcome: AfterOutcome::Findings,
        }))
    }
}

#[test]
fn host_after_cell_changes_reach_the_guards_and_findings_come_with_the_next_cell() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("app.py"), "VALUE = 1\n").unwrap();
    std::fs::write(root.join("notes.txt"), "alpha\n").unwrap();
    let reports = Arc::new(Mutex::new(Vec::new()));
    let mut hooks = FileHooks::with_snapshots(&root, snapshotter());
    hooks.add(Box::new(Watch(reports.clone(), root.clone())));
    // Cell 1: a shell write and a checked edit.
    hooks.cell_started("main");
    std::fs::write(root.join("notes.txt"), "beta\n").unwrap();
    let verdict = hooks.before_write("main", "app.py", "VALUE = 3\n");
    assert_eq!(verdict["blocked"], false);
    std::fs::write(root.join("app.py"), "VALUE = 3\n").unwrap();
    hooks.cell_ended("main");
    hooks.settled();
    {
        let reports = reports.lock().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].files, vec![root.join("notes.txt")]);
        assert_eq!(reports[0].checked, vec![root.join("app.py")]);
    }
    // What the guard found arrives once, with the lane's next cell; other lanes have nothing.
    assert_eq!(hooks.take_pending("other"), None);
    assert_eq!(
        hooks.take_pending("main").as_deref(),
        Some("[Watch] unchecked writes: notes.txt")
    );
    assert_eq!(hooks.take_pending("main"), None);
    // Cell 2 changes nothing: nothing more is reported.
    hooks.cell_started("main");
    hooks.cell_ended("main");
    hooks.settled();
    assert_eq!(reports.lock().unwrap().len(), 1);
    // A checked write changed again afterwards is an unchecked file; a deletion is reported as deleted.
    hooks.cell_started("main");
    let _ = hooks.before_write("main", "app.py", "VALUE = 4\n");
    std::fs::write(root.join("app.py"), "VALUE = 5\n").unwrap();
    std::fs::remove_file(root.join("notes.txt")).unwrap();
    hooks.cell_ended("main");
    hooks.settled();
    let last = reports.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.files, vec![root.join("app.py")]);
    assert_eq!(last.deleted, vec![root.join("notes.txt")]);
    assert!(last.checked.is_empty() && last.complete);
}

/// Each lane given unchecked files, with the files.
type Given = Arc<Mutex<Vec<(String, Vec<PathBuf>)>>>;

/// Records which lane each cell's unchecked files were given to.
struct ByLane(Given);

impl FileWriteGuard for ByLane {
    fn name(&self) -> &str {
        "ByLane"
    }
    fn watches_cells(&self) -> bool {
        true
    }
    fn after_cell_changes(
        &self,
        changes: &CellChanges,
        _: &Path,
        lane: &str,
    ) -> Result<Option<AfterCellReport>, String> {
        self.0.lock().unwrap().push((lane.to_string(), changes.files.clone()));
        Ok(None)
    }
}

/// B-report #7: cells of two lanes overlap. Each lane is told what changed while its own cell ran, from its own
/// start: lane `a`, started after `b` wrote, is not blamed for `b`'s write, and `a`'s end does not absorb that write
/// into a shared picture, so `b` still sees it when its cell ends. A change goes to the first cell that ends after
/// it (`a.txt` to `a`); `b` gets it too only if it changes the file again.
#[test]
fn host_after_cell_attributes_changes_to_the_lane_whose_cell_ran() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut hooks = FileHooks::with_snapshots(&root, snapshotter());
    hooks.add(Box::new(ByLane(seen.clone())));
    hooks.cell_started("b");
    std::fs::write(root.join("b.txt"), "from b\n").unwrap();
    hooks.cell_started("a");
    std::fs::write(root.join("a.txt"), "from a\n").unwrap();
    hooks.cell_ended("a");
    hooks.settled();
    hooks.cell_ended("b");
    hooks.settled();
    hooks.cell_started("b");
    hooks.cell_started("a");
    std::fs::write(root.join("a.txt"), "from a again\n").unwrap();
    hooks.cell_ended("a");
    hooks.settled();
    std::fs::write(root.join("a.txt"), "from b\n").unwrap();
    hooks.cell_ended("b");
    hooks.settled();
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            ("a".to_string(), vec![root.join("a.txt")]),
            ("b".to_string(), vec![root.join("b.txt")]),
            ("a".to_string(), vec![root.join("a.txt")]),
            ("b".to_string(), vec![root.join("a.txt")]),
        ]
    );
}

/// Issue #5: Loki's own setup commit ran beside the first cell, and its pre-commit hook rewrote `.loki/loki.json`;
/// the after-cell check then reported that file as the cell's change (`protected file: .loki/loki.json`). Work
/// outside the cells is waited for and what it changed is not the cell's, unless the cell changes it again.
#[test]
fn host_after_cell_leaves_out_files_changed_by_work_outside_the_cells() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(".loki")).unwrap();
    std::fs::write(root.join(".loki/loki.json"), "{}").unwrap();
    std::fs::write(root.join(".loki/stale.txt"), "x").unwrap();
    let reports = Arc::new(Mutex::new(Vec::new()));
    let mut hooks = FileHooks::with_snapshots(&root, snapshotter());
    hooks.add(Box::new(Watch(reports.clone(), root.clone())));
    let outside = OutsideChanges::default();
    hooks.ignore_outside(outside.clone());
    // The setup commit begins before the first cell and ends while it runs (the check waits for it).
    let work = outside.begin();
    hooks.cell_started("main");
    let (started, start) = std::sync::mpsc::channel();
    let (finish, go) = std::sync::mpsc::channel::<()>();
    // It pictures only what it commits (.loki/), so the cell's own writes meanwhile stay the cell's.
    let commit = {
        let root = root.clone();
        std::thread::spawn(move || {
            work.record(&root.join(".loki"), &snapshotter(), || {
                started.send(()).unwrap();
                go.recv().unwrap();
                std::fs::write(root.join(".loki/loki.json"), "{\n}\n").unwrap();
                std::fs::remove_file(root.join(".loki/stale.txt")).unwrap();
            });
        })
    };
    start.recv().unwrap();
    std::fs::write(root.join("cell.txt"), "the cell's\n").unwrap();
    hooks.cell_ended("main");
    // The setup commit ends only after the cell did, so its check has to wait for it.
    finish.send(()).unwrap();
    hooks.settled();
    commit.join().unwrap();
    {
        let reports = reports.lock().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].files, vec![root.join("cell.txt")]);
        assert!(reports[0].deleted.is_empty(), "{:?}", reports[0].deleted);
    }
    // Nothing changed since: nothing to check. A cell that changes the file again is reported.
    hooks.cell_started("main");
    hooks.cell_ended("main");
    hooks.settled();
    assert_eq!(reports.lock().unwrap().len(), 1);
    hooks.cell_started("main");
    std::fs::write(root.join(".loki/loki.json"), "{\"protected\": []}\n").unwrap();
    hooks.cell_ended("main");
    hooks.settled();
    assert_eq!(
        reports.lock().unwrap().last().unwrap().files,
        vec![root.join(".loki/loki.json")]
    );
}

/// A guard that cannot check, and one that gives up.
struct Broken;

impl FileWriteGuard for Broken {
    fn name(&self) -> &str {
        "Broken"
    }
    fn watches_cells(&self) -> bool {
        true
    }
    fn after_cell_changes(&self, _: &CellChanges, _: &Path, _: &str) -> Result<Option<AfterCellReport>, String> {
        Err("engine missing".into())
    }
}

struct Slow(Mutex<std::sync::mpsc::Receiver<()>>);

impl FileWriteGuard for Slow {
    fn name(&self) -> &str {
        "Slow"
    }
    fn watches_cells(&self) -> bool {
        true
    }
    fn after_cell_changes(&self, _: &CellChanges, _: &Path, _: &str) -> Result<Option<AfterCellReport>, String> {
        // Answers only when the test lets it, long after its time limit.
        let _ = self.0.lock().unwrap().recv();
        Ok(None)
    }
    fn after_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(1)
    }
}

#[test]
fn host_after_cell_guards_that_fail_or_time_out_say_so() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    let mut hooks = FileHooks::with_snapshots(&root, snapshotter());
    hooks.add(Box::new(Broken));
    hooks.add(Box::new(Slow(Mutex::new(wait))));
    hooks.cell_started("main");
    std::fs::write(root.join("x.txt"), "x").unwrap();
    hooks.cell_ended("main");
    hooks.settled();
    let _ = release.send(());
    assert_eq!(
        hooks.take_pending("main").as_deref(),
        Some(
            "[Broken] Broken could not check the files this cell changed: engine missing\n[Slow] Slow did not finish checking the files this cell changed."
        )
    );
}

#[test]
fn host_after_cell_needs_a_watching_guard_and_a_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let reports = Arc::new(Mutex::new(Vec::new()));
    // Without snapshots nothing is watched.
    let mut plain = FileHooks::new(&root);
    plain.add(Box::new(Watch(reports.clone(), root.clone())));
    assert!(!plain.watches_cells());
    plain.cell_started("main");
    std::fs::write(root.join("a.txt"), "a").unwrap();
    plain.cell_ended("main");
    plain.settled();
    assert!(reports.lock().unwrap().is_empty());
    // A cell that ends without a baseline only takes one: its changes cannot be told apart.
    let mut late = FileHooks::with_snapshots(&root, snapshotter());
    late.add(Box::new(Watch(reports.clone(), root.clone())));
    std::fs::write(root.join("b.txt"), "b").unwrap();
    late.cell_ended("main");
    late.settled();
    assert!(reports.lock().unwrap().is_empty());
    std::fs::write(root.join("c.txt"), "c").unwrap();
    late.cell_ended("main");
    late.settled();
    assert_eq!(reports.lock().unwrap()[0].files, vec![root.join("c.txt")]);
}

#[test]
fn host_after_cell_findings_are_capped_at_10000_characters() {
    struct Loud;
    impl FileWriteGuard for Loud {
        fn name(&self) -> &str {
            "Loud"
        }
        fn watches_cells(&self) -> bool {
            true
        }
        fn after_cell_changes(&self, _: &CellChanges, _: &Path, _: &str) -> Result<Option<AfterCellReport>, String> {
            Ok(Some(AfterCellReport {
                message: Some("é".repeat(11_000)),
                outcome: AfterOutcome::Findings,
            }))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut hooks = FileHooks::with_snapshots(&root, snapshotter());
    hooks.add(Box::new(Loud));
    hooks.cell_started("main");
    std::fs::write(root.join("x"), "x").unwrap();
    hooks.cell_ended("main");
    hooks.settled();
    let text = hooks.take_pending("main").unwrap();
    assert_eq!(
        text,
        format!("[Loud] {}\n… (1007 more characters of findings)", "é".repeat(9993)),
        "expected first 10,000 chars of 11,007-char findings to be kept"
    );
}

/// The stand-in engine of ultron-loki.test.ts: each cell writes `file` and the engine answers the scripted report.
struct StandIn {
    root: PathBuf,
    hooks: FileHooks,
    answer: Arc<Mutex<Result<Report, CheckError>>>,
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    cell: usize,
}

const STUB: &str = "app.py:12: python-ast: stub body in todo";
const HOTSPOT: &str =
    "app.py:20: loki/slop-complexity: f cyclomatic complexity 9 -> 11 (> 10); split it into smaller functions";
const NO_RUFF: &str = "NOT CHECKED python: missing ruff";

impl StandIn {
    fn new(dir: &Path) -> StandIn {
        let answer = Arc::new(Mutex::new(Ok(Report::default())));
        let calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let (scripted, seen) = (answer.clone(), calls.clone());
        let guard = LokiGuard::new(dir, LokiMode::On).with_hook(Arc::new(move |_: &Path, files: &[String]| {
            seen.lock().unwrap().push(files.to_vec());
            scripted.lock().unwrap().clone()
        }));
        let mut hooks = FileHooks::with_snapshots(dir, snapshotter());
        hooks.add(Box::new(guard));
        StandIn {
            root: dir.to_path_buf(),
            hooks,
            answer,
            calls,
            cell: 0,
        }
    }

    fn json(&mut self, blocking: &[&str], advisory: &[&str], not_checked: &[&str], file: &str) -> Option<String> {
        let lines = |list: &[&str]| list.iter().map(std::string::ToString::to_string).collect::<Vec<_>>();
        let warnings = lines(advisory).into_iter().chain(lines(not_checked)).collect();
        self.run(Ok(Report::new(lines(blocking), warnings)), file)
    }

    fn run(&mut self, answer: Result<Report, CheckError>, file: &str) -> Option<String> {
        *self.answer.lock().unwrap() = answer;
        self.hooks.cell_started("main");
        self.cell += 1;
        std::fs::write(self.root.join(file), format!("VALUE = {}\n", self.cell)).unwrap();
        self.hooks.cell_ended("main");
        self.hooks.settled();
        self.hooks.take_pending("main")
    }
}

fn stand_in() -> (tempfile::TempDir, StandIn) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let session = StandIn::new(&root);
    (dir, session)
}

#[test]
fn host_loki_after_cell_new_findings_say_fix_these_and_advisories_are_fyi() {
    let (_dir, mut session) = stand_in();
    let told = session.json(&[STUB], &[HOTSPOT], &[NO_RUFF], "app.py");
    assert_eq!(
        told.as_deref(),
        Some(
            [
                "[Loki] 1 new finding from this cell's changes; fix these:",
                STUB,
                "FYI (advisory, not blocking; no change required):",
                HOTSPOT,
                "not checked in this session (said once): python: missing ruff",
            ]
            .join("\n")
            .as_str()
        )
    );
    assert_eq!(session.calls.lock().unwrap()[0], vec!["app.py".to_string()]);
}

#[test]
fn host_loki_after_cell_what_was_said_is_not_said_again() {
    let (_dir, mut session) = stand_in();
    session.json(&[STUB], &[HOTSPOT], &[NO_RUFF], "app.py");
    let moved_stub = STUB.replace(":12:", ":14:");
    let moved_hotspot = HOTSPOT.replace(":20:", ":22:");
    assert_eq!(
        session
            .json(&[&moved_stub], &[&moved_hotspot], &[NO_RUFF], "app.py")
            .as_deref(),
        Some("[Loki] 1 finding reported earlier is still open in app.py.")
    );
    let second = "app.py:30: python-ast: stub body in later";
    assert_eq!(
        session.json(&[STUB, second], &[], &[NO_RUFF], "app.py"),
        Some(format!(
            "[Loki] 1 new finding from this cell's changes; fix these:\n{second}\n1 finding reported earlier is still open in app.py."
        ))
    );
    assert_eq!(session.json(&[], &[], &[NO_RUFF], "app.py"), None);
    assert!(
        session
            .json(&[STUB], &[], &[], "app.py")
            .unwrap()
            .contains("1 new finding from this cell's changes; fix these:")
    );
}

#[test]
fn host_loki_after_cell_advisories_never_say_fix_and_notes_are_said_once() {
    let (_dir, mut session) = stand_in();
    assert_eq!(
        session.json(&[], &[HOTSPOT], &[], "app.py"),
        Some(format!(
            "[Loki] FYI (advisory, not blocking; no change required):\n{HOTSPOT}"
        ))
    );
    assert_eq!(
        session.json(&[], &[], &[NO_RUFF], "other.py").as_deref(),
        Some("[Loki] not checked in this session (said once): python: missing ruff")
    );
    let interpreter = "NOT CHECKED python imports: no project interpreter found (set LOKI_PYTHON or pass --python)";
    assert_eq!(
        session.json(&[], &[], &[NO_RUFF, interpreter], "other.py").as_deref(),
        Some(
            "[Loki] not checked in this session (said once): python imports: no project interpreter found (set LOKI_PYTHON or pass --python)"
        )
    );
    assert_eq!(session.json(&[], &[], &[NO_RUFF], "other.py"), None);
}

#[test]
fn host_loki_after_cell_engine_errors_and_policy_pause() {
    let (_dir, mut session) = stand_in();
    assert_eq!(
        session
            .run(Err(CheckError::Value("git: cannot resolve HEAD".into())), "app.py")
            .as_deref(),
        Some("[Loki] Loki could not check the files this cell changed: invalid hook input: git: cannot resolve HEAD")
    );
    // An uncommitted .loki/ pauses post-write checks, said once.
    let paused = session.json(&[".loki/loki.json: protected content changed"], &[], &[], "app.py");
    assert!(
        paused
            .unwrap()
            .starts_with("[Loki] post-write checks are paused: .loki/ has uncommitted changes")
    );
    assert_eq!(
        session.json(&[".loki/loki.json: protected content changed"], &[], &[], "app.py"),
        None
    );
}

#[test]
fn host_loki_after_cell_checks_at_most_40_files_inside_the_repository() {
    let (_dir, session) = stand_in();
    let outside = tempfile::tempdir().unwrap();
    session.hooks.cell_started("main");
    for n in 0..45 {
        std::fs::write(session.root.join(format!("f{n:02}.py")), "x = 1\n").unwrap();
    }
    std::fs::write(outside.path().join("elsewhere.py"), "x").unwrap();
    *session.answer.lock().unwrap() = Ok(Report::default());
    session.hooks.cell_ended("main");
    session.hooks.settled();
    assert_eq!(
        session.hooks.take_pending("main").as_deref(),
        Some("[Loki] (5 more changed files were not checked)")
    );
    let calls = session.calls.lock().unwrap();
    assert_eq!(calls[0].len(), 40);
    assert_eq!(calls[0][0], "f00.py");
}

fn git(cwd: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[test]
fn host_loki_after_cell_rust_engine_catches_a_secret_a_shell_write_introduced() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.email", "t@example.com"]);
    git(&root, &["config", "user.name", "T"]);
    loki::scan::install_minimal(root.to_str().unwrap(), false).unwrap();
    std::fs::write(root.join("settings.py"), "DEBUG = False\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["-c", "commit.gpgsign=false", "commit", "-qm", "init"]);
    let mut hooks = FileHooks::with_snapshots(&root, snapshotter());
    hooks.add(Box::new(LokiGuard::new(&root, LokiMode::On)));
    // A literal that looks like a provider key, written by "bash": only the after-cell check sees it.
    let key = format!("sk-{}", "a1B2c3D4e5F6g7H8i9J0".repeat(2));
    hooks.cell_started("main");
    std::fs::write(
        root.join("settings.py"),
        format!("DEBUG = False\nAPI_KEY = \"{key}\"\n"),
    )
    .unwrap();
    hooks.cell_ended("main");
    hooks.settled();
    let findings = hooks.take_pending("main").expect("Loki reported the secret");
    assert!(
        findings.starts_with("[Loki] 1 new finding from this cell's changes; fix these:"),
        "{findings}"
    );
    assert!(findings.contains("loki/secret"), "{findings}");
    assert!(!findings.contains(&key), "the secret itself is never echoed");
}

/// A post-write check is followed by the hygiene notes for the lines the cell added (`with_hygiene`): they arrive
/// as things to fix, a note left open is counted on the next check, and a guard without hygiene says nothing.
#[test]
fn host_loki_after_cell_hygiene_notes_are_to_fix_and_stay_open_until_fixed() {
    if loki::hygiene::score(&["x = 1\n"], loki::proc::Deadline::after(60.0)).is_err() {
        return; // no Python with NumPy here
    }
    let swallowed =
        "def load(path):\n    try:\n        return open(path).read()\n    except Exception:\n        pass\n";
    let told = |level: loki::hygiene::Level| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.email", "t@example.com"]);
        git(&root, &["config", "user.name", "T"]);
        std::fs::write(root.join("store.py"), "LIMIT = 10\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["-c", "commit.gpgsign=false", "commit", "-qm", "init"]);
        let guard = LokiGuard::new(&root, LokiMode::On)
            .with_hook(Arc::new(|_: &Path, _: &[String]| Ok(Report::default())))
            .with_hygiene(level);
        let mut hooks = FileHooks::with_snapshots(&root, snapshotter());
        hooks.add(Box::new(guard));
        hooks.cell_started("main");
        std::fs::write(root.join("store.py"), format!("LIMIT = 10\n\n\n{swallowed}")).unwrap();
        hooks.cell_ended("main");
        hooks.settled();
        let first = hooks.take_pending("main");
        hooks.cell_started("main");
        std::fs::write(root.join("store.py"), format!("LIMIT = 11\n\n\n{swallowed}")).unwrap();
        hooks.cell_ended("main");
        hooks.settled();
        (first, hooks.take_pending("main"))
    };
    let (notes, later) = told(loki::hygiene::Level::On);
    let notes = notes.expect("the hygiene note");
    let lines: Vec<&str> = notes.lines().collect();
    assert_eq!(
        lines[0], "[Loki] 1 hygiene note on lines this cell added; fix these:",
        "{notes}"
    );
    assert_eq!(
        later.as_deref(),
        Some("[Loki] 1 hygiene note reported earlier is still open in store.py; fix these.")
    );
    assert!(
        lines[1].starts_with("store.py:7: loki/hygiene-swallowed-error: "),
        "{notes}"
    );
    // Where nits is missing, a line saying so follows; no second advisory does.
    assert!(lines[2..].iter().all(|line| !line.contains(": loki/")), "{notes}");
    assert_eq!(told(loki::hygiene::Level::Off), (None, None));
}

#[test]
fn host_loki_outside_a_repository_runs_only_before_write_checks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let ran = Arc::new(Mutex::new(0));
    let counter = ran.clone();
    let guard = LokiGuard::new(&root, LokiMode::On)
        .with_post_write(false)
        .with_hook(Arc::new(move |_: &Path, _: &[String]| {
            *counter.lock().unwrap() += 1;
            Ok(Report::new(vec!["x.py:1: rule: finding".into()], vec![]))
        }));
    let mut hooks = FileHooks::with_snapshots(&root, snapshotter());
    hooks.add(Box::new(guard));
    assert!(!hooks.watches_cells());
    hooks.cell_started("main");
    std::fs::write(root.join("x.py"), "x = 1\n").unwrap();
    hooks.cell_ended("main");
    hooks.settled();
    assert_eq!(hooks.take_pending("main"), None);
    assert_eq!(*ran.lock().unwrap(), 0);
}

#[test]
fn host_after_cell_checked_writes_stay_attributed_to_the_writing_lane() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let reports = Arc::new(Mutex::new(Vec::new()));
    let mut hooks = FileHooks::with_snapshots(&root, snapshotter());
    hooks.add(Box::new(Watch(reports.clone(), root.clone())));

    hooks.cell_started("b");
    hooks.cell_started("a");
    let verdict = hooks.before_write("b", "b.py", "X = 1\n");
    assert_eq!(verdict["blocked"], false);
    std::fs::write(root.join("b.py"), "X = 1\n").unwrap();
    // Lane `a` finishes while `b` is still running: `a` must not steal `b`'s checked write.
    hooks.cell_ended("a");
    hooks.settled();
    assert!(reports.lock().unwrap().is_empty());

    hooks.cell_ended("b");
    hooks.settled();
    let reports = reports.lock().unwrap();
    assert_eq!(reports.len(), 1);
    assert!(reports[0].files.is_empty());
    assert_eq!(reports[0].checked, vec![root.join("b.py")]);
}

#[test]
fn host_loki_after_cell_ignores_untracked_graph_cache() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.email", "t@example.com"]);
    git(&root, &["config", "user.name", "T"]);
    std::fs::write(
        root.join("README.md"),
        "repo
",
    )
    .unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["-c", "commit.gpgsign=false", "commit", "-qm", "init"]);

    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_in_hook = seen.clone();
    let guard = LokiGuard::new(&root, LokiMode::On).with_hook(Arc::new(move |_: &Path, files: &[String]| {
        seen_in_hook.lock().unwrap().extend(files.iter().cloned());
        Ok(Report::new(
            files
                .iter()
                .map(|file| format!("{file}:1: protected: protected file: {file}"))
                .collect(),
            vec![],
        ))
    }));
    let mut hooks = FileHooks::with_snapshots(&root, snapshotter());
    hooks.add(Box::new(guard));

    hooks.cell_started("main");
    std::fs::create_dir_all(root.join(".loki")).unwrap();
    std::fs::write(
        root.join(".loki/graph.json"),
        "{}
",
    )
    .unwrap();
    hooks.cell_ended("main");
    hooks.settled();

    assert_eq!(hooks.take_pending("main"), None);
    assert!(seen.lock().unwrap().is_empty());
}

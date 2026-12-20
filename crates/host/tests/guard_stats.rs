//! File-hook guard statistics and records (`stats()`, `begin_turn()`, `on_record`).

use crate::common::{TempDir, field, json_arr, json_map, json_obj, tempdir};
use host::Guard;
use host::file_hooks::{
    AfterCellReport, AfterOutcome, CellChanges, FileHooks, FileWriteGuard, GuardRecord, GuardStats,
    Snapshot, Snapshotter, Verdict,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ultron_json::JsonValue;

fn setup_dir() -> (TempDir, PathBuf) {
    let dir = tempdir();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("app.py"), "VALUE = 1\n").unwrap();
    std::fs::write(root.join("notes.txt"), "alpha\n").unwrap();
    (dir, root)
}

fn ticking(hooks: &FileHooks) {
    let now = Arc::new(AtomicU64::new(0));
    hooks.set_clock(Arc::new(move || now.fetch_add(10, Ordering::SeqCst)));
}

fn recorded(hooks: &FileHooks) -> Arc<Mutex<Vec<JsonValue>>> {
    let records = Arc::new(Mutex::new(Vec::new()));
    let sink = records.clone();
    hooks.on_record(Arc::new(move |record: &GuardRecord| {
        sink.lock().unwrap().push(record.to_json());
    }));
    records
}

type Seen = Arc<Mutex<Vec<(PathBuf, String, String)>>>;

struct Fake(Seen);

impl FileWriteGuard for Fake {
    fn name(&self) -> &str {
        "Fake"
    }
    fn before_write(&self, path: &Path, content: &str, _: &Path, lane: &str) -> Result<Verdict, String> {
        self.0
            .lock()
            .unwrap()
            .push((path.to_path_buf(), content.to_string(), lane.to_string()));
        Ok(if content.contains("forbidden") {
            Verdict::Block("app.py:1: fake/rule: forbidden text".into())
        } else {
            Verdict::Allow(Some("looks fine".into()))
        })
    }
    fn checks_shell(&self) -> bool {
        false
    }
}

fn stats_of(hooks: &FileHooks, index: usize) -> GuardStats {
    hooks.stats()[index].clone()
}

#[test]
fn guard_stats_count_writes() {
    let (_dir, root) = setup_dir();
    let seen: Seen = Arc::default();
    let mut hooks = FileHooks::new(&root);
    hooks.add(Box::new(Fake(seen.clone())));

    let blocked = hooks.before_write("main", "app.py", "VALUE = \"forbidden\"\n");
    assert_eq!(
        blocked,
        json_obj([
            ("blocked", JsonValue::from(true)),
            ("reason", JsonValue::from("[Fake] app.py:1: fake/rule: forbidden text")),
            ("notes", json_arr([])),
        ])
    );
    assert_eq!(
        seen.lock().unwrap()[0],
        (
            root.join("app.py"),
            "VALUE = \"forbidden\"\n".to_string(),
            "main".to_string()
        )
    );
    assert_eq!(
        field(&hooks.before_write("lane-2", "pkg/new.py", "forbidden = True\n"), "blocked").as_bool(),
        Some(true)
    );
    assert_eq!(seen.lock().unwrap()[1].2, "lane-2");
    assert_eq!(
        hooks.before_write("main", "app.py", "VALUE = 2\n"),
        json_obj([
            ("blocked", JsonValue::from(false)),
            ("notes", json_arr([JsonValue::from("[Fake] looks fine")])),
        ])
    );
    hooks.before_write("main", "a.txt", "one");
    hooks.before_write("main", "b.txt", "two");
    let stats = stats_of(&hooks, 0);
    assert_eq!(
        (stats.name.as_str(), stats.checks, stats.blocked, stats.unchecked),
        ("Fake", 5, 2, 0)
    );
}

struct ShellFake(Arc<Mutex<Vec<(String, PathBuf)>>>);

impl FileWriteGuard for ShellFake {
    fn name(&self) -> &str {
        "Fake"
    }
    fn checks_writes(&self) -> bool {
        false
    }
    fn before_shell(&self, command: &str, cwd: &Path) -> Result<Verdict, String> {
        self.0
            .lock()
            .unwrap()
            .push((command.to_string(), cwd.to_path_buf()));
        Ok(if command.contains("app.py") {
            Verdict::Block("loki: `redirect` into app.py".into())
        } else {
            Verdict::Allow(None)
        })
    }
}

#[test]
fn guard_stats_count_shell() {
    let (_dir, root) = setup_dir();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut hooks = FileHooks::new(&root);
    hooks.add(Box::new(ShellFake(seen.clone())));

    assert_eq!(
        hooks.before_shell("main", "echo VALUE = 2 > app.py").as_deref(),
        Some("[Fake] loki: `redirect` into app.py")
    );
    assert_eq!(
        hooks.before_shell("main", "echo beta >> notes.txt && cat notes.txt"),
        None
    );
    assert_eq!(
        hooks.before_shell("main", "grep -c VALUE app.py 2>/dev/null | tail -1"),
        None
    );
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            ("echo VALUE = 2 > app.py".to_string(), root.clone()),
            ("echo beta >> notes.txt && cat notes.txt".to_string(), root),
        ]
    );
    let stats = stats_of(&hooks, 0);
    assert_eq!((stats.checks, stats.blocked), (2, 1));
}

struct Hung(Mutex<Receiver<()>>, Duration);

impl FileWriteGuard for Hung {
    fn name(&self) -> &str {
        "Slow"
    }
    fn timeout(&self) -> Option<Duration> {
        Some(self.1)
    }
    fn before_write(&self, _: &Path, _: &str, _: &Path, _: &str) -> Result<Verdict, String> {
        let _ = self.0.lock().unwrap().recv();
        Ok(Verdict::Block("too late".into()))
    }
    fn before_shell(&self, _: &str, _: &Path) -> Result<Verdict, String> {
        let _ = self.0.lock().unwrap().recv();
        Ok(Verdict::Block("too late".into()))
    }
}

struct Broken;

impl FileWriteGuard for Broken {
    fn name(&self) -> &str {
        "Broken"
    }
    fn before_write(&self, _: &Path, _: &str, _: &Path, _: &str) -> Result<Verdict, String> {
        Err("checker crashed".into())
    }
}

#[test]
fn timed_out_guard_allows_shell() {
    let (_dir, root) = setup_dir();
    let (_release, wait) = channel::<()>();
    let mut hooks = FileHooks::new(&root);
    hooks.add(Box::new(Hung(Mutex::new(wait), Duration::from_millis(200))));
    assert_eq!(hooks.before_shell("main", "echo VALUE = 3 > app.py"), None);
    let stats = stats_of(&hooks, 0);
    assert_eq!((stats.checks, stats.unchecked, stats.blocked), (1, 1, 0));
}

#[test]
fn timed_out_guard_allows_write() {
    let (_dir, root) = setup_dir();
    let (_release, wait) = channel::<()>();
    let mut hooks = FileHooks::new(&root);
    hooks.add(Box::new(Hung(Mutex::new(wait), Duration::from_millis(200))));
    hooks.add(Box::new(Broken));

    let slow_note = concat!(
        "[Slow] Slow did not check this write to out.txt ",
        "(no answer within 0.2 s); it was written unchecked."
    );
    let broken_note = concat!(
        "[Broken] Broken did not check this write to out.txt ",
        "(checker crashed); it was written unchecked."
    );
    assert_eq!(
        hooks.before_write("main", "out.txt", "hello"),
        json_obj([
            ("blocked", JsonValue::from(false)),
            ("notes", json_arr([JsonValue::from(slow_note), JsonValue::from(broken_note)])),
        ])
    );
    assert_eq!(
        hooks.stats().iter().map(|stat| stat.unchecked).collect::<Vec<_>>(),
        vec![1, 1]
    );

    let (_release, wait) = channel::<()>();
    let mut rounded = FileHooks::new(&root);
    rounded.add(Box::new(Hung(Mutex::new(wait), Duration::from_millis(250))));
    let verdict = rounded.before_write("main", "/elsewhere/x.txt", "hello");
    let expected = concat!(
        "[Slow] Slow did not check this write to /elsewhere/x.txt ",
        "(no answer within 0.3 s); it was written unchecked."
    );
    assert_eq!(
        field(&verdict, "notes").as_array().unwrap()[0].as_str(),
        Some(expected)
    );
}

struct Off(Arc<AtomicU64>, bool);

impl FileWriteGuard for Off {
    fn name(&self) -> &str {
        "Off"
    }
    fn enabled(&self) -> bool {
        self.1
    }
    fn checks_writes(&self) -> bool {
        !self.1
    }
    fn before_write(&self, _: &Path, _: &str, _: &Path, _: &str) -> Result<Verdict, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Verdict::Block("should not run".into()))
    }
}

#[test]
fn disabled_guards_not_counted() {
    let (_dir, root) = setup_dir();
    let calls = Arc::new(AtomicU64::new(0));
    let mut hooks = FileHooks::new(&root);
    hooks.add(Box::new(Off(calls.clone(), false)));
    hooks.add(Box::new(Off(calls.clone(), true)));
    assert_eq!(
        hooks.before_write("main", "a.txt", "x"),
        json_obj([("blocked", JsonValue::from(false)), ("notes", json_arr([]))])
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let stats: Vec<(String, u64)> = hooks
        .stats()
        .into_iter()
        .map(|stat| (stat.name, stat.checks))
        .collect();
    assert_eq!(stats, vec![("Off".into(), 0), ("Off".into(), 0)]);
}

fn record_json(
    guard: &str,
    phase: &str,
    outcome: &str,
    ms: u64,
    paths: JsonValue,
    lane: &str,
    detail: Option<&str>,
) -> JsonValue {
    let mut map = json_map([
        ("guard", JsonValue::from(guard)),
        ("phase", JsonValue::from(phase)),
        ("outcome", JsonValue::from(outcome)),
        ("ms", JsonValue::from(ms)),
        ("paths", paths),
        ("lane", JsonValue::from(lane)),
    ]);
    if let Some(text) = detail {
        map.insert("detail".into(), JsonValue::from(text));
    }
    JsonValue::Object(map)
}

#[test]
fn guard_records_and_turn_times() {
    let (_dir, root) = setup_dir();
    let mut hooks = FileHooks::new(&root);
    hooks.add(Box::new(Fake(Arc::default())));
    hooks.add(Box::new(ShellFake(Arc::default())));
    ticking(&hooks);
    let records = recorded(&hooks);

    hooks.before_write("main", "app.py", "forbidden");
    hooks.before_write("worker", "/abs/out.txt", "fine");
    let long = format!("echo {} > app.py", "x".repeat(90));
    hooks.before_shell("main", &long);
    hooks.before_shell("main", "echo ok > notes.txt");
    let shown = format!("{}...", &long[..77]);

    let expected_records = vec![
        record_json(
            "Fake",
            "before_write",
            "blocked",
            10,
            json_arr([JsonValue::from("app.py")]),
            "main",
            Some("[Fake] app.py:1: fake/rule: forbidden text"),
        ),
        record_json(
            "Fake",
            "before_write",
            "allowed",
            10,
            json_arr([JsonValue::from("/abs/out.txt")]),
            "worker",
            None,
        ),
        record_json(
            "Fake",
            "before_shell",
            "blocked",
            10,
            json_arr([JsonValue::from(shown)]),
            "main",
            Some("[Fake] loki: `redirect` into app.py"),
        ),
        record_json(
            "Fake",
            "before_shell",
            "allowed",
            10,
            json_arr([JsonValue::from("echo ok > notes.txt")]),
            "main",
            None,
        ),
    ];
    assert_eq!(*records.lock().unwrap(), expected_records);

    let times: Vec<(u64, u64)> = hooks
        .stats()
        .iter()
        .map(|stat| (stat.total_ms, stat.turn_ms))
        .collect();
    assert_eq!(times, vec![(20, 20), (20, 20)]);

    hooks.begin_turn();
    hooks.before_write("main", "a.txt", "x");
    let times: Vec<(u64, u64)> = hooks
        .stats()
        .iter()
        .map(|stat| (stat.total_ms, stat.turn_ms))
        .collect();
    assert_eq!(times, vec![(30, 10), (20, 0)]);

    let fake_json = json_obj([
        ("name", JsonValue::from("Fake")),
        ("checks", JsonValue::from(3)),
        ("blocked", JsonValue::from(1)),
        ("unchecked", JsonValue::from(0)),
        ("afterChecks", JsonValue::from(0)),
        ("afterFindings", JsonValue::from(0)),
        ("totalMs", JsonValue::from(30)),
        ("turnMs", JsonValue::from(10)),
    ]);
    assert_eq!(hooks.stats()[0].to_json(), fake_json);
}

fn snapshotter() -> Snapshotter {
    Arc::new(|dir: &Path| {
        let mut entries = BTreeMap::new();
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            if entry.path().is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                entries.insert(name, format!("{:?}", std::fs::read(entry.path()).unwrap()));
            }
        }
        Ok(Snapshot {
            root: dir.to_path_buf(),
            entries,
            complete: true,
        })
    })
}

struct After(&'static str, Result<Option<AfterCellReport>, String>);

impl FileWriteGuard for After {
    fn name(&self) -> &str {
        self.0
    }
    fn checks_writes(&self) -> bool {
        false
    }
    fn watches_cells(&self) -> bool {
        true
    }
    fn after_cell_changes(
        &self,
        _: &CellChanges,
        _: &Path,
        _: &str,
    ) -> Result<Option<AfterCellReport>, String> {
        self.1.clone()
    }
}

#[test]
fn after_cell_stats_count_findings() {
    let (_dir, root) = setup_dir();
    let mut hooks = FileHooks::with_snapshots(&root, snapshotter());
    let report = |message: &str, outcome| {
        Ok(Some(AfterCellReport {
            message: Some(message.into()),
            outcome,
        }))
    };
    hooks.add(Box::new(After(
        "Finds",
        report("app.py:1: bad", AfterOutcome::Findings),
    )));
    hooks.add(Box::new(After(
        "Advises",
        report("fyi", AfterOutcome::Advisory),
    )));
    hooks.add(Box::new(After("Broken", Err("engine missing".into()))));
    hooks.add(Box::new(After("Quiet", Ok(None))));
    ticking(&hooks);
    let records = recorded(&hooks);

    hooks.cell_started("main");
    let _ = hooks.before_write("main", "app.py", "VALUE = 2\n");
    std::fs::write(root.join("app.py"), "VALUE = 2\n").unwrap();
    std::fs::write(root.join("notes.txt"), "beta\n").unwrap();
    hooks.cell_ended("main");
    hooks.settled();

    let after: Vec<(String, u64, u64)> = hooks
        .stats()
        .into_iter()
        .map(|stat| (stat.name, stat.after_checks, stat.after_findings))
        .collect();
    assert_eq!(
        after,
        vec![
            ("Finds".into(), 1, 1),
            ("Advises".into(), 1, 0),
            ("Broken".into(), 1, 1),
            ("Quiet".into(), 1, 0),
        ]
    );
    let paths = json_arr([JsonValue::from("notes.txt"), JsonValue::from("app.py")]);
    let broken_detail = "Broken could not check the files this cell changed: engine missing";
    let expected_records = vec![
        record_json(
            "Finds",
            "after_cell",
            "findings",
            40,
            paths.clone(),
            "main",
            Some("app.py:1: bad"),
        ),
        record_json(
            "Advises",
            "after_cell",
            "advisory",
            40,
            paths.clone(),
            "main",
            Some("fyi"),
        ),
        record_json(
            "Broken",
            "after_cell",
            "unchecked",
            40,
            paths.clone(),
            "main",
            Some(broken_detail),
        ),
        record_json("Quiet", "after_cell", "clean", 40, paths, "main", None),
    ];
    assert_eq!(*records.lock().unwrap(), expected_records);
    let expected_pending = concat!(
        "[Finds] app.py:1: bad\n[Advises] fyi\n",
        "[Broken] Broken could not check the files this cell changed: engine missing"
    );
    assert_eq!(hooks.take_pending("main").as_deref(), Some(expected_pending));
}

struct Lanes(Arc<Mutex<Vec<String>>>);

impl FileWriteGuard for Lanes {
    fn name(&self) -> &str {
        "Lanes"
    }
    fn before_write(&self, _: &Path, _: &str, _: &Path, lane: &str) -> Result<Verdict, String> {
        self.0.lock().unwrap().push(lane.to_string());
        Ok(Verdict::Allow(None))
    }
    fn before_shell(&self, command: &str, _: &Path) -> Result<Verdict, String> {
        Ok(Verdict::Block(format!("no: {command}")))
    }
}

#[test]
fn requests_use_requesting_lane() {
    let (dir, root) = setup_dir();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut hooks = FileHooks::new(&root);
    hooks.add(Box::new(Lanes(seen.clone())));
    let records = recorded(&hooks);
    let host = host::Host::new(
        &root,
        dir.path().join("jobs"),
        dir.path().join("spill"),
        Box::new(hooks.clone()),
    );
    let signal = kernel::Signal::new();

    let answer = host
        .handle_lane(
            "worker-1",
            "files.before_write",
            json_map([(
                "writes",
                json_arr([json_obj([
                    ("path", JsonValue::from("a.txt")),
                    ("content", JsonValue::from("x")),
                ])]),
            )]),
            &signal,
        )
        .unwrap();
    assert_eq!(
        answer,
        json_obj([(
            "results",
            json_arr([json_obj([
                ("blocked", JsonValue::from(false)),
                ("notes", json_arr([])),
            ])]),
        )])
    );

    let refused = host.handle_lane(
        "worker-1",
        "bash",
        json_map([("command", JsonValue::from("echo x > a.txt"))]),
        &signal,
    );
    assert_eq!(
        refused,
        Err("bash command was not run: [Lanes] no: echo x > a.txt".to_string())
    );
    assert_eq!(*seen.lock().unwrap(), vec!["worker-1".to_string()]);
    let lanes: Vec<JsonValue> = records
        .lock()
        .unwrap()
        .iter()
        .map(|rec| field(rec, "lane").clone())
        .collect();
    assert_eq!(
        lanes,
        vec![JsonValue::from("worker-1"), JsonValue::from("worker-1")]
    );
    assert_eq!(field(&host.guard_stats()[0], "checks").as_u64(), Some(2));
}

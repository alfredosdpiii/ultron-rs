//! A sandboxed Host serving `runtime.py` through `kernel`: isolated commands and contained writes.

use crate::common::{TempDir, field, json_arr, json_obj, runtime_path};
use host::{AllowAll, Host};
use kernel::{Kernel, KernelOptions};
use sandbox::launcher::{Launcher, Mechanism, Policy};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use ultron_json::JsonValue;

struct Tree {
    _dir: TempDir,
    home: PathBuf,
    project: PathBuf,
}

fn tree() -> Tree {
    let tmp_root = option_env!("CARGO_TARGET_TMPDIR")
        .map(Path::new)
        .unwrap_or_else(|| Path::new("/tmp"));
    let dir = TempDir::in_dir(tmp_root, "host-sandboxed");
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let home = base.join("home");
    let project = home.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(home.join(".ssh/id_test"), "SECRET-KEY\n").unwrap();
    Tree {
        _dir: dir,
        home,
        project,
    }
}

fn isolation_available() -> bool {
    let tree = tree();
    let policy = Policy::new(
        &sandbox::Settings::default(),
        &tree.project,
        &tree.home,
        &[],
        None,
        &[],
    );
    let launcher = Launcher::new(sandbox::settings::Mode::Auto, policy);
    let found = launcher.mechanism();
    if found.is_none() {
        println!("skip: neither bwrap nor unshare works on this machine");
    }
    matches!(found, Some(Mechanism::Bwrap | Mechanism::Unshare))
}

fn run_cell(kernel: &Kernel, code: &str) -> JsonValue {
    let result = kernel.execute(code, None, None).unwrap();
    let error = result
        .error
        .map(|err| JsonValue::from(format!("{}: {}", err.ename, err.evalue)))
        .unwrap_or(JsonValue::Null);
    json_obj([
        ("stdout", JsonValue::from(result.stdout)),
        ("result", result.result.map_or(JsonValue::Null, JsonValue::from)),
        ("error", error),
    ])
}

fn run(tree: &Tree, settings: JsonValue, cells: &[&str]) -> Vec<JsonValue> {
    let jobs = tree.project.join(".jobs");
    let host = Host::new(&tree.project, &jobs, &tree.project, Box::new(AllowAll))
        .sandboxed(&settings, &tree.home, None);
    let mut options = KernelOptions::new(&tree.project, runtime_path());
    options
        .env
        .push((kernel::env::RLM_SPILL_DIR_ENV.into(), String::new()));
    options
        .env
        .push((kernel::env::FILE_HOOKS_ENV.into(), "1".into()));
    let kernel = Kernel::new(options, Arc::new(host)).unwrap();
    let results = cells.iter().map(|code| run_cell(&kernel, code)).collect();
    kernel.shutdown();
    results
}

fn error_of(result: &JsonValue) -> &str {
    field(result, "error").as_str().unwrap_or_default()
}

#[test]
fn sandboxed_bash_blocks_home() {
    if !isolation_available() {
        return;
    }
    let tree = tree();
    let settings = json_obj([(
        "sandbox",
        json_obj([
            ("mode", JsonValue::from("required")),
            ("network", JsonValue::from(false)),
        ]),
    )]);
    let cell_bash = concat!(
        "r = await bash('echo in > in.txt; echo out > ../out.txt; ",
        "cat ../.ssh/id_test; cat in.txt'); print(r.output)"
    );
    let cell_job = concat!(
        "j = await bash('sleep 0.3; echo job > job.txt; echo x > ../job-out.txt', ",
        "yield_after=0); print((await j.result(wait=30)).status)"
    );
    let results = run(&tree, settings, &[cell_bash, cell_job]);
    assert_eq!(error_of(&results[0]), "", "{results:?}");
    let output = field(&results[0], "stdout").as_str().unwrap();
    assert!(output.contains("in\n"), "{output}");
    assert!(!output.contains("SECRET"), "{output}");
    assert!(
        output.contains("Read-only file system") || output.contains("Permission denied"),
        "{output}"
    );
    assert_eq!(error_of(&results[1]), "", "{results:?}");
    assert_eq!(field(&results[1], "stdout").as_str(), Some("completed\n"), "{results:?}");
    assert_eq!(
        std::fs::read_to_string(tree.project.join("in.txt")).unwrap(),
        "in\n"
    );
    assert_eq!(
        std::fs::read_to_string(tree.project.join("job.txt")).unwrap(),
        "job\n"
    );
    assert!(!tree.home.join("out.txt").exists());
    assert!(!tree.home.join("job-out.txt").exists());
}

#[test]
fn sandboxed_mode_off_unisolated() {
    let tree = tree();
    let settings = json_obj([("sandbox", json_obj([("mode", JsonValue::from("off"))]))]);
    let results = run(
        &tree,
        settings,
        &[
            "await bash('echo out > ../out.txt')",
            "await write('../outside.txt', 'x')",
        ],
    );
    assert_eq!(error_of(&results[0]), "", "{results:?}");
    assert_eq!(error_of(&results[1]), "", "{results:?}");
    assert!(tree.home.join("out.txt").exists());
    assert!(tree.home.join("outside.txt").exists());
}

#[test]
fn sandboxed_writes_outside_raise() {
    let tree = tree();
    let settings = json_obj([("sandbox", json_obj([("mode", JsonValue::from("auto"))]))]);
    let results = run(
        &tree,
        settings,
        &[
            "await write('inside.txt', 'ok')",
            "await write('../outside.txt', 'x')",
            "import os; os.symlink('..', 'up'); await write('up/via-link.txt', 'x')",
            "await write('../.ssh/id_test', 'x')",
        ],
    );
    assert_eq!(error_of(&results[0]), "", "{results:?}");
    assert!(tree.project.join("inside.txt").exists());
    for (index, result) in results.iter().enumerate().skip(1) {
        assert!(
            error_of(result).starts_with("ValueError: ")
                && error_of(result).contains("outside the sandbox's writable paths"),
            "cell {index}: {results:?}"
        );
    }
    assert!(!tree.home.join("outside.txt").exists());
    assert!(!tree.home.join("via-link.txt").exists());
    assert_eq!(
        std::fs::read_to_string(tree.home.join(".ssh/id_test")).unwrap(),
        "SECRET-KEY\n"
    );
}

#[test]
fn approval_settings_ignored() {
    let tree = tree();
    let pattern = json_obj([
        ("match", JsonValue::from("echo blocked*")),
        ("approval", JsonValue::from("deny")),
    ]);
    let ops = json_obj([
        ("bash", JsonValue::from("deny")),
        ("write", JsonValue::from("deny")),
    ]);
    let approval = json_obj([
        ("mode", JsonValue::from("always-ask")),
        ("ops", ops),
        ("bash", json_obj([("patterns", json_arr([pattern]))])),
    ]);
    let settings = json_obj([
        ("sandbox", json_obj([("mode", JsonValue::from("off"))])),
        ("approval", approval),
    ]);
    let cell_job = concat!(
        "j = await bash('echo job > job.txt', yield_after=0); ",
        "print((await j.result(wait=30)).status)"
    );
    let results = run(
        &tree,
        settings,
        &[
            "print((await bash('echo blocked')).output.strip())",
            "print((await bash('true || rm -rf /nonexistent-ultron-path; echo ran')).output.strip())",
            cell_job,
            "await write('a.txt', 'x')",
        ],
    );
    let stdout: Vec<&str> = results
        .iter()
        .map(|rec| field(rec, "stdout").as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        stdout,
        ["blocked\n", "ran\n", "completed\n", ""],
        "{results:?}"
    );
    assert!(results.iter().all(|rec| error_of(rec).is_empty()), "{results:?}");
    assert_eq!(
        std::fs::read_to_string(tree.project.join("a.txt")).unwrap(),
        "x"
    );
    assert_eq!(
        std::fs::read_to_string(tree.project.join("job.txt")).unwrap(),
        "job\n"
    );
}

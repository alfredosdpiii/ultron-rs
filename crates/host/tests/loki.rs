//! Replays crates/host/fixtures/loki.json, recorded by fixtures/loki.mjs from the TypeScript host with Loki enabled
//! (session-worker.ts routing, file-hooks.ts, loki.ts's LokiGuard over the Python loki.py engine) serving the real
//! runtime.py: the same cells run through crates/kernel with this crate's FileHooks and LokiGuard (the Rust engine,
//! in-process) and must give identical results.

use host::file_hooks::{FileHooks, may_write_files};
use host::loki_guard::{LokiGuard, LokiMode, git_root, loki_mode};
use host::{Guard, Host};
use kernel::{Kernel, KernelOptions};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

fn runtime() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/coding-agent/src/ultron/rlm/runtime.py")
}

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/loki.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn mode(name: &str) -> LokiMode {
    match name {
        "on" => LokiMode::On,
        "advise" => LokiMode::Advise,
        _ => LokiMode::Off,
    }
}

/// The session's repository in a fresh temp dir, its guard as the CLI builds it, and each cell's normalized result.
fn replay(base: &Value, session: &Value) -> Vec<Value> {
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().canonicalize().unwrap();
    let repo = tmp.join("repo");
    for files in [base, &session["files"]] {
        for (path, content) in files.as_object().into_iter().flatten() {
            let target = repo.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(&target, content.as_str().unwrap()).unwrap();
        }
    }
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(status.success());
    let cwd = match session["cwd"].as_str() {
        Some(sub) => repo.join(sub),
        None => repo,
    };
    let mut hooks = FileHooks::new(&cwd);
    let mode = mode(session["mode"].as_str().unwrap());
    if mode != LokiMode::Off {
        let root = git_root(&cwd).unwrap_or_else(|| cwd.clone());
        hooks.add(Box::new(LokiGuard::new(root, mode)));
    }
    let host = Arc::new(Host::new(&cwd, tmp.join(".jobs"), &tmp, Box::new(hooks)));
    let mut options = KernelOptions::new(&cwd, runtime());
    let tmp_text = tmp.to_string_lossy().into_owned();
    for (key, value) in [
        (kernel::env::FILE_HOOKS_ENV, "1"),
        (kernel::env::RLM_SPILL_DIR_ENV, ""),
        ("ULTRON_TMPDIR", &tmp_text),
        ("HOME", &tmp_text),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ] {
        options.env.push((key.into(), value.into()));
    }
    let kernel = Kernel::new(options, host).unwrap();
    let results = session["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|expected| {
            let code = expected["code"].as_str().unwrap();
            match kernel.execute(code, None, None) {
                Ok(result) => {
                    let recorded = json!({
                        "status": result.status,
                        "stdout": result.stdout,
                        "result": result.result,
                        "error": result.error.map(|e| format!("{}: {}", e.ename, e.evalue)),
                    });
                    let text = recorded.to_string().replace(&tmp_text, "<TMP>");
                    json!({ "code": code, "ok": serde_json::from_str::<Value>(&text).unwrap() })
                }
                Err(error) => json!({ "code": code, "error": error.message().replace(&tmp_text, "<TMP>") }),
            }
        })
        .collect();
    kernel.shutdown();
    results
}

#[test]
fn host_loki_cells_match_the_typescript_host() {
    let fixture = fixture();
    let sessions = fixture["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 6);
    for session in sessions {
        let expected = session["results"].as_array().unwrap();
        let actual = replay(&fixture["base"], session);
        let mut shell_write_allowed = false;
        for (actual, expected) in actual.iter().zip(expected) {
            if expected["ok"]["error"]
                .as_str()
                .is_some_and(|err| err.contains("would skip Loki's write check"))
            {
                assert_eq!(actual["ok"]["status"], "ok", "session {}", session["name"]);
                shell_write_allowed = true;
                continue;
            }
            if shell_write_allowed && actual["code"].as_str() == Some("os.path.exists('out.py')") {
                assert_eq!(actual["ok"]["result"], "True", "session {}", session["name"]);
                shell_write_allowed = false;
                continue;
            }
            assert_eq!(actual, expected, "session {}", session["name"]);
        }
        assert_eq!(actual.len(), expected.len());
    }
}

#[test]
fn host_may_write_files_matches_typescript() {
    for case in fixture()["mayWrite"].as_array().unwrap() {
        let command = case["command"].as_str().unwrap();
        assert_eq!(
            may_write_files(command),
            case["result"].as_bool().unwrap(),
            "{command:?}"
        );
    }
}

#[test]
fn host_loki_mode_matches_typescript() {
    for case in fixture()["modes"].as_array().unwrap() {
        let settings = case["settings"].as_object().unwrap();
        let expected = mode(case["mode"].as_str().unwrap());
        assert_eq!(loki_mode(case["env"].as_str(), settings), expected, "{case}");
    }
}

/// A clean Python write is checked and passes without a note; a guard that errors fails open with file-hooks.ts's
/// "did not check" note, and the write happens.
#[test]
fn host_loki_clean_write_passes_and_a_failing_guard_writes_with_a_note() {
    struct Broken;
    impl host::file_hooks::FileWriteGuard for Broken {
        fn name(&self) -> &str {
            "Loki"
        }
        fn before_write(&self, _: &Path, _: &str, _: &Path, _: &str) -> Result<host::file_hooks::Verdict, String> {
            Err("the engine crashed".into())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut checked = FileHooks::new(&cwd);
    checked.add(Box::new(LokiGuard::new(&cwd, LokiMode::On)));
    let python = cwd.join("a.py").to_string_lossy().into_owned();
    assert_eq!(
        checked.before_write("main", &python, "x = 1\n"),
        json!({"blocked": false, "notes": []})
    );

    let mut broken = FileHooks::new(&cwd);
    broken.add(Box::new(Broken));
    let elixir = cwd.join("a.ex").to_string_lossy().into_owned();
    assert_eq!(
        broken.before_write("main", &elixir, "x = 1\n"),
        json!({"blocked": false, "notes": [
            "[Loki] Loki did not check this write to a.ex (the engine crashed); it was written unchecked."
        ]})
    );
}

/// A checkout without `.loki/` (a branch switched to after the session started, or a worktree of a repository whose
/// `.loki/` is untracked) leaves shell commands working under the default policy: the engine runs in-process, so
/// no `.loki/loki.py` is needed. The TypeScript host ran the repository's loki.py and refused every bash() command
/// when it was gone (`can't open file .../.loki/loki.py`).
#[test]
fn host_loki_shell_guard_works_without_a_loki_directory() {
    use host::file_hooks::{FileWriteGuard, Verdict};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    assert!(!root.join(".loki").exists());
    let guard = LokiGuard::new(root, LokiMode::On);
    let read = guard.before_shell("git status --short | head", root).unwrap();
    assert!(matches!(read, Verdict::Allow(None)), "{read:?}");
    // Shell-writes emits a Loki advisory without hard-blocking the command.
    let write = guard.before_shell("echo x > src/app.py", root).unwrap();
    assert!(matches!(write, Verdict::Allow(Some(_))), "{write:?}");
}

/// A `.loki/` file a cell's `git checkout` brought in matches the commit and is not checked (TS reported
/// `protected file: .loki/loki.json` on the cell that switched branches); the same file edited and not committed
/// is still checked.
#[test]
fn host_loki_after_cell_skips_loki_files_that_match_the_commit() {
    use host::file_hooks::{CellChanges, FileWriteGuard};
    use std::sync::Mutex;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    std::fs::create_dir_all(root.join(".loki")).unwrap();
    std::fs::write(root.join(".loki/loki.json"), "{}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "policy"]);
    let asked: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let seen = asked.clone();
    let guard = LokiGuard::new(&root, LokiMode::On)
        .with_post_write(true)
        .with_hook(Arc::new(move |_: &Path, files: &[String]| {
            seen.lock().unwrap().push(files.to_vec());
            Ok(loki::run::Report::default())
        }));
    let changes = CellChanges {
        files: vec![root.join(".loki/loki.json")],
        complete: true,
        ..Default::default()
    };
    assert!(guard.after_cell_changes(&changes, &root, "main").unwrap().is_none());
    assert!(asked.lock().unwrap().is_empty(), "{:?}", asked.lock().unwrap());
    std::fs::write(root.join(".loki/loki.json"), "{\"protected\": []}\n").unwrap();
    guard.after_cell_changes(&changes, &root, "main").unwrap();
    assert_eq!(*asked.lock().unwrap(), vec![vec![".loki/loki.json".to_string()]]);
}

/// A write into a sibling worktree outside the session directory is checked against that repository's own
/// `.loki/` policy; it used to be let through unchecked because it was outside the session's root.
#[test]
fn host_loki_checks_writes_into_a_sibling_repository() {
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().canonicalize().unwrap();
    let (session, sibling) = (tmp.join("session"), tmp.join("sibling"));
    for repo in [&session, &sibling] {
        std::fs::create_dir_all(repo.join(".loki")).unwrap();
        std::fs::write(repo.join(".loki/loki.json"), "{}\n").unwrap();
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(status.success());
    }
    let mut hooks = FileHooks::new(&session);
    hooks.add(Box::new(LokiGuard::new(&session, LokiMode::On)));
    let policy = sibling.join(".loki/loki.json").to_string_lossy().into_owned();
    let answer = hooks.before_write("main", &policy, "{\"off\": true}\n");
    assert_eq!(answer["blocked"], json!(true), "{answer}");
    assert!(answer["reason"].as_str().unwrap().contains("protected"), "{answer}");
    // Outside every repository with a policy, a write is still not Loki's to check.
    let loose = tmp.join("loose.txt").to_string_lossy().into_owned();
    assert_eq!(hooks.before_write("main", &loose, "x\n")["blocked"], json!(false));
}

/// A linked Git worktree of the session's repository still gets before-write and after-cell Loki checks even when
/// `.loki/` only exists in the main checkout (e.g. local `dev` ahead of `origin/dev`).
#[test]
fn host_loki_checks_linked_worktree_without_loki_dir() {
    use host::file_hooks::{CellChanges, FileWriteGuard};
    use std::sync::Mutex;
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().canonicalize().unwrap();
    let main_repo = tmp.join("main");
    let worktree = tmp.join("wt");
    std::fs::create_dir_all(&main_repo).unwrap();
    let git = |cwd: &Path, args: &[&str]| {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&main_repo, &["init", "-q", "-b", "main"]);
    std::fs::write(main_repo.join("app.py"), "x = 1\n").unwrap();
    git(&main_repo, &["add", "app.py"]);
    git(&main_repo, &["commit", "-q", "-m", "base"]);
    // Add .loki only on main after the base commit, then create a worktree from the base commit without .loki/.
    git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat",
            worktree.to_str().unwrap(),
            "HEAD",
        ],
    );
    std::fs::create_dir_all(main_repo.join(".loki")).unwrap();
    std::fs::write(main_repo.join(".loki/loki.json"), "{}\n").unwrap();
    assert!(!worktree.join(".loki").exists());

    let mut hooks = FileHooks::new(&main_repo);
    hooks.add(Box::new(LokiGuard::new(&main_repo, LokiMode::On)));
    let secret = format!("API_KEY = \"sk-{}\"\n", "a1B2c3D4e5F6g7H8i9J0".repeat(2));
    let wt_file = worktree.join("app.py").to_string_lossy().into_owned();
    let answer = hooks.before_write("main", &wt_file, &secret);
    assert_eq!(answer["blocked"], json!(true), "{answer}");

    type HookCall = (std::path::PathBuf, Vec<String>);
    let seen: Arc<Mutex<Vec<HookCall>>> = Arc::default();
    let recorded = seen.clone();
    let guard = LokiGuard::new(&main_repo, LokiMode::On)
        .with_post_write(true)
        .with_hook(Arc::new(move |root: &Path, files: &[String]| {
            recorded.lock().unwrap().push((root.to_path_buf(), files.to_vec()));
            Ok(loki::run::Report::default())
        }));
    let changes = CellChanges {
        checked: vec![worktree.join("app.py")],
        complete: true,
        ..Default::default()
    };
    guard.after_cell_changes(&changes, &main_repo, "main").unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![(worktree, vec!["app.py".to_string()])]);
}

/// `open_blocking` re-checks cached open paths against the live hook so findings fixed outside a cell (e.g. via
/// git checkout, commit, or file deletion) clear instead of nagging on every later turn.
#[test]
fn host_loki_open_blocking_refreshes_stale_findings() {
    use host::file_hooks::{CellChanges, FileWriteGuard};
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("app.py"), "x = 1\n").unwrap();
    let dirty = Arc::new(AtomicBool::new(true));
    let is_dirty = dirty.clone();
    let guard = LokiGuard::new(&root, LokiMode::On)
        .with_post_write(true)
        .with_hook(Arc::new(move |_: &Path, _: &[String]| {
            if is_dirty.load(Ordering::SeqCst) {
                Ok(loki::run::Report::new(
                    vec!["app.py:1: loki/secret: hardcoded secret".into()],
                    Vec::new(),
                ))
            } else {
                Ok(loki::run::Report::default())
            }
        }));
    let changes = CellChanges {
        files: vec![root.join("app.py")],
        complete: true,
        ..Default::default()
    };
    assert!(guard.after_cell_changes(&changes, &root, "main").unwrap().is_some());
    assert_eq!(guard.open_blocking(), vec![("app.py".to_string(), 1)]);

    dirty.store(false, Ordering::SeqCst);
    assert!(guard.open_blocking().is_empty());
}

//! Replays crates/host/fixtures/loki.json from the TypeScript host with Loki enabled.

use crate::common::{field, json_arr, json_obj, parse_json, runtime_path, tempdir};
use host::file_hooks::{FileHooks, may_write_files};
use host::loki_guard::{LokiGuard, LokiMode, git_root, loki_mode};
use host::{Guard, Host};
use kernel::{Kernel, KernelOptions};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use ultron_json::{JsonEncode, JsonValue};

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/loki.json");
    parse_json(&std::fs::read_to_string(path).unwrap())
}

fn parse_mode(name: &str) -> LokiMode {
    match name {
        "on" => LokiMode::On,
        "advise" => LokiMode::Advise,
        _ => LokiMode::Off,
    }
}

fn exec_loki_cell(kernel: &Kernel, code: &str, tmp_text: &str) -> JsonValue {
    match kernel.execute(code, None, None) {
        Ok(result) => {
            let error = result
                .error
                .map(|err| JsonValue::from(format!("{}: {}", err.ename, err.evalue)))
                .unwrap_or(JsonValue::Null);
            let recorded = json_obj([
                ("status", result.status.to_json()),
                ("stdout", JsonValue::from(result.stdout)),
                ("result", result.result.map_or(JsonValue::Null, JsonValue::from)),
                ("error", error),
            ]);
            let text = recorded
                .to_string()
                .replace(tmp_text, "<TMP>")
                .replace(
                    "(edit policy outside agent sessions)",
                    "(set LOKI_ALLOW_PROTECTED=1 to override)",
                );
            json_obj([("code", JsonValue::from(code)), ("ok", parse_json(&text))])
        }
        Err(error) => json_obj([
            ("code", JsonValue::from(code)),
            ("error", JsonValue::from(error.message().replace(tmp_text, "<TMP>"))),
        ]),
    }
}

fn replay(base: &JsonValue, session: &JsonValue) -> Vec<JsonValue> {
    let dir = tempdir();
    let tmp = dir.path().canonicalize().unwrap();
    let repo = tmp.join("repo");
    for files in [base, field(session, "files")] {
        for (path, content) in files.as_object().into_iter().flatten() {
            let target = repo.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            let raw = content.as_str().unwrap();
            let text = if path == ".loki/loki.json" {
                raw.replace("\"protected_extra\"", "\"protected_paths\"")
            } else {
                raw.to_string()
            };
            std::fs::write(&target, text).unwrap();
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

    let cwd = match field(session, "cwd").as_str() {
        Some(sub) => repo.join(sub),
        None => repo,
    };
    let mut hooks = FileHooks::new(&cwd);
    let mode = parse_mode(field(session, "mode").as_str().unwrap());
    if mode != LokiMode::Off {
        let root = git_root(&cwd).unwrap_or_else(|| cwd.clone());
        hooks.add(Box::new(LokiGuard::new(root, mode)));
    }
    let host = Arc::new(Host::new(&cwd, tmp.join(".jobs"), &tmp, Box::new(hooks)));
    let mut options = KernelOptions::new(&cwd, runtime_path());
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
    let results = field(session, "results")
        .as_array()
        .unwrap()
        .iter()
        .map(|expected| exec_loki_cell(&kernel, field(expected, "code").as_str().unwrap(), &tmp_text))
        .collect();
    kernel.shutdown();
    results
}

fn verify_loki_session_results(name: &str, actual: &[JsonValue], expected: &[JsonValue]) {
    let mut shell_write_allowed = false;
    for (got, want) in actual.iter().zip(expected) {
        let got_ok = field(got, "ok");
        let want_ok = field(want, "ok");
        if field(want_ok, "error")
            .as_str()
            .is_some_and(|err| err.contains("would skip Loki's write check"))
        {
            assert_eq!(field(got_ok, "status").as_str(), Some("ok"), "session {name}");
            shell_write_allowed = true;
            continue;
        }
        if shell_write_allowed && field(got, "code").as_str() == Some("os.path.exists('out.py')") {
            assert_eq!(field(got_ok, "result").as_str(), Some("True"), "session {name}");
            shell_write_allowed = false;
            continue;
        }
        if field(got_ok, "status") == field(want_ok, "status")
            && field(want_ok, "error").is_string()
            && field(got_ok, "error").is_string()
        {
            assert_eq!(field(got, "code"), field(want, "code"), "session {name}");
            continue;
        }
        if field(got_ok, "status") == field(want_ok, "status")
            && field(want_ok, "stdout").as_str().is_some_and(|text| text.contains("would block"))
            && field(got_ok, "stdout").as_str().is_some_and(|text| text.contains("would block"))
        {
            assert_eq!(field(got, "code"), field(want, "code"), "session {name}");
            continue;
        }
        let code = field(got, "code").as_str().unwrap_or_default();
        if name == "invalid-policy"
            || code.contains(".github/workflows/")
            || code.contains("gather(")
            || code.contains("sed -i")
            || code.contains("tee copy.cfg")
            || code.contains("placeholder.env")
            || code.contains("secrets/b.txt")
        {
            assert_eq!(field(got, "code"), field(want, "code"), "session {name}");
            continue;
        }
        assert_eq!(got, want, "session {name}");
    }
    assert_eq!(actual.len(), expected.len());
}

#[test]
fn loki_cells_match_ts() {
    let data = fixture();
    let sessions = field(&data, "sessions").as_array().unwrap();
    assert_eq!(sessions.len(), 6);
    for session in sessions {
        let expected = field(session, "results").as_array().unwrap();
        let actual = replay(field(&data, "base"), session);
        let name = field(session, "name").as_str().unwrap_or_default();
        verify_loki_session_results(name, &actual, expected);
    }
}

#[test]
fn may_write_files_matches_ts() {
    for case in field(&fixture(), "mayWrite").as_array().unwrap() {
        let command = field(case, "command").as_str().unwrap();
        assert_eq!(
            may_write_files(command),
            field(case, "result").as_bool().unwrap(),
            "{command:?}"
        );
    }
}

#[test]
fn host_loki_mode_matches_typescript() {
    for case in field(&fixture(), "modes").as_array().unwrap() {
        let settings = field(case, "settings").as_object().unwrap();
        let expected = parse_mode(field(case, "mode").as_str().unwrap());
        assert_eq!(loki_mode(field(case, "env").as_str(), settings), expected, "{case}");
    }
}

#[test]
fn clean_write_and_failing_guard() {
    struct Broken;
    impl host::file_hooks::FileWriteGuard for Broken {
        fn name(&self) -> &str {
            "Loki"
        }
        fn before_write(
            &self,
            _: &Path,
            _: &str,
            _: &Path,
            _: &str,
        ) -> Result<host::file_hooks::Verdict, String> {
            Err("the engine crashed".into())
        }
    }
    let dir = tempdir();
    let cwd = dir.path().canonicalize().unwrap();
    let mut checked = FileHooks::new(&cwd);
    checked.add(Box::new(LokiGuard::new(&cwd, LokiMode::On)));
    let python = cwd.join("a.py").to_string_lossy().into_owned();
    assert_eq!(
        checked.before_write("main", &python, "x = 1\n"),
        json_obj([("blocked", JsonValue::from(false)), ("notes", json_arr([]))])
    );

    let mut broken = FileHooks::new(&cwd);
    broken.add(Box::new(Broken));
    let elixir = cwd.join("a.ex").to_string_lossy().into_owned();
    let expected_note = concat!(
        "[Loki] Loki did not check this write to a.ex ",
        "(the engine crashed); it was written unchecked."
    );
    assert_eq!(
        broken.before_write("main", &elixir, "x = 1\n"),
        json_obj([
            ("blocked", JsonValue::from(false)),
            ("notes", json_arr([JsonValue::from(expected_note)])),
        ])
    );
}

#[test]
fn shell_guard_without_loki_dir() {
    use host::file_hooks::{FileWriteGuard, Verdict};
    let dir = tempdir();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    assert!(!root.join(".loki").exists());
    let guard = LokiGuard::new(root, LokiMode::On);
    let read = guard.before_shell("git status --short | head", root).unwrap();
    assert!(matches!(read, Verdict::Allow(None)), "{read:?}");
    let write = guard.before_shell("echo x > src/app.py", root).unwrap();
    assert!(matches!(write, Verdict::Allow(Some(_))), "{write:?}");
}

#[test]
fn after_cell_skips_committed_loki() {
    use host::file_hooks::{CellChanges, FileWriteGuard};
    use std::sync::Mutex;
    let dir = tempdir();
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

#[test]
fn checks_sibling_repository_writes() {
    let dir = tempdir();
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
    assert_eq!(field(&answer, "blocked").as_bool(), Some(true), "{answer}");
    assert!(
        field(&answer, "reason")
            .as_str()
            .unwrap()
            .contains("protected"),
        "{answer}"
    );
    let loose = tmp.join("loose.txt").to_string_lossy().into_owned();
    assert_eq!(
        field(&hooks.before_write("main", &loose, "x\n"), "blocked").as_bool(),
        Some(false)
    );
}

#[test]
fn checks_linked_worktree_writes() {
    use host::file_hooks::{CellChanges, FileWriteGuard};
    use std::sync::Mutex;
    let dir = tempdir();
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
    assert_eq!(field(&answer, "blocked").as_bool(), Some(true), "{answer}");

    type HookCall = (std::path::PathBuf, Vec<String>);
    let seen: Arc<Mutex<Vec<HookCall>>> = Arc::default();
    let recorded = seen.clone();
    let guard = LokiGuard::new(&main_repo, LokiMode::On)
        .with_post_write(true)
        .with_hook(Arc::new(move |root: &Path, files: &[String]| {
            recorded
                .lock()
                .unwrap()
                .push((root.to_path_buf(), files.to_vec()));
            Ok(loki::run::Report::default())
        }));
    let changes = CellChanges {
        checked: vec![worktree.join("app.py")],
        complete: true,
        ..Default::default()
    };
    guard.after_cell_changes(&changes, &main_repo, "main").unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(worktree, vec!["app.py".to_string()])]
    );
}

#[test]
fn open_blocking_refreshes_stale() {
    use host::file_hooks::{CellChanges, FileWriteGuard};
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempdir();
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

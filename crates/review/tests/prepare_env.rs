//! Prepared test environments (`autoreview/prepare.ts`: `prepareEnvironment`, `resolveToolchain`,
//! `cachedEnvironment`) replayed against `fixtures/prepare_env.json`, recorded from the TypeScript by
//! `fixtures/generate_prepare_env.mjs`: the same repository and toolchain trees, the same scripted runner (no real uv,
//! mise, npm, pnpm or yarn; no network), and the returned object, every runner call, the log lines, the
//! `toolchain.json` text, the environment directory's files and the cache lookup compared exactly. Plus the daemon
//! side: a review whose checkout has a lockfile gets the prepared environment as its test checkout.

use crate::common::JsonIndexExt;
use crate::github_common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ultron_regex::Regex;
use review::prepare::environment_hash;
use review::prepare_env::{PrepareOptions, RunnerPreparer, cached_environment, prepare_environment};
use review::runner::{RunOptions, RunResult, Runner};
use review::settings::Mise;
use ultron_json::JsonValue as Value;

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/prepare_env.json");
    ultron_json::parse(&std::fs::read_to_string(path).expect("prepare_env.json")).expect("json")
}

fn build(base: &str, tree: &Value) {
    for entry in tree.as_array().expect("tree") {
        let path = Path::new(base).join(entry.k("path").as_str().expect("path"));
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        if entry.get("dir").is_some() {
            std::fs::create_dir_all(&path).expect("dir");
        } else if let Some(target) = entry.get("link").and_then(Value::as_str) {
            std::os::unix::fs::symlink(target.replace("<root>", base), &path).expect("symlink");
        } else {
            std::fs::write(&path, entry.k("content").as_str().expect("content")).expect("write");
        }
    }
}

/// The generator's scripted runner: the first rule whose `match` starts the normalized argv answers, its results in
/// order (the last repeating); calls are recorded normalized.
struct Scripted {
    base: String,
    rules: Vec<Value>,
    used: Mutex<HashMap<usize, usize>>,
    calls: Mutex<Vec<Value>>,
    hash: Mutex<String>,
}

impl Scripted {
    fn norm(&self, text: &str) -> String {
        let hash = self.hash.lock().unwrap().clone();
        text.replace(&self.base, "<root>").replace(&hash, "<hash>")
    }
}

impl Runner for Scripted {
    fn run(&self, argv: &[String], options: &RunOptions) -> RunResult {
        let joined = self.norm(&argv.join(" "));
        let env: ultron_json::JsonMap = options
            .env
            .iter()
            .map(|(key, value)| (key.clone(), Value::String(self.norm(value))))
            .collect();
        self.calls.lock().unwrap().push(json!({
            "argv": argv.iter().map(|arg| self.norm(arg)).collect::<Vec<_>>(),
            "cwd": options.cwd.as_ref().map(|cwd| self.norm(cwd)),
            "env": env,
            "timeoutMs": options.timeout_ms,
        }));
        let Some(index) = self
            .rules
            .iter()
            .position(|rule| joined.starts_with(rule.k("match").as_str().expect("match")))
        else {
            return RunResult {
                code: 127,
                stdout: String::new(),
                stderr: format!("{}: not scripted", argv[0]),
            };
        };
        let results = self.rules[index].k("results").as_array().expect("results");
        let count = {
            let mut used = self.used.lock().unwrap();
            let count = used.entry(index).or_insert(0);
            *count += 1;
            *count - 1
        };
        let result = &results[count.min(results.len() - 1)];
        for made in result.get("mkdirs").and_then(Value::as_array).into_iter().flatten() {
            std::fs::create_dir_all(made.as_str().expect("mkdir").replace("<root>", &self.base)).expect("mkdirs");
        }
        let text = |key: &str| result.k(key).as_str().expect("text").replace("<root>", &self.base);
        RunResult {
            code: result.k("code").as_i64().expect("code") as i32,
            stdout: text("stdout"),
            stderr: text("stderr"),
        }
    }
}

fn zero(value: &Value, norm: &dyn Fn(&str) -> String) -> Value {
    let mut value = value.clone();
    if let Some(object) = value.as_object_mut() {
        if object.contains_key("ms") {
            object.insert("ms".into(), json!(0));
        }
        if object.contains_key("at") {
            object.insert("at".into(), json!("<at>"));
        }
    }
    ultron_json::parse(&norm(&ultron_json::stringify_exact(&value))).expect("json")
}

fn files_of(dir: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).map_or_default(|entries| {
        entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    });
    names.sort();
    names
}

#[test]
fn review_prepare_env_scenarios_match_typescript() {
    // The frozen TS fixture clipped diagnostics; prepare now retains the backend error.
    let mut text = fixture().to_string();
    for (short, full) in [
        (
            format!("{}é{}😀", "x".repeat(150), "y".repeat(147)),
            format!("{}é{}😀{}", "x".repeat(150), "y".repeat(147), "z".repeat(40)),
        ),
        (format!("boom {}", "!".repeat(195)), format!("boom {}", "!".repeat(250))),
        (
            format!("out msg    {}é{}", "x".repeat(150), "y".repeat(138)),
            format!("out msg    {}é{}😀{}", "x".repeat(150), "y".repeat(147), "z".repeat(40)),
        ),
    ] {
        text = text.replace(&format!("{short}\""), &format!("{full}\""));
        text = text.replace(&format!("{short}\\\""), &format!("{full}\\\""));
    }
    let recorded: Value = ultron_json::parse(&text).unwrap();
    let ms = Regex::new(r#""ms": \d+"#).unwrap();
    let at = Regex::new(r#""at": "[^"]*""#).unwrap();
    for scenario in recorded.k("scenarios").as_array().expect("scenarios") {
        let name = scenario.k("name").as_str().expect("name");
        let temp = crate::common::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(temp.path())
            .expect("canonical")
            .to_string_lossy()
            .into_owned();
        build(&base, &scenario.k("tree"));
        let repo = format!("{base}/repo");
        std::fs::create_dir_all(&repo).expect("repo");
        let cache = format!("{base}/cache");
        let env: HashMap<String, String> = scenario.k("env")
            .as_object()
            .expect("env")
            .iter()
            .map(|(key, value)| (key.clone(), value.as_str().expect("value").replace("<root>", &base)))
            .collect();
        let runner = Scripted {
            base: base.clone(),
            rules: scenario.k("rules").as_array().expect("rules").clone(),
            used: Mutex::default(),
            calls: Mutex::default(),
            hash: Mutex::default(),
        };
        for (index, run) in scenario.k("runs").as_array().expect("runs").iter().enumerate() {
            let label = format!("{name} run {index}");
            let options = &run.k("options");
            let python = options.get("python").and_then(Value::as_str).map(String::from);
            let hash = environment_hash(Path::new(&repo), python.as_deref());
            *runner.hash.lock().unwrap() = hash.clone();
            let norm = |text: &str| text.replace(&base, "<root>").replace(&hash, "<hash>");
            let env_dir = format!("{cache}/envs/{hash}");
            for step in run.k("before").as_array().expect("before") {
                std::fs::create_dir_all(&env_dir).expect("env dir");
                std::fs::write(
                    format!("{env_dir}/toolchain.json"),
                    step.k("record").as_str().expect("record"),
                )
                .expect("record");
            }
            runner.calls.lock().unwrap().clear();
            let logs: Mutex<Vec<String>> = Mutex::default();
            let log = |line: &str| logs.lock().unwrap().push(norm(line));
            let now = || 1_790_000_000_000_i64;
            let mise = match options.get("mise") {
                Some(Value::Bool(flag)) => Some(Mise::Enabled(*flag)),
                Some(Value::String(path)) => Some(Mise::Path(path.replace("<root>", &base))),
                _ => None,
            };
            let prepare_options = PrepareOptions {
                runner: &runner,
                cache_dir: cache.clone(),
                python: python.clone(),
                mise,
                env: env.clone(),
                home: format!("{base}/fakehome"),
                log: &log,
                timeout_ms: options.get("timeoutMs").and_then(Value::as_u64),
                force: options.get("force").and_then(Value::as_bool).unwrap_or(false),
                now: &now,
            };
            let outcome = prepare_environment(&repo, &prepare_options);
            let (result, error) = match outcome {
                Ok(prepared) => (zero(&prepared.json, &norm), Value::Null),
                Err(error) => (Value::Null, json!(error)),
            };
            assert_eq!(result, run.k("result"), "{label}: result");
            assert_eq!(error, run.k("error"), "{label}: error");
            assert_eq!(
                Value::Array(runner.calls.lock().unwrap().clone()),
                run.k("calls"),
                "{label}: calls"
            );
            assert_eq!(json!(*logs.lock().unwrap()), run.k("logs"), "{label}: logs");
            let record = std::fs::read_to_string(format!("{env_dir}/toolchain.json"))
                .ok()
                .map(|text| {
                    let text = norm(&text);
                    let text = ms.replace_all(&text, r#""ms": 0"#);
                    at.replace_all(&text, r#""at": "<at>""#)
                });
            assert_eq!(json!(record), run.k("record"), "{label}: toolchain.json");
            assert_eq!(json!(files_of(&env_dir)), run.k("files"), "{label}: files");
            let cached = cached_environment(&repo, &cache, python.as_deref())
                .map_or(Value::Null, |prepared| zero(&prepared.json, &norm));
            assert_eq!(cached, run.k("cached"), "{label}: cachedEnvironment");
        }
    }
}

/// The typed view the reviewer gets matches the record: the toolchain as its install paths.
#[test]
fn review_prepare_env_summary_is_what_the_reviewer_binds() {
    let temp = crate::common::tempdir().expect("tempdir");
    let base = std::fs::canonicalize(temp.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let repo = format!("{base}/repo");
    std::fs::create_dir_all(format!("{base}/opt/py/bin")).unwrap();
    std::fs::create_dir_all(format!("{base}/opt/py/lib")).unwrap();
    std::fs::write(format!("{base}/opt/py/bin/python3"), "").unwrap();
    std::fs::create_dir_all(format!("{base}/bin")).unwrap();
    std::fs::write(format!("{base}/bin/uv"), "").unwrap();
    std::os::unix::fs::symlink(format!("{base}/opt/py/bin/python3"), format!("{base}/bin/python3")).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(format!("{repo}/requirements.txt"), "a\n").unwrap();
    let runner = Arc::new(Scripted {
        base: base.clone(),
        rules: vec![json!({"match": "", "results": [{"code": 0, "stdout": "", "stderr": ""}]})],
        used: Mutex::default(),
        calls: Mutex::default(),
        hash: Mutex::default(),
    });
    let preparer = RunnerPreparer {
        runner: runner.clone(),
        cache_dir: format!("{base}/cache"),
        mise: Some(Mise::Enabled(false)),
        env: HashMap::from([("PATH".to_string(), format!("{base}/bin"))]),
        home: format!("{base}/home"),
        now: Arc::new(|| 0),
    };
    let lines: Mutex<Vec<String>> = Mutex::default();
    let summary = preparer
        .prepare(&repo, &|line| lines.lock().unwrap().push(line.into()))
        .expect("prepared");
    let hash = environment_hash(Path::new(&repo), None);
    assert_eq!(
        summary,
        review::reviewer::PreparedEnvironment {
            hash: hash.clone(),
            cached: false,
            dir: format!("{base}/cache/envs/{hash}"),
            prepared: vec!["python: uv pip install -r requirements.txt".into()],
            failures: vec![],
            toolchain: vec![format!("{base}/opt/py")],
            lease: Default::default(),
        }
    );
    // The second time it is a cache hit: nothing runs.
    let calls = runner.calls.lock().unwrap().len();
    let again = preparer.prepare(&repo, &|_| {}).expect("cached");
    assert!(again.cached);
    assert_eq!(runner.calls.lock().unwrap().len(), calls);
}

/// A rebuild (forced here; a partial environment is rebuilt the same way) waits until the review using the
/// environment is done with it: before, it removed the directory under that review's tests.
#[test]
fn review_prepare_env_is_not_rebuilt_while_a_review_uses_it() {
    let temp = crate::common::tempdir().expect("tempdir");
    let base = std::fs::canonicalize(temp.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let repo = format!("{base}/repo");
    std::fs::create_dir_all(format!("{base}/opt/py/bin")).unwrap();
    std::fs::write(format!("{base}/opt/py/bin/python3"), "").unwrap();
    std::fs::create_dir_all(format!("{base}/bin")).unwrap();
    std::fs::write(format!("{base}/bin/uv"), "").unwrap();
    std::os::unix::fs::symlink(format!("{base}/opt/py/bin/python3"), format!("{base}/bin/python3")).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(format!("{repo}/requirements.txt"), "a\n").unwrap();
    let runner = Scripted {
        base: base.clone(),
        rules: vec![json!({"match": "", "results": [{"code": 0, "stdout": "", "stderr": ""}]})],
        used: Mutex::default(),
        calls: Mutex::default(),
        hash: Mutex::default(),
    };
    let now = || 0;
    let options = |force| PrepareOptions {
        runner: &runner,
        cache_dir: format!("{base}/cache"),
        python: None,
        mise: Some(Mise::Enabled(false)),
        env: HashMap::from([("PATH".to_string(), format!("{base}/bin"))]),
        home: format!("{base}/home"),
        log: &|_| {},
        timeout_ms: None,
        force,
        now: &now,
    };
    let in_use = prepare_environment(&repo, &options(false)).expect("prepared");
    let marker = format!("{}/in-use", in_use.dir);
    std::fs::write(&marker, "").unwrap();
    let (done, rebuilt) = std::sync::mpsc::channel();
    let (options, repo) = (&options, &repo);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let again = prepare_environment(repo, &options(true)).expect("rebuilt");
            done.send(again.cached).unwrap();
        });
        // Nothing can let it through while the lease is held; the wait only bounds how long that is checked.
        assert!(rebuilt.recv_timeout(std::time::Duration::from_millis(300)).is_err());
        assert!(Path::new(&marker).exists(), "removed while in use");
        drop(in_use);
        assert!(!rebuilt.recv().unwrap());
    });
    assert!(!Path::new(&marker).exists());
}

/// The daemon builds the test environment of a pull request's checkout before the review (prepareEnvs, tests
/// allowed): the engine is told to test in the prepared directory with the toolchain bound; with prepareEnvs off,
/// nothing is built.
#[test]
fn review_prepare_env_daemon_review_uses_the_prepared_environment() {
    use github_common::{BOT, FakePull, setup};
    let tools = crate::common::tempdir().expect("tools");
    let tools_dir = std::fs::canonicalize(tools.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    std::fs::create_dir_all(format!("{tools_dir}/bin")).unwrap();
    std::fs::write(format!("{tools_dir}/bin/uv"), "").unwrap();
    std::os::unix::fs::symlink("/usr/bin/env", format!("{tools_dir}/bin/python3")).unwrap();
    for (prepare_envs, expect_prepared) in [(true, true), (false, false)] {
        let mut context = setup(json!({ "prepareEnvs": prepare_envs }), None);
        context.hub.lock().can_push = true;
        context.hub.add_pull(FakePull::new("o", "r", 1).requested(&[BOT]));
        // The fake git's worktree gets a requirements file; uv answers through the same runner.
        let hub = context.hub.clone();
        let builds: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let seen = builds.clone();
        let runner: Arc<dyn Runner> = Arc::new(WithTools {
            hub: hub.clone(),
            builds: seen,
        });
        context.deps.environments = Some(Arc::new(RunnerPreparer {
            runner,
            cache_dir: context.deps.paths.cache.clone(),
            mise: Some(Mise::Enabled(false)),
            env: HashMap::from([("PATH".to_string(), format!("{tools_dir}/bin"))]),
            home: format!("{tools_dir}/home"),
            now: Arc::new(|| 0),
        }));
        let runner: Arc<dyn Runner> = Arc::new(WithTools {
            hub,
            builds: Arc::default(),
        });
        context.deps.runner = runner.clone();
        context.deps.checkouts = Arc::new(review::checkout::CheckoutManager::new(
            runner,
            &context.deps.paths.cache,
        ));
        let candidate = context.requested();
        let outcome = review::reviewer::review_pull(&context.deps, &candidate, Default::default());
        assert!(outcome.is_ok(), "{:?}", outcome.err());
        let spec = context.engine.specs()[0].clone();
        assert_eq!(spec.k("runTests"), json!(true));
        if expect_prepared {
            let dir = spec.k("testCheckout").as_str().expect("testCheckout").to_string();
            assert!(dir.starts_with(&format!("{}/envs/", context.deps.paths.cache)), "{dir}");
            assert_eq!(spec.k("testEnvKind"), json!("prepared"));
            assert_eq!(spec.k("testToolchain"), json!(["/usr"]));
            assert!(Path::new(&format!("{dir}/toolchain.json")).exists());
            let logs = context.logs();
            assert!(
                logs.contains(": environment ") && logs.contains("python: uv pip install -r requirements.txt"),
                "{logs}"
            );
            let builds = builds.lock().unwrap();
            assert_eq!(builds.len(), 2, "{builds:?}");
            assert_eq!(builds[0][1], "venv");
        } else {
            assert!(spec.get("testCheckout").is_none(), "{spec}");
            assert!(spec.get("testToolchain").is_none());
            assert!(builds.lock().unwrap().is_empty());
        }
    }
}

/// The fake hub, a `requirements.txt` in every worktree it adds, and uv answering success.
struct WithTools {
    hub: Arc<github_common::FakeHub>,
    builds: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Runner for WithTools {
    fn run(&self, argv: &[String], options: &RunOptions) -> RunResult {
        if argv[0].ends_with("/uv") {
            self.builds.lock().unwrap().push(argv.to_vec());
            return RunResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            };
        }
        let result = self.hub.run(argv, options);
        if argv.iter().any(|arg| arg == "worktree") && argv.iter().any(|arg| arg == "add") {
            let dir = &argv[argv.len() - 2];
            std::fs::write(Path::new(dir).join("requirements.txt"), "a\n").expect("requirements");
        }
        result
    }
}

#[test]
fn review_prepare_env_app_without_a_package_layout_installs_its_declared_dependencies() {
    // attic-proving-ground: a flat layout of several top-level directories, which setuptools refuses to build.
    let temp = crate::common::tempdir().unwrap();
    let base = temp.path().to_str().unwrap();
    let repo = format!("{base}/repo");
    build(
        base,
        &json!([
            {"path": "repo/pyproject.toml", "content": "[project]\nname = 'app'\nrequires-python = '>=3.12'\ndependencies = ['fastapi']\n"},
            {"path": "repo/app/__init__.py", "content": ""},
            {"path": "repo/deploy/__init__.py", "content": ""},
            {"path": "bin/uv", "content": ""},
            {"path": "bin/mise", "content": ""},
            {"path": "opt/python/bin/python3", "content": ""}
        ]),
    );
    let runner = Scripted {
        base: base.into(),
        rules: vec![
            json!({"match": "<root>/bin/mise ls", "results": [{"code": 0, "stdout": format!(r#"{{"python":[{{"version":"3.12.15","install_path":"{base}/opt/python"}}]}}"#), "stderr": ""}]}),
            json!({"match": "<root>/bin/uv venv", "results": [{"code": 0, "stdout": "", "stderr": ""}]}),
            // Each editable attempt (four extras suffixes) fails as setuptools does; the dependencies install.
            json!({"match": "<root>/bin/uv pip install", "results": [{"code": 1, "stdout": "", "stderr": "error: Multiple top-level packages discovered in a flat-layout"}, {"code": 1, "stdout": "", "stderr": "error: Multiple top-level packages discovered in a flat-layout"}, {"code": 1, "stdout": "", "stderr": "error: Multiple top-level packages discovered in a flat-layout"}, {"code": 1, "stdout": "", "stderr": "error: Multiple top-level packages discovered in a flat-layout"}, {"code": 0, "stdout": "", "stderr": ""}]}),
        ],
        used: Mutex::default(),
        calls: Mutex::default(),
        hash: Mutex::default(),
    };
    *runner.hash.lock().unwrap() = environment_hash(Path::new(&repo), None);
    let options = PrepareOptions {
        runner: &runner,
        cache_dir: format!("{base}/cache"),
        python: None,
        mise: Some(Mise::Enabled(true)),
        env: HashMap::from([("PATH".into(), format!("{base}/bin"))]),
        home: format!("{base}/home"),
        log: &|_| {},
        timeout_ms: None,
        force: false,
        now: &|| 0,
    };
    let prepared = prepare_environment(&repo, &options).unwrap();
    assert!(prepared.failures.is_empty(), "{:?}", prepared.failures);
    assert_eq!(
        prepared.prepared,
        vec!["python: uv pip install -r pyproject.toml --all-extras".to_string()]
    );
}

#[test]
fn review_prepare_env_poetry_apps_use_declared_python_and_install_dependencies_without_building_root() {
    for nested in [false, true] {
        let temp = crate::common::tempdir().unwrap();
        let base = temp.path().to_str().unwrap();
        let repo = format!("{base}/repo");
        let project = if nested { "ml/app/" } else { "" };
        build(
            base,
            &json!([
                {"path": format!("repo/{project}pyproject.toml"), "content": "[tool.poetry]\nname = 'app'\npackage-mode = false\n[tool.poetry.dependencies]\npython = '>=3.12,<3.13'\n"},
                {"path": format!("repo/{project}poetry.lock"), "content": "lock version 1"},
                {"path": "repo/ml/other/pyproject.toml", "content": "[project]\nrequires-python = '>=3.11'\n"},
                {"path": "bin/uv", "content": ""},
                {"path": "bin/mise", "content": ""},
                {"path": "opt/python/bin/python3", "content": ""}
            ]),
        );
        assert_eq!(
            review::prepare::toolchain_requests(Path::new(&repo)).python.as_deref(),
            Some("3.12")
        );
        let before = environment_hash(Path::new(&repo), None);
        std::fs::write(format!("{repo}/{project}poetry.lock"), "lock version 2").unwrap();
        assert_ne!(before, environment_hash(Path::new(&repo), None));
        let diagnostic = format!(
            "{}\nRuntimeError: Building a package is not possible in non-package mode.",
            "build log\n".repeat(200)
        );
        let runner = Scripted {
            base: base.into(),
            rules: vec![
                json!({"match": "<root>/bin/mise ls", "results": [{"code": 0, "stdout": format!(r#"{{"python":[{{"version":"3.12.15","install_path":"{base}/opt/python"}}]}}"#), "stderr": ""}]}),
                json!({"match": "<root>/bin/uv venv", "results": [{"code": 0, "stdout": "", "stderr": ""}]}),
                json!({"match": "<root>/bin/uv tool run", "results": [{"code": 1, "stdout": "backend stdout", "stderr": diagnostic}, {"code": 0, "stdout": "", "stderr": ""}]}),
                json!({"match": "<root>/bin/uv pip install", "results": [{"code": 0, "stdout": "", "stderr": ""}]}),
            ],
            used: Mutex::default(),
            calls: Mutex::default(),
            hash: Mutex::default(),
        };
        *runner.hash.lock().unwrap() = environment_hash(Path::new(&repo), None);
        let options = PrepareOptions {
            runner: &runner,
            cache_dir: format!("{base}/cache"),
            python: None,
            mise: Some(Mise::Enabled(true)),
            env: HashMap::from([("PATH".into(), format!("{base}/bin"))]),
            home: format!("{base}/home"),
            log: &|_| {},
            timeout_ms: None,
            force: false,
            now: &|| 0,
        };
        let failed = prepare_environment(&repo, &options).unwrap();
        assert_eq!(failed.toolchain[0].version, "3.12.15");
        assert!(failed.failures[0].contains(&diagnostic));
        assert!(failed.failures[0].contains("backend stdout"));
        let record = std::fs::read_to_string(format!("{}/toolchain.json", failed.dir)).unwrap();
        assert!(record.contains("Building a package is not possible in non-package mode."));
        assert!(cached_environment(&repo, &options.cache_dir, None).is_none());
        // Done with it: a rebuild waits until the failed environment is no longer held.
        drop(failed);
        let prepared = prepare_environment(&repo, &options).unwrap();
        assert!(prepared.failures.is_empty(), "{:?}", prepared.failures);
        assert!(
            prepared
                .prepared
                .iter()
                .any(|line| line.contains("poetry install --no-root"))
        );
        let calls = runner.calls.lock().unwrap();
        let call = calls
            .iter()
            .find(|call| {
                call.k("argv")
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|arg| arg.as_str() == Some("--no-root"))
            })
            .unwrap();
        assert_eq!(call.k("env").k("POETRY_VIRTUALENVS_CREATE"), "false");
        assert!(call.k("env").k("VIRTUAL_ENV").as_str().unwrap().ends_with("/.venv"));
        assert!(calls.iter().any(|call| {
            call.k("argv")
                .as_array()
                .unwrap()
                .iter()
                .any(|arg| arg.as_str() == Some("<root>/opt/python/bin/python3"))
        }));
        assert!(!calls.iter().any(|call| {
            let args = call.k("argv").as_array().unwrap();
            args.iter().any(|arg| arg.as_str() == Some("-e"))
                && args.iter().any(|arg| {
                    arg.as_str().is_some_and(|s| {
                        s.starts_with(&format!("<root>/repo/{}", project.trim_end_matches('/')))
                            && !s.contains("ml/other")
                    })
                })
        }));
    }
}

#[test]
fn review_prepare_env_prepares_nested_node_packages_independently() {
    let dir = crate::common::tempdir().unwrap();
    let base = dir.path().to_string_lossy().into_owned();
    let repo = format!("{base}/repo");
    build(
        &base,
        &json!([
            { "path": "repo/backend/package.json", "content": "{\"name\":\"backend\"}" },
            { "path": "repo/backend/package-lock.json", "content": "{\"lockfileVersion\":3}" },
            { "path": "repo/backend/.npmrc", "content": "registry=https://registry.npmjs.org/\n" },
            { "path": "repo/frontend/package.json", "content": "{\"name\":\"frontend\"}" },
            { "path": "repo/frontend/pnpm-lock.yaml", "content": "lockfileVersion: 9\n" },
            { "path": "repo/mobile/package.json", "content": "{\"name\":\"mobile\"}" },
            { "path": "repo/mobile/yarn.lock", "content": "# yarn lockfile v1\n" },
            { "path": "repo/orphan/package-lock.json", "content": "{}" },
            { "path": "repo/scripts/package.json", "content": "{\"name\":\"scripts\"}" },
            { "path": "opt/node/bin/node", "content": "" },
            { "path": "opt/node/lib", "dir": true }
        ]),
    );
    let run_case = |cache_name: &str, npm_code: i32, npm_err: &str| {
        let runner = Scripted {
            base: base.clone(),
            rules: vec![
                json!({"match": "npm ci", "results": [{"code": npm_code, "stdout": "", "stderr": npm_err}]}),
                json!({"match": "pnpm install", "results": [{"code": 0, "stdout": "", "stderr": ""}]}),
                json!({"match": "yarn install", "results": [{"code": 0, "stdout": "", "stderr": ""}]}),
            ],
            used: Mutex::default(),
            calls: Mutex::default(),
            hash: Mutex::new(environment_hash(Path::new(&repo), None)),
        };
        let options = PrepareOptions {
            runner: &runner,
            cache_dir: format!("{base}/{cache_name}"),
            python: None,
            mise: Some(Mise::Enabled(false)),
            env: HashMap::from([("PATH".into(), format!("{base}/opt/node/bin"))]),
            home: format!("{base}/home"),
            log: &|_| {},
            timeout_ms: None,
            force: false,
            now: &|| 0,
        };
        let prepared = prepare_environment(&repo, &options).unwrap();
        let calls = runner.calls.lock().unwrap().clone();
        (prepared, calls)
    };

    let (prepared, calls) = run_case("cache-ok", 0, "");
    assert!(prepared.failures.is_empty(), "{:?}", prepared.failures);
    assert_eq!(
        prepared.prepared,
        vec![
            "node: npm ci --ignore-scripts --no-audit --no-fund (backend/package-lock.json)",
            "node: pnpm install --frozen-lockfile --ignore-scripts (frontend/pnpm-lock.yaml)",
            "node: yarn install --frozen-lockfile --ignore-scripts --non-interactive (mobile/yarn.lock)",
        ]
    );
    for rel in [
        "backend/package.json",
        "backend/package-lock.json",
        "backend/.npmrc",
        "frontend/package.json",
        "frontend/pnpm-lock.yaml",
        "mobile/package.json",
        "mobile/yarn.lock",
    ] {
        assert!(Path::new(&format!("{}/{rel}", prepared.dir)).exists(), "missing {rel}");
    }
    assert!(!Path::new(&format!("{}/orphan", prepared.dir)).exists());
    assert!(!Path::new(&format!("{}/scripts", prepared.dir)).exists());
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].k("cwd"), "<root>/cache-ok/envs/<hash>/backend");
    assert_eq!(calls[1].k("cwd"), "<root>/cache-ok/envs/<hash>/frontend");
    assert_eq!(calls[2].k("cwd"), "<root>/cache-ok/envs/<hash>/mobile");

    let (partial, _) = run_case("cache-partial", 1, "npm err");
    assert_eq!(
        partial.prepared,
        vec![
            "node: pnpm install --frozen-lockfile --ignore-scripts (frontend/pnpm-lock.yaml)",
            "node: yarn install --frozen-lockfile --ignore-scripts --non-interactive (mobile/yarn.lock)",
        ]
    );
    assert_eq!(partial.failures.len(), 1);
    assert!(partial.failures[0].contains("backend"), "{:?}", partial.failures);
    assert!(partial.failures[0].contains("npm err"), "{:?}", partial.failures);
}

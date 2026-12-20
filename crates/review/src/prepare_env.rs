//! Building prepared test environments (`autoreview/prepare.ts`: `resolveToolchain`, `prepareEnvironment`,
//! `cachedEnvironment`): toolchains resolved (and, when missing, installed) with mise, then the Python virtualenv
//! (uv) and/or the Node modules (npm, pnpm or yarn by lockfile), into `<cache>/envs/<hash>/` with a `toolchain.json`
//! record. Every process goes through the injected [`Runner`]; nothing is installed during a review, only before it.
//! Failures are listed in the result (a limit the review states), never an error; an error is only a file the cache
//! directory could not be written to.
//!
//! Known differences from the TypeScript, outside recorded behaviour:
//! - `pick` orders versions with a numeric, case-insensitive comparison (digit runs by value, other text by
//!   lowercased characters) where the TypeScript used ICU's `localeCompare(..., { numeric: true })`; they agree on
//!   version strings (digits, dots, letters) and may differ on other punctuation.
//! - A cached or listed record whose fields have the wrong types reads them as empty, where the TypeScript would throw
//!   later; an entry of `mise ls --json` whose `version` is not a string never matches.
//! - A cache directory that cannot be written is an `Err` with the OS error's text, not Node's error message.
//! - One environment is built at a time and never removed while in use: `<cache>/envs/<hash>.lock` is held
//!   exclusively (`flock`) to build, and shared by every [`Prepared`] handed out (its [`EnvLease`]) until it is
//!   dropped, by any process. A build that waited for another one uses what that one built, partial or not.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use ultron_json::{JsonDecode, JsonEncode, JsonMap as Map, JsonValue as Value};
use ultron_regex::Regex;

use crate::prepare::{NODE_LOCKS, ToolchainEntry, ToolchainRequests, detect_ecosystems, environment_hash, find_mise};
use crate::reviewer::PreparedEnvironment;
use crate::runner::{RunOptions, RunResult, Runner};
use crate::settings::Mise;
use crate::state::to_json_1;
use jsrt::path::{basename, dirname};

/// `PrepareOptions` of prepare.ts.
pub struct PrepareOptions<'a> {
    pub runner: &'a dyn Runner,
    /// `<cache>/envs` lives under this directory (`autoreviewPaths().cache`).
    pub cache_dir: String,
    /// `--python 3.x`: the Python version to build the virtualenv with (overrides the repository's).
    pub python: Option<String>,
    /// `autoreview.mise`: use mise to resolve and install toolchains (default: when a mise binary is found).
    pub mise: Option<Mise>,
    /// The environment PATH and the binaries are looked up in; also handed to mise.
    pub env: HashMap<String, String>,
    pub home: String,
    pub log: &'a dyn Fn(&str),
    pub timeout_ms: Option<u64>,
    /// Rebuild even when the cache has this hash.
    pub force: bool,
    /// Epoch milliseconds (`Date.now()`).
    pub now: &'a dyn Fn() -> i64,
}

/// What `prepareEnvironment` returns: the typed fields and the whole object as the TypeScript returns it (the
/// record written to `toolchain.json`, or a cached record with `dir`, `hash`, `cached` and `ms` replaced), which
/// `--json` prints.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub dir: String,
    pub hash: String,
    pub prepared: Vec<String>,
    pub cached: bool,
    pub toolchain: Vec<ToolchainEntry>,
    pub failures: Vec<String>,
    pub ms: i64,
    pub json: Value,
    /// Keeps the environment from being rebuilt (removed) while it is in use.
    pub lease: EnvLease,
}

/// A shared hold on `<cache>/envs/<hash>.lock`: a rebuild of that environment waits until every holder is dropped,
/// including one held by the thread that asks for the rebuild. Clones share the hold. It is not part of what a
/// [`Prepared`] is, so every lease compares equal.
#[derive(Debug, Clone, Default)]
pub struct EnvLease {
    _held: Option<std::sync::Arc<fs::File>>,
}

impl PartialEq for EnvLease {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Prepared {
    /// Read from a record object (cached ones may have any shape: wrong types read as empty).
    fn from_record(json: Value) -> Self {
        let text = |key: &str| json.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let strings = |key: &str| -> Vec<String> {
            json.get(key).and_then(Value::as_array).map_or_else(Default::default, |items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(String::from))
                    .collect()
            })
        };
        let toolchain = json.get("toolchain").and_then(Value::as_array).map_or_else(Default::default, |items| {
            items
                .iter()
                .filter_map(|item| ToolchainEntry::from_json(item).ok())
                .collect()
        });
        Prepared {
            dir: text("dir"),
            hash: text("hash"),
            prepared: strings("prepared"),
            cached: json.get("cached").and_then(Value::as_bool).unwrap_or(false),
            toolchain,
            failures: strings("failures"),
            ms: json.get("ms").and_then(Value::as_i64).unwrap_or(0),
            json,
            lease: EnvLease::default(),
        }
    }

    /// What the reviewer needs of it.
    pub fn summary(&self) -> PreparedEnvironment {
        PreparedEnvironment {
            hash: self.hash.clone(),
            cached: self.cached,
            dir: self.dir.clone(),
            prepared: self.prepared.clone(),
            failures: self.failures.clone(),
            toolchain: self.toolchain.iter().map(|entry| entry.path.clone()).collect(),
            lease: self.lease.clone(),
        }
    }
}

/// The last FAILURE_CHARS of stderr then stdout: backend tracebacks put the actionable error last.
const FAILURE_CHARS: usize = 4000;

fn failure_output(result: &RunResult) -> String {
    let text = [jsrt::string::trim(&result.stderr), jsrt::string::trim(&result.stdout)]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let count = text.chars().count();
    if count <= FAILURE_CHARS {
        return text;
    }
    let tail: String = text.chars().skip(count - FAILURE_CHARS).collect();
    format!("...{tail}")
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn realpath(path: &str) -> Option<String> {
    fs::canonicalize(path)
        .ok()
        .map(|real| real.to_string_lossy().into_owned())
}

/// `mise ls --json`: installed versions per tool (an object), else nothing.
fn mise_installed(runner: &dyn Runner, mise: &str, env: &HashMap<String, String>) -> Map {
    let result = runner.run(
        &[mise.to_string(), "ls".into(), "--json".into()],
        &RunOptions {
            env: env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            timeout_ms: Some(60_000),
            ..RunOptions::default()
        },
    );
    if result.code != 0 {
        return Map::new();
    }
    match ultron_json::parse(&result.stdout) {
        Ok(Value::Object(parsed)) => parsed,
        _ => Map::new(),
    }
}

/// Compare like `localeCompare(b, undefined, { numeric: true, sensitivity: "base" })` does on version strings.
fn compare_numeric(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn runs(text: &str) -> Vec<(bool, String)> {
        let mut out: Vec<(bool, String)> = Vec::new();
        for c in text.chars() {
            let digit = c.is_ascii_digit();
            match out.last_mut() {
                Some((kind, run)) if *kind == digit => run.push(c),
                _ => out.push((digit, c.to_string())),
            }
        }
        out
    }
    let (left, right) = (runs(a), runs(b));
    for (x, y) in left.iter().zip(&right) {
        let order = match (x.0, y.0) {
            (true, true) => {
                let (p, q) = (x.1.trim_start_matches('0'), y.1.trim_start_matches('0'));
                p.len().cmp(&q.len()).then_with(|| p.cmp(q))
            }
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => x.1.to_lowercase().cmp(&y.1.to_lowercase()),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    left.len().cmp(&right.len())
}

/// The installed version satisfying `request` (a version or prefix such as "3.12" or "20"), the newest.
fn pick(entries: Option<&Value>, request: &str) -> Option<(String, String)> {
    let stripped = request
        .trim_start_matches(|c: char| matches!(c, '~' | '^' | '>' | '=' | '<' | 'v') || jsrt::string::is_space(c));
    let wanted = stripped
        .split(|c: char| c == ',' || c == '<' || jsrt::string::is_space(c))
        .next()
        .unwrap_or(stripped);
    let mut candidates: Vec<(String, String)> = entries.and_then(Value::as_array).map_or_else(Default::default, |items| {
        items
            .iter()
            .filter(|entry| entry.get("installed") != Some(&Value::Bool(false)))
            .filter_map(|entry| {
                let version = entry.get("version")?.as_str()?;
                let path = entry.get("install_path").and_then(Value::as_str);
                let matches = version == wanted || version.starts_with(&format!("{wanted}."));
                (matches && path.is_some_and(exists))
                    .then(|| (version.to_string(), path.unwrap_or_default().to_string()))
            })
            .collect()
    });
    candidates.sort_by(|a, b| compare_numeric(&b.0, &a.0));
    candidates.into_iter().next()
}

/// The install prefix of a binary on PATH: a system one (`/usr`, `/bin`, ...), or a managed one (`<prefix>/bin`
/// with a `lib` beside it).
fn system_or_managed(binary: &str, env: &HashMap<String, String>) -> Option<(String, &'static str)> {
    let system = Regex::new(r"^/(usr|bin|sbin|lib)(/|$)").expect("static pattern");
    let path = env.get("PATH").map_or("", String::as_str);
    for dir in path.split(':') {
        let candidate = jsrt::path::join(&[dir, binary]);
        if !exists(&candidate) {
            continue;
        }
        let Some(real) = realpath(&candidate) else {
            continue;
        };
        let prefix = dirname(&dirname(&real));
        if system.is_match(&real) {
            return Some((prefix, "system"));
        }
        if basename(&dirname(&real)) == "bin" && exists(&jsrt::path::join(&[&prefix, "lib"])) {
            return Some((prefix, "mise"));
        }
    }
    None
}

/// Resolve (and, when missing, install with mise) the toolchain the repository asks for: the entries and the
/// failures. An entry's `path` is the exact install directory the sandbox binds.
pub fn resolve_toolchain(
    options: &PrepareOptions,
    requests: &ToolchainRequests,
    needs_python: bool,
    needs_node: bool,
) -> (Vec<ToolchainEntry>, Vec<String>) {
    let env = &options.env;
    let mut entries = Vec::new();
    let mut failures = Vec::new();
    let mise = find_mise(env, &options.home, options.mise.as_ref());
    let mut installed = match &mise {
        Some(mise) => mise_installed(options.runner, mise, env),
        None => Map::new(),
    };
    for (tool, needed, request) in [
        ("python", needs_python, &requests.python),
        ("node", needs_node, &requests.node),
    ] {
        if !needed {
            continue;
        }
        let request = request.as_deref().filter(|request| !request.is_empty());
        if let (Some(mise), Some(request)) = (&mise, request) {
            let mut chosen = pick(installed.get(tool), request);
            let mut was_installed = false;
            if chosen.is_none() {
                (options.log)(&format!("prepare: mise install {tool}@{request}"));
                let result = options.runner.run(
                    &[mise.clone(), "install".into(), format!("{tool}@{request}")],
                    &RunOptions {
                        env: env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                        timeout_ms: Some(options.timeout_ms.unwrap_or(600_000)),
                        ..RunOptions::default()
                    },
                );
                if result.code != 0 {
                    failures.push(format!(
                        "mise install {tool}@{request} failed: {}",
                        failure_output(&result)
                    ));
                } else {
                    was_installed = true;
                    installed = mise_installed(options.runner, mise, env);
                    chosen = pick(installed.get(tool), request);
                }
            }
            if let Some((version, path)) = chosen {
                entries.push(ToolchainEntry {
                    tool: tool.into(),
                    version,
                    path: realpath(&path).unwrap_or(path),
                    source: "mise".into(),
                    installed: was_installed.then_some(true),
                });
                continue;
            }
        }
        match system_or_managed(if tool == "python" { "python3" } else { "node" }, env) {
            Some((path, source)) => entries.push(ToolchainEntry {
                tool: tool.into(),
                version: request.unwrap_or_default().to_string(),
                path,
                source: source.into(),
                installed: None,
            }),
            None => failures.push(format!(
                "no {tool} found on PATH{}",
                request.map_or(String::new(), |request| format!(" for the requested {request}"))
            )),
        }
    }
    (entries, failures)
}

fn binary_of(entry: Option<&ToolchainEntry>, name: &str) -> Option<String> {
    let path = jsrt::path::join(&[&entry?.path, "bin", name]);
    exists(&path).then_some(path)
}

fn io_error(what: &str, path: &str, error: std::io::Error) -> String {
    format!("{what} {path}: {error}")
}

/// The cached record of `dir` when it says it succeeded.
fn ok_record(record_path: &str) -> Option<Map> {
    any_record(record_path).filter(|record| jsrt::value::truthy(record.get("ok")))
}

struct EnvRunner<'a> {
    options: &'a PrepareOptions<'a>,
    run_env: BTreeMap<String, String>,
    timeout_ms: u64,
}

impl<'a> EnvRunner<'a> {
    fn new(options: &'a PrepareOptions<'a>, toolchain: &[ToolchainEntry], local_bin: &str, env_path: &str) -> Self {
        let mut path_parts: Vec<String> = toolchain
            .iter()
            .map(|entry| jsrt::path::join(&[&entry.path, "bin"]))
            .collect();
        path_parts.push(local_bin.to_string());
        path_parts.push(env_path.to_string());
        let run_env: BTreeMap<String, String> = [
            ("PATH", path_parts.join(":")),
            ("UV_NO_PROGRESS", "1".into()),
            ("npm_config_update_notifier", "false".into()),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
        EnvRunner {
            options,
            run_env,
            timeout_ms: options.timeout_ms.unwrap_or(900_000),
        }
    }

    fn run(&self, argv: Vec<String>, cwd: &str, extra: &[(&str, &str)]) -> crate::runner::RunResult {
        let mut env = self.run_env.clone();
        for (key, value) in extra {
            env.insert(key.to_string(), value.to_string());
        }
        self.options.runner.run(
            &argv,
            &RunOptions {
                cwd: Some(cwd.to_string()),
                env,
                input: None,
                timeout_ms: Some(self.timeout_ms),
            },
        )
    }
}

fn cached_prepared(
    mut record: Map,
    lock: fs::File,
    dir: &str,
    hash: &str,
    started: i64,
    options: &PrepareOptions,
) -> Prepared {
    record.insert("dir".into(), Value::String(dir.to_string()));
    record.insert("hash".into(), Value::String(hash.to_string()));
    record.insert("cached".into(), Value::Bool(true));
    record.insert("ms".into(), ((options.now)() - started).to_json());
    let mut prepared = Prepared::from_record(Value::Object(record));
    prepared.lease = EnvLease {
        _held: Some(std::sync::Arc::new(lock)),
    };
    prepared
}

fn record_with_prepared(record_path: &str) -> Option<Map> {
    any_record(record_path).filter(|record| {
        record
            .get("prepared")
            .and_then(Value::as_array)
            .is_some_and(|p| !p.is_empty())
    })
}

fn try_shared_cache(record_path: &str, force: bool) -> Option<Map> {
    if force || !exists(record_path) {
        return None;
    }
    ok_record(record_path)
}

fn try_exclusive_cache(record_path: &str, seen: Option<Vec<u8>>, force: bool) -> Option<Map> {
    if force || fs::read(record_path).ok() == seen {
        return None;
    }
    record_with_prepared(record_path)
}

fn try_cached_or_lock_exclusive(
    lock: fs::File,
    record_path: &str,
    dir: &str,
    hash: &str,
    started: i64,
    options: &PrepareOptions,
) -> Result<Result<Prepared, fs::File>, String> {
    let lock_err = |error| io_error("cannot lock", dir, error);
    lock.lock_shared().map_err(lock_err)?;
    if let Some(record) = try_shared_cache(record_path, options.force) {
        return Ok(Ok(cached_prepared(record, lock, dir, hash, started, options)));
    }
    let seen = fs::read(record_path).ok();
    lock.unlock().map_err(lock_err)?;
    lock.lock().map_err(lock_err)?;
    if let Some(record) = try_exclusive_cache(record_path, seen, options.force) {
        lock.lock_shared().map_err(lock_err)?;
        return Ok(Ok(cached_prepared(record, lock, dir, hash, started, options)));
    }
    Ok(Err(lock))
}

fn reset_env_dir(dir: &str) -> Result<(), String> {
    match fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error("cannot remove", dir, error)),
    }
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(dir)
        .map_err(|error| io_error("cannot create", dir, error))
}

fn is_poetry_project(project: &str) -> bool {
    fs::read_to_string(Path::new(project).join("pyproject.toml")).is_ok_and(|text| {
        Regex::new(r"(?m)^\[tool\.poetry\]")
            .expect("static pattern")
            .is_match(&text)
    })
}

struct PythonEnv<'a> {
    runner: &'a EnvRunner<'a>,
    uv: &'a str,
    venv: &'a str,
    interpreter: &'a str,
    repo_dir: &'a str,
}

impl<'a> PythonEnv<'a> {
    fn pip(&self, args: &[&str]) -> crate::runner::RunResult {
        let mut argv = vec![
            self.uv.to_string(),
            "pip".into(),
            "install".into(),
            "--python".into(),
            self.interpreter.to_string(),
        ];
        argv.extend(args.iter().map(std::string::ToString::to_string));
        self.runner.run(argv, self.repo_dir, &[])
    }

    fn install_poetry(&self, project: &str) -> crate::runner::RunResult {
        self.runner.run(
            vec![
                self.uv.to_string(),
                "tool".into(),
                "run".into(),
                "--python".into(),
                self.interpreter.to_string(),
                "--from".into(),
                "poetry".into(),
                "poetry".into(),
                "--directory".into(),
                project.into(),
                "install".into(),
                "--no-root".into(),
                "--all-extras".into(),
                "--no-interaction".into(),
            ],
            self.repo_dir,
            &[("VIRTUAL_ENV", self.venv), ("POETRY_VIRTUALENVS_CREATE", "false")],
        )
    }

    fn deps_only(&self, project: &str) -> Option<Result<(), String>> {
        let manifest = jsrt::path::join(&[project, "pyproject.toml"]);
        let text = fs::read_to_string(&manifest).ok()?;
        if !Regex::new(r"(?m)^\s*dependencies\s*=")
            .expect("static pattern")
            .is_match(&text)
        {
            return None;
        }
        let result = self.pip(&["-r", &manifest, "--all-extras"]);
        Some(if result.code == 0 {
            Ok(())
        } else {
            Err(failure_output(&result))
        })
    }

    fn install_editable(
        &self,
        project: &str,
        display: &str,
        manifest_display: &str,
        prepared: &mut Vec<String>,
        failures: &mut Vec<String>,
    ) -> bool {
        for suffix in ["[dev,test]", "[dev]", "[test]", ""] {
            let result = self.pip(&["-e", &format!("{project}{suffix}")]);
            if result.code == 0 {
                prepared.push(format!("python: uv pip install -e {display}{suffix}"));
                return true;
            }
            if suffix.is_empty() {
                match self.deps_only(project) {
                    Some(Ok(())) => {
                        prepared.push(format!("python: uv pip install -r {manifest_display} --all-extras"));
                        return true;
                    }
                    Some(Err(deps)) => failures.push(format!(
                        "uv pip install -e {display} failed: {}; uv pip install -r {manifest_display} failed: {deps}",
                        failure_output(&result)
                    )),
                    None => failures.push(format!(
                        "uv pip install -e {display} failed: {}",
                        failure_output(&result)
                    )),
                }
            }
        }
        false
    }

    fn install_root(&self, found: &[String], prepared: &mut Vec<String>, failures: &mut Vec<String>) -> bool {
        let has = |name: &str| found.iter().any(|item| item == name);
        if has("uv.lock") && has("pyproject.toml") {
            let synced = self.runner.run(
                vec![
                    self.uv.to_string(),
                    "sync".into(),
                    "--frozen".into(),
                    "--all-extras".into(),
                    "--project".into(),
                    self.repo_dir.into(),
                ],
                self.repo_dir,
                &[("UV_PROJECT_ENVIRONMENT", self.venv)],
            );
            if synced.code == 0 {
                prepared.push("python: uv sync --frozen --all-extras (uv.lock)".into());
                return true;
            }
            failures.push(format!("uv sync failed: {}", failure_output(&synced)));
            return false;
        }
        if is_poetry_project(self.repo_dir) {
            let result = self.install_poetry(self.repo_dir);
            if result.code == 0 {
                prepared.push("python: poetry install --no-root .".into());
                return true;
            }
            failures.push(format!("poetry install . failed: {}", failure_output(&result)));
            return false;
        }
        if has("pyproject.toml") || has("setup.py") {
            return self.install_editable(self.repo_dir, ".", "pyproject.toml", prepared, failures);
        }
        false
    }

    fn install_nested(&self, found: &[String], prepared: &mut Vec<String>, failures: &mut Vec<String>) -> bool {
        let manifest = Regex::new(r"(^|/)(pyproject\.toml|setup\.py)$").expect("static pattern");
        let mut ok = false;
        for name in found
            .iter()
            .filter(|name| name.contains('/') && manifest.is_match(name))
        {
            let sub = dirname(name);
            let project = jsrt::path::join(&[self.repo_dir, &sub]);
            if is_poetry_project(&project) {
                let result = self.install_poetry(&project);
                if result.code == 0 {
                    prepared.push(format!("python: poetry install --no-root {sub}"));
                    ok = true;
                } else {
                    failures.push(format!("poetry install {sub} failed: {}", failure_output(&result)));
                }
            } else if self.install_editable(&project, &sub, &format!("{sub}/pyproject.toml"), prepared, failures) {
                ok = true;
            }
        }
        ok
    }

    fn install_requirements(
        &self,
        found: &[String],
        prepared: &mut Vec<String>,
        failures: &mut Vec<String>,
    ) -> (bool, bool) {
        let listed = Regex::new(r"requirements.*\.txt$|requirements/").expect("static pattern");
        let requirements: Vec<&String> = found.iter().filter(|name| listed.is_match(name)).collect();
        let mut ok = false;
        for file in &requirements {
            let result = self.pip(&["-r", &jsrt::path::join(&[self.repo_dir, file])]);
            if result.code == 0 {
                prepared.push(format!("python: uv pip install -r {file}"));
                ok = true;
            } else {
                failures.push(format!("uv pip install -r {file} failed: {}", failure_output(&result)));
            }
        }
        (ok, !requirements.is_empty())
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper splitting prepare_environment phases"
)]
fn prepare_python_env(
    runner: &EnvRunner<'_>,
    uv: Option<&str>,
    python: Option<&ToolchainEntry>,
    requests: &ToolchainRequests,
    found: &[String],
    repo_dir: &str,
    dir: &str,
    prepared: &mut Vec<String>,
    failures: &mut Vec<String>,
) {
    let Some(uv) = uv else {
        failures
            .push("uv is not installed (https://docs.astral.sh/uv/): the Python environment was not prepared".into());
        return;
    };
    let venv = jsrt::path::join(&[dir, ".venv"]);
    let python_arg = binary_of(python, "python3")
        .or_else(|| binary_of(python, "python"))
        .or_else(|| requests.python.clone().filter(|p| !p.is_empty()));
    let mut argv = vec![uv.to_string(), "venv".into(), venv.clone()];
    if let Some(python_arg) = python_arg {
        argv.extend(["--python".into(), python_arg]);
    }
    let created = runner.run(argv, dir, &[]);
    if created.code != 0 {
        failures.push(format!("uv venv failed: {}", failure_output(&created)));
        return;
    }
    let interpreter = jsrt::path::join(&[&venv, "bin", "python"]);
    let py = PythonEnv {
        runner,
        uv,
        venv: &venv,
        interpreter: &interpreter,
        repo_dir,
    };
    let root_ok = py.install_root(found, prepared, failures);
    let nested_ok = py.install_nested(found, prepared, failures);
    let (req_ok, has_reqs) = py.install_requirements(found, prepared, failures);
    if !(root_ok || nested_ok || req_ok) && prepared.is_empty() && !has_reqs {
        prepared.push("python: .venv (no dependency list found)".into());
    }
}

fn node_install_argv(lock: &str) -> &'static [&'static str] {
    match lock {
        "pnpm-lock.yaml" => &["pnpm", "install", "--frozen-lockfile", "--ignore-scripts"],
        "yarn.lock" => &[
            "yarn",
            "install",
            "--frozen-lockfile",
            "--ignore-scripts",
            "--non-interactive",
        ],
        _ => &["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"],
    }
}

fn node_targets(found: &[String]) -> Vec<(&str, &'static str)> {
    let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for item in found {
        let (subdir, file) = item.rsplit_once('/').unwrap_or(("", item.as_str()));
        groups.entry(subdir).or_default().push(file);
    }
    groups
        .into_iter()
        .filter(|(subdir, files)| subdir.is_empty() || files.contains(&"package.json"))
        .filter_map(|(subdir, files)| {
            NODE_LOCKS
                .iter()
                .find(|name| files.contains(*name))
                .map(|&lock| (subdir, lock))
        })
        .collect()
}

struct NodeEnv<'a> {
    runner: &'a EnvRunner<'a>,
    repo_dir: &'a str,
    dir: &'a str,
}

impl NodeEnv<'_> {
    fn stage_files(&self, subdir: &str, lock: &str) -> Result<String, String> {
        let (src_dir, dst_dir) = if subdir.is_empty() {
            (self.repo_dir.to_string(), self.dir.to_string())
        } else {
            let dst = jsrt::path::join(&[self.dir, subdir]);
            fs::create_dir_all(&dst).map_err(|error| io_error("cannot create", &dst, error))?;
            (jsrt::path::join(&[self.repo_dir, subdir]), dst)
        };
        for name in ["package.json", lock, ".npmrc"] {
            let from = jsrt::path::join(&[&src_dir, name]);
            if exists(&from) {
                let to = jsrt::path::join(&[&dst_dir, name]);
                fs::copy(&from, &to).map_err(|error| io_error("cannot copy", &from, error))?;
            }
        }
        Ok(dst_dir)
    }

    fn install_package(
        &self,
        subdir: &str,
        lock: &str,
        prepared: &mut Vec<String>,
        failures: &mut Vec<String>,
    ) -> Result<(), String> {
        let dst_dir = self.stage_files(subdir, lock)?;
        let argv = node_install_argv(lock);
        let line = argv.join(" ");
        let result = self.runner.run(
            argv.iter().map(std::string::ToString::to_string).collect(),
            &dst_dir,
            &[],
        );
        if result.code == 0 {
            let label = if subdir.is_empty() {
                lock.to_string()
            } else {
                format!("{subdir}/{lock}")
            };
            prepared.push(format!("node: {line} ({label})"));
        } else {
            let scope = if subdir.is_empty() {
                String::new()
            } else {
                format!(" ({subdir})")
            };
            failures.push(format!("{line}{scope} failed: {}", failure_output(&result)));
        }
        Ok(())
    }
}

fn prepare_node_env(
    runner: &EnvRunner<'_>,
    found: &[String],
    repo_dir: &str,
    dir: &str,
    prepared: &mut Vec<String>,
    failures: &mut Vec<String>,
) -> Result<(), String> {
    let targets = node_targets(found);
    if targets.is_empty() {
        failures.push(
            "no Node lockfile (package-lock.json, pnpm-lock.yaml, yarn.lock): node_modules was not prepared".into(),
        );
        return Ok(());
    }
    let node = NodeEnv { runner, repo_dir, dir };
    for (subdir, lock) in targets {
        node.install_package(subdir, lock, prepared, failures)?;
    }
    Ok(())
}

fn find_uv_binary(env_path: &str, local_bin: String) -> Option<String> {
    env_path
        .split(':')
        .map(String::from)
        .chain(std::iter::once(local_bin))
        .map(|item| jsrt::path::join(&[&item, "uv"]))
        .find(|candidate| exists(candidate))
}

#[expect(clippy::too_many_arguments, reason = "internal environment record writer")]
fn finish_prepared_env(
    lock: fs::File,
    record_path: &str,
    dir: &str,
    hash: &str,
    repo_dir: &str,
    started: i64,
    options: &PrepareOptions,
    toolchain: Vec<ToolchainEntry>,
    prepared: Vec<String>,
    failures: Vec<String>,
) -> Result<Prepared, String> {
    let ok = !prepared.is_empty() && failures.is_empty();
    let now = (options.now)();
    let mut record_map = Map::new();
    record_map.insert("dir".into(), Value::String(dir.to_string()));
    record_map.insert("hash".into(), Value::String(hash.to_string()));
    record_map.insert("prepared".into(), prepared.to_json());
    record_map.insert("cached".into(), Value::Bool(false));
    record_map.insert("toolchain".into(), toolchain.to_json());
    record_map.insert("failures".into(), failures.to_json());
    record_map.insert("ms".into(), (now - started).to_json());
    record_map.insert("ok".into(), Value::Bool(ok));
    record_map.insert("at".into(), Value::String(jsrt::date::iso_string(now)));
    record_map.insert("repo".into(), Value::String(repo_dir.to_string()));
    let record = Value::Object(record_map);
    write_record(record_path, &to_json_1(&record))?;
    lock.lock_shared()
        .map_err(|error| io_error("cannot lock", dir, error))?;
    let mut result = Prepared::from_record(record);
    result.lease = EnvLease {
        _held: Some(std::sync::Arc::new(lock)),
    };
    Ok(result)
}

/// Prepare the environment of `repo_dir`: toolchains, then the Python virtualenv and/or the Node modules, into
/// `<cache_dir>/envs/<hash>/`. Cached when that hash's `toolchain.json` says it succeeded.
pub fn prepare_environment(repo_dir: &str, options: &PrepareOptions) -> Result<Prepared, String> {
    let started = (options.now)();
    let repo = Path::new(repo_dir);
    let found = detect_ecosystems(repo);
    let (needs_python, needs_node) = (!found.python.is_empty(), !found.node.is_empty());
    let hash = environment_hash(repo, options.python.as_deref());
    let dir = jsrt::path::join(&[&options.cache_dir, "envs", &hash]);
    let record_path = jsrt::path::join(&[&dir, "toolchain.json"]);
    let lock = open_env_lock(&options.cache_dir, &hash)?;
    let lock = match try_cached_or_lock_exclusive(lock, &record_path, &dir, &hash, started, options)? {
        Ok(prepared) => return Ok(prepared),
        Err(lock) => lock,
    };
    reset_env_dir(&dir)?;
    let mut prepared: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut requests = crate::prepare::toolchain_requests(repo);
    if let Some(python) = options.python.as_ref().filter(|python| !python.is_empty()) {
        requests.python = Some(python.clone());
    }
    let (toolchain, toolchain_failures) = resolve_toolchain(options, &requests, needs_python, needs_node);
    failures.extend(toolchain_failures);
    let python = toolchain.iter().find(|entry| entry.tool == "python");
    let local_bin = jsrt::path::join(&[&options.home, ".local", "bin"]);
    let env_path = options.env.get("PATH").cloned().unwrap_or_default();
    let runner = EnvRunner::new(options, &toolchain, &local_bin, &env_path);
    let uv = find_uv_binary(&env_path, local_bin);

    if needs_python {
        prepare_python_env(
            &runner,
            uv.as_deref(),
            python,
            &requests,
            &found.python,
            repo_dir,
            &dir,
            &mut prepared,
            &mut failures,
        );
    }
    if needs_node {
        prepare_node_env(&runner, &found.node, repo_dir, &dir, &mut prepared, &mut failures)?;
    }
    finish_prepared_env(
        lock,
        &record_path,
        &dir,
        &hash,
        repo_dir,
        started,
        options,
        toolchain,
        prepared,
        failures,
    )
}

/// `<cache>/envs/<hash>.lock`, beside the environment so removing that leaves the lock alone.
fn open_env_lock(cache_dir: &str, hash: &str) -> Result<fs::File, String> {
    let envs = jsrt::path::join(&[cache_dir, "envs"]);
    fs::create_dir_all(&envs).map_err(|error| io_error("cannot create", &envs, error))?;
    let path = jsrt::path::join(&[&envs, &format!("{hash}.lock")]);
    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)
        .map_err(|error| io_error("cannot open", &path, error))
}

/// The record in `record_path`, whatever it says.
fn any_record(record_path: &str) -> Option<Map> {
    match ultron_json::parse(&fs::read_to_string(record_path).ok()?) {
        Ok(Value::Object(record)) => Some(record),
        _ => None,
    }
}

/// Written whole or not at all: a torn record would read as a failed build.
fn write_record(path: &str, text: &str) -> Result<(), String> {
    config::paths::write_atomic(Path::new(path), text.as_bytes(), 0o644)
        .map_err(|error| io_error("cannot write", path, error))
}

/// The prepared environment of `repo_dir` already in the cache, if any (no build): the record as written, with
/// `cached` true.
pub fn cached_environment(repo_dir: &str, cache_dir: &str, python: Option<&str>) -> Option<Prepared> {
    let hash = environment_hash(Path::new(repo_dir), python);
    let record_path = jsrt::path::join(&[cache_dir, "envs", &hash, "toolchain.json"]);
    let mut record = ok_record(&record_path)?;
    record.insert("cached".into(), Value::Bool(true));
    Some(Prepared::from_record(Value::Object(record)))
}

/// The daemon's test-environment builder: `prepareEnvironment` over the injected runner, with the cache, the mise
/// setting, the environment and the home the service runs with.
pub struct RunnerPreparer {
    pub runner: std::sync::Arc<dyn Runner>,
    pub cache_dir: String,
    pub mise: Option<Mise>,
    pub env: HashMap<String, String>,
    pub home: String,
    pub now: std::sync::Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl RunnerPreparer {
    pub fn prepare(&self, work_dir: &str, log: &dyn Fn(&str)) -> Result<PreparedEnvironment, String> {
        let now = || (self.now)();
        let options = PrepareOptions {
            runner: &*self.runner,
            cache_dir: self.cache_dir.clone(),
            python: None,
            mise: self.mise.clone(),
            env: self.env.clone(),
            home: self.home.clone(),
            log,
            timeout_ms: None,
            force: false,
            now: &now,
        };
        prepare_environment(work_dir, &options).map(|prepared| prepared.summary())
    }
}

//! Replays `crates/config/fixtures/config.json` against the Rust implementation
//! and requires identical API results and file bytes.

use std::fs;
use std::path::{Path, PathBuf};

use config::auth::{AuthStorage, read_stored_credential, resolve_config_value, validate_auth_file};
use config::models_store::ModelsStore;
use config::paths::{AgentPaths, ENV_AGENT_DIR, agent_dir};
use config::settings::{Scope, Settings, SettingsManager};
use config::trust::{self, ProjectTrustStore, TrustUpdate};
use ultron_json::{JsonMap, JsonValue};

use crate::common::TempDir;

const AUTOREVIEW_KEY: &str = "autoreview";
const LOKI_KEY: &str = "loki";

fn fixture() -> JsonValue {
    let text = include_str!("../fixtures/config.json");
    ultron_json::parse(text).expect("fixture parses")
}

struct Root {
    _dir: TempDir,
    path: PathBuf,
}

fn root() -> Root {
    let dir = TempDir::new("fixture");
    let path = fs::canonicalize(dir.path()).expect("canonical tempdir");
    Root { _dir: dir, path }
}

impl Root {
    fn rel(&self, value: JsonValue) -> JsonValue {
        let text = value
            .to_string()
            .replace(&*self.path.to_string_lossy(), "<root>");
        ultron_json::parse(&text).expect("still json")
    }

    fn read(&self, path: &Path) -> JsonValue {
        match fs::read_to_string(path) {
            Ok(text) => JsonValue::String(text.replace(&*self.path.to_string_lossy(), "<root>")),
            Err(_) => JsonValue::Null,
        }
    }
}

fn patch(step: &JsonValue) -> Vec<(String, Option<JsonValue>)> {
    step.get("patch")
        .and_then(JsonValue::as_array)
        .expect("patch")
        .iter()
        .map(|entry| {
            let key = entry.get_index(0).and_then(JsonValue::as_str).expect("key");
            (key.to_string(), entry.get_index(1).cloned())
        })
        .collect()
}

fn borrowed(items: &[(String, Option<JsonValue>)]) -> Vec<(&str, Option<JsonValue>)> {
    items.iter().map(|(key, val)| (key.as_str(), val.clone())).collect()
}

fn opt(value: Option<impl Into<JsonValue>>) -> JsonValue {
    value.map_or(JsonValue::Null, Into::into)
}

fn saved_strings(obj: &JsonMap, key: &str) -> Option<JsonValue> {
    let items: Vec<JsonValue> = obj
        .get(key)?
        .as_array()?
        .iter()
        .filter_map(JsonValue::as_str)
        .filter(|val| !jsrt::string::trim(val).is_empty())
        .map(|val| jsrt::string::trim(val).into())
        .collect();
    (!items.is_empty()).then_some(JsonValue::Array(items))
}

fn saved_count(obj: &JsonMap, key: &str) -> Option<JsonValue> {
    let num = obj.get(key)?.as_f64()?;
    (num.is_finite() && num > 0.0).then(|| jsrt::json::number(num.floor()))
}

fn saved_flag(obj: &JsonMap, key: &str) -> Option<JsonValue> {
    obj.get(key).filter(|val| val.is_boolean()).cloned()
}

fn saved_one_of(obj: &JsonMap, key: &str, options: &[&str]) -> Option<JsonValue> {
    obj.get(key)?
        .as_str()
        .filter(|val| options.contains(val))
        .map(JsonValue::from)
}

fn saved_zero(obj: &JsonMap, key: &str) -> Option<JsonValue> {
    (obj.get(key).and_then(JsonValue::as_f64) == Some(0.0)).then(|| JsonValue::from(0))
}

fn put_opt(out: &mut JsonMap, key: &str, value: Option<JsonValue>) {
    if let Some(val) = value {
        out.insert(key.into(), val);
    }
}

fn saved_model_concurrency(obj: &JsonMap) -> Option<JsonValue> {
    let JsonValue::Object(limits) = obj.get("modelConcurrency")? else {
        return None;
    };
    let mut parsed = JsonMap::new();
    for (name, limit) in limits {
        if let Some(num) = limit
            .as_f64()
            .filter(|val| val.is_finite() && *val > 0.0 && name.contains('/'))
        {
            parsed.insert(name.clone(), jsrt::json::number(num.floor()));
        }
    }
    (!parsed.is_empty()).then_some(JsonValue::Object(parsed))
}

fn saved_test_env(obj: &JsonMap) -> Option<JsonValue> {
    let JsonValue::Object(env) = obj.get("testEnv")? else {
        return None;
    };
    let mut parsed = JsonMap::new();
    for (repo, dir) in env {
        if let Some(dir) = dir.as_str().map(jsrt::string::trim).filter(|val| !val.is_empty()) {
            parsed.insert(repo.to_lowercase(), dir.into());
        }
    }
    (!parsed.is_empty()).then_some(JsonValue::Object(parsed))
}

fn autoreview_engine_fields(cfg: &JsonMap, out: &mut JsonMap) {
    let modes = ["fast", "deep", "both", "compiled", "hybrid", "auto", "minimal"];
    for key in ["enabled", "systemPrefix", "overlap"] {
        put_opt(out, key, saved_flag(cfg, key));
    }
    put_opt(out, "accounts", saved_strings(cfg, "accounts"));

    for key in [
        "pollSeconds",
        "concurrency",
        "budget",
        "frameConcurrency",
        "frameTimeoutSeconds",
        "verifyCandidates",
        "verifyBatch",
        "planCells",
        "deepRounds",
    ] {
        put_opt(out, key, saved_count(cfg, key));
    }

    for key in ["model", "verifyModel", "deepModel", "planModel", "askModel"] {
        let model = config::settings::model_ref(cfg.get(key)).map(JsonValue::from);
        put_opt(out, key, model);
    }

    for key in [
        "thinking",
        "verifyThinking",
        "deepThinking",
        "planThinking",
        "askThinking",
    ] {
        put_opt(out, key, saved_one_of(cfg, key, &model_scope::THINKING_LEVELS));
    }

    put_opt(out, "deadlineSeconds", saved_zero(cfg, "deadlineSeconds"));
    put_opt(out, "deadlineSeconds", saved_count(cfg, "deadlineSeconds"));
    put_opt(out, "mode", saved_one_of(cfg, "mode", &modes));
    put_opt(out, "modelConcurrency", saved_model_concurrency(cfg));
    put_opt(out, "planStyle", saved_one_of(cfg, "planStyle", &["cell", "frame"]));
    put_opt(
        out,
        "referenceView",
        saved_one_of(cfg, "referenceView", &["investigators", "all", "none"]),
    );
}

fn autoreview_policy_fields(cfg: &JsonMap, out: &mut JsonMap) {
    put_opt(
        out,
        "blockAt",
        saved_one_of(cfg, "blockAt", &["critical", "high", "medium", "low", "nit"]),
    );
    put_opt(out, "maxComments", saved_zero(cfg, "maxComments"));
    put_opt(out, "maxComments", saved_count(cfg, "maxComments"));
    put_opt(out, "maxPrLines", saved_zero(cfg, "maxPrLines"));
    put_opt(out, "maxPrLines", saved_count(cfg, "maxPrLines"));

    for key in [
        "neverRequestChanges",
        "runTests",
        "prepareEnvs",
        "dryRun",
        "ack",
        "signature",
        "learn",
        "skipBots",
    ] {
        put_opt(out, key, saved_flag(cfg, key));
    }
    for key in ["quietMinutes", "testRuns", "testTimeoutSeconds"] {
        put_opt(out, key, saved_count(cfg, key));
    }
    for key in ["testOwners", "checkoutRoots", "guides", "ackLines"] {
        put_opt(out, key, saved_strings(cfg, key));
    }

    put_opt(out, "testEnv", saved_test_env(cfg));
    put_opt(
        out,
        "testImage",
        cfg.get("testImage")
            .and_then(JsonValue::as_str)
            .map(jsrt::string::trim)
            .filter(|val| !val.is_empty())
            .map(JsonValue::from),
    );

    let mise = match cfg.get("mise") {
        Some(JsonValue::Bool(flag)) => Some(JsonValue::Bool(*flag)),
        Some(JsonValue::String(val)) if !jsrt::string::trim(val).is_empty() => {
            Some(jsrt::string::trim(val).into())
        }
        _ => None,
    };
    put_opt(out, "mise", mise);

    let ack_art = match cfg.get("ackArt") {
        Some(JsonValue::Bool(false)) => Some(JsonValue::Bool(false)),
        Some(JsonValue::String(val)) if !jsrt::string::trim(val).is_empty() => {
            Some(val.as_str().into())
        }
        _ => None,
    };
    put_opt(out, "ackArt", ack_art);
}

fn autoreview_saved(global: &Settings) -> JsonMap {
    let mut out = JsonMap::new();
    let Some(JsonValue::Object(cfg)) = global.get(AUTOREVIEW_KEY) else {
        return out;
    };
    autoreview_engine_fields(cfg, &mut out);
    autoreview_policy_fields(cfg, &mut out);
    out
}

fn loki_saved(global: &Settings) -> JsonMap {
    let mut out = JsonMap::new();
    let Some(JsonValue::Object(cfg)) = global.get(LOKI_KEY) else {
        return out;
    };
    put_opt(&mut out, "mode", saved_one_of(cfg, "mode", &["off", "advise", "enforce"]));
    put_opt(&mut out, "autoInit", saved_flag(cfg, "autoInit"));
    put_opt(&mut out, "autoCommit", saved_flag(cfg, "autoCommit"));
    put_opt(&mut out, "ignoreRepos", saved_strings(cfg, "ignoreRepos"));
    out
}

fn loki_patched(global: &Settings, updates: &[(&str, Option<JsonValue>)]) -> JsonValue {
    let mut current = loki_saved(global);
    for (key, value) in updates {
        match value {
            Some(val) => current.insert((*key).to_string(), val.clone()),
            None => current.remove(key),
        };
    }
    JsonValue::Object(current)
}

fn view(mgr: &mut SettingsManager, home: &Path, cwd: &Path) -> JsonValue {
    let errors: Vec<JsonValue> = mgr
        .drain_errors()
        .into_iter()
        .map(|err| {
            let mut item = JsonMap::new();
            item.insert("scope".into(), JsonValue::from(err.scope.name()));
            item.insert("path".into(), JsonValue::from(err.path.to_string_lossy().into_owned()));
            JsonValue::Object(item)
        })
        .collect();

    let mut out = JsonMap::new();
    out.insert("settings".into(), JsonValue::Object(mgr.settings().clone()));
    out.insert("global".into(), JsonValue::Object(mgr.global_settings().clone()));
    out.insert("project".into(), JsonValue::Object(mgr.project_settings().clone()));
    out.insert("trusted".into(), JsonValue::Bool(mgr.is_project_trusted()));

    out.insert("theme".into(), opt(mgr.theme()));
    out.insert("themeSetting".into(), opt(mgr.theme_setting()));
    out.insert("steeringMode".into(), mgr.steering_mode());
    out.insert("followUpMode".into(), mgr.follow_up_mode());
    out.insert("transport".into(), mgr.transport());
    out.insert("compactionEnabled".into(), mgr.compaction_enabled());

    out.insert("retry".into(), mgr.retry_settings());
    out.insert("branchSummary".into(), mgr.branch_summary_settings());
    let session_dir = mgr.session_dir(home).map(|path| path.to_string_lossy().into_owned());
    out.insert("sessionDir".into(), opt(session_dir));
    out.insert("defaultProjectTrust".into(), JsonValue::from(mgr.default_project_trust()));

    out.insert("autoreview".into(), JsonValue::Object(autoreview_saved(mgr.global_settings())));
    out.insert("loki".into(), JsonValue::Object(loki_saved(mgr.global_settings())));
    out.insert("defaultProvider".into(), opt(mgr.default_provider()));
    out.insert("defaultModel".into(), opt(mgr.default_model()));
    out.insert("errors".into(), JsonValue::Array(errors));
    out.insert("projectDirExists".into(), JsonValue::Bool(cwd.join(".pi").exists()));
    JsonValue::Object(out)
}

fn error_json(message: String) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("error".into(), JsonValue::from(message));
    JsonValue::Object(map)
}

fn error_flag() -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("error".into(), JsonValue::Bool(true));
    JsonValue::Object(map)
}

fn run_step(mgr: &mut SettingsManager, step: &JsonValue, home: &Path, cwd: &Path) -> JsonValue {
    let str_arg = |key: &str| step.get(key).and_then(JsonValue::as_str).expect("string").to_string();
    let value = || step.get("value").cloned();
    match step.get("op").and_then(JsonValue::as_str).expect("op") {
        "view" => return view(mgr, home, cwd),
        "reload" => mgr.reload(),
        "setAutoreviewSettings" => {
            mgr.patch_global_object(AUTOREVIEW_KEY, &borrowed(&patch(step)));
        }
        "setLokiSettings" => {
            let loki = loki_patched(mgr.global_settings(), &borrowed(&patch(step)));
            mgr.set_global(LOKI_KEY, Some(loki));
        }
        "setDefaultModelAndProvider" => {
            mgr.set_global("defaultProvider", Some(str_arg("provider").into()));
            mgr.set_global("defaultModel", Some(str_arg("model").into()));
        }
        "setModelThinkingLevel" => {
            mgr.set_model_thinking_level(&str_arg("provider"), &str_arg("model"), &str_arg("value"));
        }
        "removeModelThinkingLevel" => {
            mgr.remove_model_thinking_level(&str_arg("provider"), &str_arg("model"));
        }
        "setProjectTrusted" => {
            mgr.set_project_trusted(step.get("value").and_then(JsonValue::as_bool).expect("bool"));
        }
        "setProjectPackages" => {
            if let Err(err) = mgr.set_project("packages", value()) {
                return error_json(err);
            }
        }
        "setCompactionEnabled" => mgr.set_global_nested("compaction", "enabled", value()),
        "setRetryEnabled" => mgr.set_global_nested("retry", "enabled", value()),
        op => {
            let field = match op {
                "setTheme" => "theme",
                "setSteeringMode" => "steeringMode",
                "setDefaultThinkingLevel" => "defaultThinkingLevel",
                "setExtensionPaths" => "extensions",
                "setDefaultProjectTrust" => "defaultProjectTrust",
                other => panic!("unmapped settings op {other}"),
            };
            mgr.set_global(field, value());
        }
    }
    JsonValue::Null
}

struct ScenarioCtx<'a> {
    agent: &'a Path,
    cwd: &'a Path,
    home: &'a Path,
    global: &'a Path,
    project: &'a Path,
}

fn dispatch_scenario_step(
    ctx: &ScenarioCtx<'_>,
    managers: &mut Vec<(String, SettingsManager)>,
    step: &JsonValue,
) -> JsonValue {
    let name = step
        .get("name")
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_string();
    let op = step.get("op").and_then(JsonValue::as_str).expect("op");

    if op == "write" {
        let is_global = step.get("file").and_then(JsonValue::as_str) == Some("global");
        let path = if is_global { ctx.global } else { ctx.project };
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let text = step.get("text").and_then(JsonValue::as_str).expect("text");
        fs::write(path, text).expect("write");
        return JsonValue::Null;
    }

    if op == "create" {
        let trusted = step.get("trusted").and_then(JsonValue::as_bool).unwrap_or(true);
        managers.push((name, SettingsManager::create(ctx.cwd, ctx.agent, trusted)));
        return JsonValue::Null;
    }

    let (_, mgr) = managers
        .iter_mut()
        .find(|(mgr_name, _)| *mgr_name == name)
        .expect("mgr");
    run_step(mgr, step, ctx.home, ctx.cwd)
}

#[test]
fn settings_scenarios_match_ts() {
    let fx = fixture();
    let root = root();
    let home = root.path.join("fakehome");

    for (index, scenario) in fx.get("settings").unwrap().as_array().unwrap().iter().enumerate() {
        let base = root.path.join(format!("settings-{index}"));
        let (agent, cwd) = (base.join("agent"), base.join("project"));
        fs::create_dir_all(&agent).expect("agent dir");
        fs::create_dir_all(&cwd).expect("project dir");

        let global = agent.join("settings.json");
        let project = cwd.join(".pi").join("settings.json");
        let ctx = ScenarioCtx {
            agent: &agent,
            cwd: &cwd,
            home: &home,
            global: &global,
            project: &project,
        };
        let mut managers: Vec<(String, SettingsManager)> = Vec::new();
        let steps = scenario.get("steps").unwrap().as_array().unwrap();

        for (step_idx, step) in steps.iter().enumerate() {
            let result = dispatch_scenario_step(&ctx, &mut managers, step);
            let op = step.get("op").and_then(JsonValue::as_str).expect("op");
            let scenario_name = scenario.get("name").unwrap();
            let what = format!("{scenario_name} / step {step_idx} {op}");

            assert_eq!(root.rel(result), *step.get("result").unwrap(), "result of {what}");
            let files = step.get("files").unwrap();
            assert_eq!(root.read(&global), *files.get("global").unwrap(), "global after {what}");
            assert_eq!(root.read(&project), *files.get("project").unwrap(), "project after {what}");
        }
    }
}

#[test]
fn concurrent_writers_keep_every_key() {
    let fx = fixture();
    let race = fx.get("race").unwrap();
    let writes = race.get("writes").and_then(JsonValue::as_u64).expect("writes");
    let root = root();
    let (agent, cwd) = (root.path.join("agent"), root.path.join("project"));
    fs::create_dir_all(&agent).expect("agent");
    fs::create_dir_all(&cwd).expect("cwd");
    fs::write(agent.join("settings.json"), r#"{"autoreview":{"model":"p/m"}}"#).expect("seed");
    let workers: Vec<_> = ["a", "b"]
        .into_iter()
        .map(|tag| {
            let (agent, cwd) = (agent.clone(), cwd.clone());
            std::thread::spawn(move || {
                let mut mgr = SettingsManager::create(&cwd, &agent, true);
                for idx in 0..writes {
                    mgr.patch_global_object("autoreview", &[(&format!("{tag}{idx}"), Some(idx.into()))]);
                }
                mgr.drain_errors()
            })
        })
        .collect();
    for worker in workers {
        assert_eq!(worker.join().expect("worker"), vec![]);
    }
    let text = fs::read_to_string(agent.join("settings.json")).expect("settings");
    let final_settings = ultron_json::parse(&text).expect("json");
    let mut keys: Vec<JsonValue> = final_settings
        .get("autoreview")
        .and_then(JsonValue::as_object)
        .expect("autoreview")
        .keys()
        .map(|key| JsonValue::from(key.as_str()))
        .collect();
    keys.sort_by(|lhs, rhs| lhs.as_str().cmp(&rhs.as_str()));
    assert_eq!(JsonValue::Array(keys), *race.get("keys").unwrap());
    assert_eq!(
        agent.join("settings.json.lock").exists(),
        race.get("lockLeft").and_then(JsonValue::as_bool).expect("bool")
    );
}

#[test]
fn settings_load_errors_carry_path() {
    let root = root();
    let (agent, cwd) = (root.path.join("agent"), root.path.join("project"));
    fs::create_dir_all(cwd.join(".pi")).expect("dirs");
    fs::create_dir_all(&agent).expect("dirs");
    fs::write(cwd.join(".pi/settings.json"), "[1]").expect("write");
    let mut mgr = SettingsManager::create(&cwd, &agent, true);
    let errors = mgr.drain_errors();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].scope, Scope::Project);
    assert_eq!(errors[0].path, cwd.join(".pi/settings.json"));
    assert!(mgr.drain_errors().is_empty());
    assert!(mgr.set_project("theme", Some("x".into())).is_ok());
    assert_eq!(
        fs::read_to_string(cwd.join(".pi/settings.json")).expect("unchanged"),
        "[1]"
    );
}

fn provider_row(id: &str, kind: JsonValue) -> JsonValue {
    let mut row = JsonMap::new();
    row.insert("providerId".into(), JsonValue::from(id));
    row.insert("type".into(), kind);
    JsonValue::Object(row)
}

#[test]
fn auth_operations_match_ts() {
    let fx = fixture();
    let auth = fx.get("auth").unwrap();
    let root = root();
    let path = root.path.join("auth").join("nested").join("auth.json");
    let mut storage = AuthStorage::create(&path);

    for (idx, step) in auth.get("steps").unwrap().as_array().unwrap().iter().enumerate() {
        let provider = step.get("provider").and_then(JsonValue::as_str).unwrap_or_default();
        let op = step.get("op").and_then(JsonValue::as_str).expect("op");
        let result = match op {
            "write" => {
                fs::write(&path, step.get("text").and_then(JsonValue::as_str).expect("text"))
                    .expect("write");
                Ok(JsonValue::Null)
            }
            "list" => storage.list().map(|entries| {
                JsonValue::Array(
                    entries
                        .into_iter()
                        .map(|(id, kind)| provider_row(&id, kind))
                        .collect(),
                )
            }),
            "read" => storage.read(provider).map(|cred| cred.unwrap_or(JsonValue::Null)),
            "modify" => storage
                .modify(provider, |_| step.get("value").cloned())
                .map(|cred| cred.unwrap_or(JsonValue::Null)),
            "delete" => storage.delete(provider).map(|()| JsonValue::Null),
            other => panic!("unmapped auth op {other}"),
        };
        let result = result.unwrap_or_else(|_| error_flag());
        let what = format!("auth step {idx} {op}");

        assert_eq!(root.rel(result), *step.get("result").unwrap(), "{what}");
        assert_eq!(root.read(&path), *step.get("file").unwrap(), "file after {what}");
        assert!(!path.with_extension("json.lock").exists(), "lock left after {what}");
    }

    use std::os::unix::fs::PermissionsExt;
    let mode = |target: &Path| {
        format!("{:o}", fs::metadata(target).expect("stat").permissions().mode() & 0o777)
    };
    assert_eq!(mode(&path), auth.get("mode").and_then(JsonValue::as_str).expect("mode"));
    assert_eq!(
        mode(path.parent().expect("dir")),
        auth.get("dirMode").and_then(JsonValue::as_str).expect("mode")
    );
}

#[test]
fn auth_file_validation_matches_ts() {
    let fx = fixture();
    let root = root();
    for case in fx.get("validation").unwrap().as_array().unwrap() {
        let text = case.get("text").and_then(JsonValue::as_str).expect("text");
        let result = match validate_auth_file(text) {
            Ok(data) => {
                let items: Vec<JsonValue> = data
                    .iter()
                    .map(|(id, cred)| {
                        let kind = cred.get("type").cloned().unwrap_or(JsonValue::Null);
                        provider_row(id, kind)
                    })
                    .collect();
                let mut map = JsonMap::new();
                map.insert("ok".into(), JsonValue::Array(items));
                JsonValue::Object(map)
            }
            Err(err) => error_json(err),
        };
        assert_eq!(result, *case.get("result").unwrap(), "validation of {text}");

        let path = root.path.join("file.json");
        fs::write(&path, text).expect("write");
        assert_eq!(
            read_stored_credential(&path, "a").unwrap_or(JsonValue::Null),
            *case.get("stored").unwrap(),
            "stored a in {text}"
        );
    }
}

#[test]
fn config_value_templates_match_ts() {
    let fx = fixture();
    let env = ultron_json::parse(r#"{"A":"1","B":"two","A_B9":"ab","Bpost":""}"#).unwrap();
    let lookup = |name: &str| env.get(name).and_then(JsonValue::as_str).map(str::to_string);
    for case in fx.get("templates").unwrap().as_array().unwrap() {
        let template = case.get("template").and_then(JsonValue::as_str).expect("template");
        let resolved = resolve_config_value(template, &lookup).expect("template value");
        assert_eq!(opt(resolved), *case.get("resolved").unwrap(), "template {template}");
    }
}

#[test]
fn config_paths_match_ts() {
    let fx = fixture();
    assert_eq!(fx.get("envAgentDir").and_then(JsonValue::as_str), Some(ENV_AGENT_DIR));
    let root = root();
    let home = root.path.join("fakehome");
    for case in fx.get("paths").unwrap().as_array().unwrap() {
        let env = case.get("env").and_then(JsonValue::as_str).map(str::to_string);
        let dir = agent_dir(|name| if name == ENV_AGENT_DIR { env.clone() } else { None }, &home);
        let paths = AgentPaths::new(&dir);
        let path_str = |target: PathBuf| JsonValue::from(target.to_string_lossy().into_owned());

        let mut got = JsonMap::new();
        got.insert("env".into(), case.get("env").cloned().unwrap_or(JsonValue::Null));
        got.insert("agentDir".into(), path_str(dir));
        got.insert("auth".into(), path_str(paths.auth()));
        got.insert("settings".into(), path_str(paths.settings()));

        got.insert("models".into(), path_str(paths.models()));
        got.insert("themes".into(), path_str(paths.custom_themes_dir()));
        got.insert("bin".into(), path_str(paths.bin_dir()));
        got.insert("sessions".into(), path_str(paths.sessions_dir()));
        got.insert("debugLog".into(), path_str(paths.debug_log()));
        let mut expected = case.clone();
        for key in ["tools", "prompts"] {
            expected.as_object_mut().unwrap().remove(key);
        }
        assert_eq!(
            root.rel(JsonValue::Object(got)),
            expected,
            "agent dir for {:?}",
            case.get("env")
        );
    }
}

#[test]
fn session_root_resolves_flag_env_def() {
    let (cwd, home, default) = (
        Path::new("/work/p"),
        Path::new("/home/u"),
        Path::new("/agent/experimental/sessions"),
    );
    let set = |name: &str| (name == config::paths::ENV_SESSION_DIR).then(|| "~/from-env".to_string());
    let unset = |_: &str| None;
    let resolve_root = |flag, var: &dyn Fn(&str) -> Option<String>| {
        config::paths::session_root(flag, var, default, cwd, home)
    };
    assert_eq!(resolve_root(Some("rel/s"), &set), Path::new("/work/p/rel/s"));
    assert_eq!(resolve_root(Some("~"), &set), Path::new("/home/u"));
    assert_eq!(resolve_root(None, &set), Path::new("/home/u/from-env"));
    assert_eq!(resolve_root(None, &unset), default);
}

fn trust_update_json(upd: &TrustUpdate) -> JsonValue {
    let mut map = JsonMap::new();
    let path_str = upd.path.to_string_lossy().into_owned();
    map.insert("path".into(), JsonValue::from(path_str));
    map.insert("decision".into(), opt(upd.decision));
    JsonValue::Object(map)
}

fn trust_option_json(option: trust::TrustOption) -> JsonValue {
    let updates: Vec<JsonValue> = option.updates.iter().map(trust_update_json).collect();
    let mut item = JsonMap::new();
    item.insert("label".into(), JsonValue::from(option.label));
    item.insert("trusted".into(), JsonValue::Bool(option.trusted));
    item.insert("updates".into(), JsonValue::Array(updates));
    if let Some(saved) = option.saved_path {
        let saved_str = saved.to_string_lossy().into_owned();
        item.insert("savedPath".into(), JsonValue::from(saved_str));
    }
    JsonValue::Object(item)
}

fn trust_options_json(cwd: &Path, session: bool) -> JsonValue {
    let options = trust::trust_options(cwd, session);
    JsonValue::Array(options.into_iter().map(trust_option_json).collect())
}

fn run_trust_step(
    store: &ProjectTrustStore,
    base: &Path,
    trust_path: &Path,
    step: &JsonValue,
) -> Result<JsonValue, String> {
    let at = |key: &str| base.join(step.get(key).and_then(JsonValue::as_str).expect("path"));
    match step.get("op").and_then(JsonValue::as_str).expect("op") {
        "write" => {
            fs::write(trust_path, step.get("text").and_then(JsonValue::as_str).expect("text"))
                .expect("write");
            Ok(JsonValue::Null)
        }
        "get" => store.get(&at("path")).map(opt),
        "getEntry" => store.get_entry(&at("path")).map(|entry| {
            entry.map_or(JsonValue::Null, |(path, decision)| {
                let mut map = JsonMap::new();
                map.insert("path".into(), JsonValue::from(path.to_string_lossy().into_owned()));
                map.insert("decision".into(), JsonValue::Bool(decision));
                JsonValue::Object(map)
            })
        }),
        "set" => store
            .set(&at("path"), step.get("decision").and_then(JsonValue::as_bool))
            .map(|()| JsonValue::Null),
        "setMany" => {
            let updates: Vec<TrustUpdate> = step
                .get("updates")
                .and_then(JsonValue::as_array)
                .expect("updates")
                .iter()
                .map(|upd| TrustUpdate {
                    path: base.join(upd.get_index(0).and_then(JsonValue::as_str).expect("path")),
                    decision: upd.get_index(1).and_then(JsonValue::as_bool),
                })
                .collect();
            store.set_many(&updates).map(|()| JsonValue::Null)
        }
        other => panic!("unmapped trust op {other}"),
    }
}

#[test]
fn trust_store_matches_ts() {
    let fx = fixture();
    let trust = fx.get("trust").unwrap();
    let root = root();
    let base = root.path.join("trust");
    let work = base.join("work");
    for dir in [
        "work/a/b",
        "work/pi/.pi/extensions",
        "work/agents/.agents/skills",
        "work/plain",
        "home/.agents/skills",
        "work/link-target",
        "work/settings/.pi",
    ] {
        fs::create_dir_all(base.join(dir)).expect("mkdir");
    }
    fs::write(base.join("work/pi2.txt"), "").expect("write");
    fs::write(base.join("work/settings/.pi/settings.json"), "{}").expect("write");
    std::os::unix::fs::symlink(work.join("link-target"), work.join("link")).expect("symlink");
    let home = base.join("home");
    let store = ProjectTrustStore::new(&base.join("agent"));
    let trust_path = base.join("agent").join("trust.json");
    for (idx, step) in trust.get("steps").unwrap().as_array().unwrap().iter().enumerate() {
        let result = run_trust_step(&store, &base, &trust_path, step);
        let op = step.get("op").and_then(JsonValue::as_str).expect("op");
        let what = format!("trust step {idx} {op}");
        let expected_res = step.get("result").unwrap();
        match (result, expected_res.get("error").and_then(JsonValue::as_str)) {
            (Err(err), Some(expected)) if expected.contains("is not valid JSON") => {
                let rel_err = root.rel(JsonValue::String(err));
                let prefix = expected.split(": ").next().expect("prefix");
                assert!(
                    rel_err.as_str().expect("str").starts_with(&format!("{prefix}: ")),
                    "{what}: {rel_err}"
                );
            }
            (Err(err), Some(_)) => assert_eq!(root.rel(error_json(err)), *expected_res, "{what}"),
            (res, _) => assert_eq!(root.rel(res.expect("ok")), *expected_res, "{what}"),
        }
        assert_eq!(root.read(&trust_path), *step.get("file").unwrap(), "file after {what}");
    }
    for case in trust.get("resources").unwrap().as_array().unwrap() {
        let path = base.join(case.get("path").and_then(JsonValue::as_str).expect("path"));
        assert_eq!(
            JsonValue::Bool(trust::has_trust_requiring_project_resources(&path, &home)),
            *case.get("requires").unwrap(),
            "resources at {path:?}"
        );
    }
    let expected = trust.get("options").unwrap().as_array().unwrap();
    assert_eq!(root.rel(trust_options_json(&work.join("a"), true)), expected[0]);
    assert_eq!(root.rel(trust_options_json(&work.join("a"), false)), expected[1]);
    assert_eq!(trust_options_json(Path::new("/"), false), *trust.get("rootOptions").unwrap());
}

fn run_models_step(store: &ModelsStore, path: &Path, step: &JsonValue) -> Result<JsonValue, String> {
    let provider = step.get("provider").and_then(JsonValue::as_str).unwrap_or_default();
    let op = step.get("op").and_then(JsonValue::as_str).expect("op");

    match op {
        "external" => {
            let text = step.get("text").and_then(JsonValue::as_str).expect("text");
            fs::write(path, text).expect("write");
            Ok(JsonValue::Null)
        }
        "read" => store.read(provider).map(|entry| entry.unwrap_or(JsonValue::Null)),
        "write" => {
            let entry = step.get("entry").cloned().unwrap_or(JsonValue::Null);
            store.write(provider, entry).map(|()| JsonValue::Null)
        }
        "delete" => store.delete(provider).map(|()| JsonValue::Null),
        other => panic!("unmapped models-store op {other}"),
    }
}

#[test]
fn models_store_matches_ts() {
    let fx = fixture();
    let root = root();
    let path = root.path.join("models").join("models-store.json");
    let store = ModelsStore::new(&path);

    for (idx, step) in fx.get("modelsStore").unwrap().as_array().unwrap().iter().enumerate() {
        let op = step.get("op").and_then(JsonValue::as_str).expect("op");
        let result = run_models_step(&store, &path, step).unwrap_or_else(|_| error_flag());
        assert_eq!(result, *step.get("result").unwrap(), "models-store step {idx} {op}");
        assert_eq!(root.read(&path), *step.get("file").unwrap(), "models-store file after {idx}");
    }
}

//! Replays the scenarios recorded from the TypeScript SessionManager (fixtures/generate.mjs) and
//! requires the same results, errors, manager snapshots, and file bytes.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};

use session_file::Env;
use session_file::Error;
use session_file::Leaf;
use session_file::NewSessionOptions;
use session_file::SessionInfo;
use session_file::SessionManager;
use session_file::SessionTree;
use session_file::build_context_entries;
use session_file::build_session_context;
use session_file::default_session_dir;
use session_file::find_most_recent_session;
use session_file::find_session_by_id;
use session_file::list_all_sessions;
use session_file::list_sessions;
use session_file::load_entries_from_file;
use session_file::migrate_session_entries;
use session_file::migrate_sessions_from_agent_root;
use session_file::parse_session_entries;
use ultron_json::{JsonMap, JsonValue};

use crate::common::{TempDir, field, json_obj, opt_i64, opt_str, opt_string, parse_json};

const FIXTURE: &str = include_str!("../fixtures/session-manager.json");

/// The generator's deterministic clock and randomness.
#[derive(Default)]
struct State {
    clock: i64,
    queue: VecDeque<String>,
    counter: u64,
    random_calls: u64,
    uuid: jsrt::random::Uuidv7,
    agent_dir: String,
}

#[derive(Clone)]
struct FixtureEnv(Rc<RefCell<State>>);

impl Env for FixtureEnv {
    fn now_ms(&mut self) -> i64 {
        self.0.borrow().clock
    }

    fn random_uuid(&mut self) -> String {
        let mut state = self.0.borrow_mut();
        if let Some(id) = state.queue.pop_front() {
            return id;
        }
        state.counter += 1;
        format!("{:08x}-0000-4000-8000-{:012x}", state.counter, state.counter)
    }

    fn session_id(&mut self) -> String {
        let mut state = self.0.borrow_mut();
        state.random_calls += 1;
        let call_num = state.random_calls;
        let bytes: [u8; 16] =
            std::array::from_fn(|idx| ((call_num * 31 + idx as u64 * 7) & 0xff) as u8);
        let now = state.clock;
        state.uuid.generate(None, now, bytes)
    }

    fn agent_dir(&self) -> String {
        self.0.borrow().agent_dir.clone()
    }

    fn home(&self) -> String {
        session_file::SystemEnv.home()
    }

    fn cwd(&self) -> String {
        session_file::SystemEnv.cwd()
    }
}

struct Scenario {
    tmp: String,
    encoded: String,
    env: FixtureEnv,
    managers: HashMap<String, SessionManager>,
    named: HashMap<String, JsonValue>,
}

fn map_strings(value: &JsonValue, transform: &dyn Fn(&str) -> String) -> JsonValue {
    match value {
        JsonValue::String(text) => JsonValue::String(transform(text)),
        JsonValue::Array(items) => {
            JsonValue::Array(items.iter().map(|item| map_strings(item, transform)).collect())
        }
        JsonValue::Object(map) => JsonValue::Object(
            map.iter()
                .map(|(key, val)| (transform(key), map_strings(val, transform)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn shorten(text: String) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= 4096 {
        return text;
    }
    let head = String::from_utf16_lossy(&units[..32]);
    let tail = String::from_utf16_lossy(&units[units.len() - 32..]);
    format!("$LONG:{}:{head}:{tail}", units.len())
}

impl Scenario {
    fn sub_str(&self, text: &str) -> String {
        text.replace("$ETMP", &self.encoded).replace("$TMP", &self.tmp)
    }

    fn sub(&self, val: &JsonValue) -> JsonValue {
        map_strings(val, &|text| self.sub_str(text))
    }

    /// Recorded form: JS number semantics (via `JSON.stringify`), placeholders, long strings.
    fn unsub(&self, val: &JsonValue) -> JsonValue {
        let js_view = parse_json(&jsrt::json::stringify(val));
        let cwd = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        map_strings(&js_view, &|text| {
            shorten(
                text.replace(&self.tmp, "$TMP")
                    .replace(&self.encoded, "$ETMP")
                    .replace(&cwd, "$CWD"),
            )
        })
    }

    fn path(&self, val: &JsonValue) -> String {
        let raw = val.as_str().expect("path");
        match raw.strip_prefix('@') {
            Some(name) => self.managers[name]
                .session_file()
                .expect("session file")
                .to_string(),
            None => self.sub_str(raw),
        }
    }

    fn env(&self) -> Box<dyn Env> {
        Box::new(self.env.clone())
    }
}

fn options(val: Option<&JsonValue>) -> Option<NewSessionOptions> {
    let val = val.filter(|item| !item.is_null())?;
    Some(NewSessionOptions {
        id: val.get("id").and_then(JsonValue::as_str).map(str::to_string),
        parent_session: val
            .get("parentSession")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
    })
}

fn arg_str(args: &[JsonValue], idx: usize) -> String {
    args[idx].as_str().expect("string argument").to_string()
}

fn error_json(err: &Error) -> JsonValue {
    match err.code() {
        Some(code) => json_obj([("code", code.into())]),
        None => json_obj([("message", err.to_string().into())]),
    }
}

fn tree_json(tree: &SessionTree<'_>, nodes: &[usize]) -> JsonValue {
    let items = nodes
        .iter()
        .map(|idx| {
            let node = &tree.nodes[*idx];
            let mut out = JsonMap::new();
            out.insert("entry".into(), node.entry.clone());
            out.insert("children".into(), tree_json(tree, &node.children));
            if let Some(label) = node.label {
                out.insert("label".into(), label.clone());
            }
            if let Some(ts) = node.label_timestamp {
                out.insert("labelTimestamp".into(), ts.clone());
            }
            JsonValue::Object(out)
        })
        .collect();
    JsonValue::Array(items)
}

fn context_json(
    messages: &[JsonValue],
    thinking: &Option<JsonValue>,
    model: &Option<JsonValue>,
) -> JsonMap {
    let mut out = JsonMap::new();
    out.insert("messages".into(), JsonValue::Array(messages.to_vec()));
    if let Some(level) = thinking {
        out.insert("thinkingLevel".into(), level.clone());
    }
    out.insert("model".into(), model.clone().unwrap_or(JsonValue::Null));
    out
}

fn snapshot(mgr: &SessionManager) -> JsonValue {
    let projection = mgr.build_session_projection();
    let mut proj_json =
        context_json(&projection.messages, &projection.thinking_level, &projection.model);
    let proj_entries: Vec<JsonValue> = projection
        .entries
        .iter()
        .map(|entry| {
            json_obj([
                ("sourceEntry", entry.source.clone()),
                ("messages", JsonValue::Array(entry.messages.clone())),
            ])
        })
        .collect();
    proj_json.insert("entries".into(), JsonValue::Array(proj_entries));

    let tree = mgr.tree();
    let labels: JsonMap = mgr
        .entries()
        .iter()
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?;
            mgr.label(id).map(|label| (id.to_string(), label.clone()))
        })
        .collect();
    let entries: Vec<JsonValue> = mgr.entries().into_iter().cloned().collect();
    let ctx_entries: Vec<JsonValue> = mgr
        .build_context_entries()
        .iter()
        .map(|entry| entry.get("id").cloned().unwrap_or(JsonValue::Null))
        .collect();
    let file_content = mgr.session_file().and_then(|file| fs::read_to_string(file).ok());

    json_obj([
        ("sessionId", mgr.session_id().into()),
        ("sessionFile", opt_str(mgr.session_file())),
        ("cwd", mgr.cwd().into()),
        ("sessionDir", mgr.session_dir().into()),
        ("leafId", mgr.leaf_id().cloned().unwrap_or(JsonValue::Null)),
        ("header", mgr.header().cloned().unwrap_or(JsonValue::Null)),
        ("entries", JsonValue::Array(entries)),
        ("tree", tree_json(&tree, &tree.roots)),
        ("contextEntries", JsonValue::Array(ctx_entries)),
        ("projection", JsonValue::Object(proj_json)),
        ("sessionName", opt_string(mgr.session_name())),
        ("labels", JsonValue::Object(labels)),
        ("fileContent", opt_string(file_content)),
    ])
}

fn session_info_json(infos: Vec<SessionInfo>) -> JsonValue {
    let items = infos
        .into_iter()
        .map(|info| {
            json_obj([
                ("path", info.path.into()),
                ("id", info.id.into()),
                ("cwd", info.cwd.into()),
                ("name", opt_string(info.name)),
                ("parentSessionPath", opt_string(info.parent_session_path)),
                ("created", opt_i64(info.created)),
                ("modified", opt_i64(info.modified)),
                ("messageCount", info.message_count.into()),
                ("firstMessage", info.first_message.into()),
                ("allMessagesText", info.all_messages_text.into()),
            ])
        })
        .collect();
    JsonValue::Array(items)
}

fn leaf(step: &JsonValue) -> Leaf<'_> {
    match step.get("leafId") {
        None => Leaf::Last,
        Some(JsonValue::Null) => Leaf::Root,
        Some(id) => Leaf::Id(id),
    }
}

fn call_method(scenario: &mut Scenario, step: &JsonValue) -> Result<JsonValue, Error> {
    let name = field(step, "sm").as_str().unwrap();
    let raw = field(step, "args").as_array().unwrap().clone();
    let args: Vec<JsonValue> = raw
        .iter()
        .map(|arg| match arg.as_str() {
            Some(path) if path.starts_with('@') => JsonValue::String(scenario.path(arg)),
            Some(named) if named.starts_with('=') => scenario.named[&named[1..]].clone(),
            _ => scenario.sub(arg),
        })
        .collect();

    let mgr = scenario.managers.get_mut(name).unwrap();
    match field(step, "method").as_str().unwrap() {
        "appendMessage" => mgr.append_message(args[0].clone()).map(JsonValue::from),
        "getChildren" => Ok(JsonValue::Array(
            mgr.children(&arg_str(&args, 0)).into_iter().cloned().collect(),
        )),
        "getBranch" => Ok(JsonValue::Array(
            mgr.branch_entries(Some(&arg_str(&args, 0)))
                .into_iter()
                .cloned()
                .collect(),
        )),
        "branch" => mgr.branch(&arg_str(&args, 0)).map(|()| JsonValue::Null),
        "resetLeaf" => {
            mgr.reset_leaf();
            Ok(JsonValue::Null)
        }
        "newSession" => mgr
            .new_session(options(args.first()))
            .map(|file| file.map_or(JsonValue::Null, JsonValue::from)),
        other => panic!("unknown method {other}"),
    }
}

fn expand_content(val: JsonValue) -> String {
    match val {
        JsonValue::String(text) => text,
        JsonValue::Array(parts) => parts
            .iter()
            .map(|part| match part {
                JsonValue::String(text) => text.clone(),
                JsonValue::Array(rep) => {
                    let count = rep[1].as_u64().unwrap() as usize;
                    rep[0].as_str().unwrap().repeat(count)
                }
                other => panic!("bad content part {other}"),
            })
            .collect(),
        other => panic!("bad content {other}"),
    }
}

fn try_construct_manager(
    scenario: &Scenario,
    step: &JsonValue,
    op: &str,
) -> Option<Result<SessionManager, Error>> {
    let opt_dir = |key: &str| step.get(key).map(|dir| scenario.sub_str(dir.as_str().unwrap()));
    match op {
        "create" => Some(SessionManager::create(
            scenario.env(),
            &scenario.sub_str(field(step, "cwd").as_str().unwrap()),
            opt_dir("dir").as_deref(),
            options(step.get("options")),
        )),
        "open" => Some(SessionManager::open(
            scenario.env(),
            &scenario.path(field(step, "path")),
            opt_dir("dir").as_deref(),
            opt_dir("cwdOverride").as_deref(),
        )),
        "inMemory" => {
            let entries = step
                .get("entries")
                .map(|val| scenario.sub(val).as_array().unwrap().clone());
            Some(SessionManager::in_memory(
                scenario.env(),
                &scenario.sub_str(field(step, "cwd").as_str().unwrap()),
                options(step.get("options")),
                entries,
            ))
        }
        "forkFrom" => Some(SessionManager::fork_from(
            scenario.env(),
            &scenario.path(field(step, "source")),
            &scenario.sub_str(field(step, "targetCwd").as_str().unwrap()),
            opt_dir("dir").as_deref(),
            options(step.get("options")),
        )),
        _ => None,
    }
}

fn run_step(scenario: &mut Scenario, step: &JsonValue) -> Result<JsonValue, Error> {
    let op = field(step, "op").as_str().unwrap();
    let sm_name = step.get("sm").and_then(JsonValue::as_str).map(str::to_string);

    if let Some(created) = try_construct_manager(scenario, step, op) {
        scenario.managers.insert(sm_name.unwrap(), created?);
        return Ok(JsonValue::Null);
    }

    let opt_dir = |sc: &Scenario, key: &str| {
        step.get(key)
            .map(|dir| sc.sub_str(dir.as_str().unwrap()))
    };

    let result = match op {
        "call" => call_method(scenario, step)?,
        "write" => {
            let path = scenario.sub_str(field(step, "path").as_str().unwrap());
            let content = expand_content(scenario.sub(field(step, "content")));
            fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            JsonValue::Null
        }
        "utimes" => {
            let path = scenario.path(field(step, "path"));
            let mtime = UNIX_EPOCH + Duration::from_millis(field(step, "mtime").as_u64().unwrap());
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(mtime)
                .unwrap();
            JsonValue::Null
        }
        "ids" => {
            scenario.env.0.borrow_mut().queue = field(step, "queue")
                .as_array()
                .unwrap()
                .iter()
                .map(|val| val.as_str().unwrap().to_string())
                .collect();
            JsonValue::Null
        }
        "loadEntries" => JsonValue::Array(load_entries_from_file(
            &scenario.env,
            &scenario.sub_str(field(step, "path").as_str().unwrap()),
        )?),
        "findMostRecent" => opt_string(find_most_recent_session(
            &scenario.env,
            &scenario.sub_str(field(step, "dir").as_str().unwrap()),
            opt_dir(scenario, "cwd").as_deref(),
        )),
        "findById" => opt_string(find_session_by_id(
            &scenario.env,
            &scenario.sub_str(field(step, "cwd").as_str().unwrap()),
            field(step, "id").as_str().unwrap(),
            opt_dir(scenario, "dir").as_deref(),
        )),
        "list" => session_info_json(list_sessions(
            &scenario.env,
            &scenario.sub_str(field(step, "cwd").as_str().unwrap()),
            opt_dir(scenario, "dir").as_deref(),
        )?),
        "listAll" => session_info_json(list_all_sessions(
            &scenario.env,
            opt_dir(scenario, "dir").as_deref(),
        )),
        "defaultSessionDir" => JsonValue::from(default_session_dir(
            &scenario.env,
            &scenario.sub_str(field(step, "cwd").as_str().unwrap()),
            &scenario.env.agent_dir(),
        )?),
        "buildSessionContext" => {
            let entries = field(step, "entries").as_array().unwrap();
            let ctx = build_session_context(entries, leaf(step));
            JsonValue::Object(context_json(&ctx.messages, &ctx.thinking_level, &ctx.model))
        }
        "buildContextEntries" => JsonValue::Array(
            build_context_entries(field(step, "entries").as_array().unwrap(), leaf(step))
                .iter()
                .map(|entry| entry.get("id").cloned().unwrap_or(JsonValue::Null))
                .collect(),
        ),
        "migrate" => {
            let mut entries = field(step, "entries").as_array().unwrap().clone();
            let mut env = scenario.env.clone();
            migrate_session_entries(&mut entries, &mut env);
            JsonValue::Array(entries)
        }
        "parse" => JsonValue::Array(parse_session_entries(
            field(step, "content").as_str().unwrap(),
        )),
        "migrateAgentRoot" => {
            migrate_sessions_from_agent_root(&scenario.env.agent_dir());
            JsonValue::Null
        }
        other => panic!("unknown op {other}"),
    };

    if let Some(name) = step.get("as").and_then(JsonValue::as_str) {
        scenario.named.insert(name.to_string(), result.clone());
    }
    Ok(result)
}

fn list_files(dir: &Path, root: &Path, out: &mut BTreeMap<String, JsonValue>) {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    names.sort();

    for path in names {
        if path.is_dir() {
            list_files(&path, root, out);
        } else {
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
            let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
            out.insert(rel, JsonValue::String(text));
        }
    }
}

fn check_snapshot(scenario: &Scenario, step: &JsonValue, context: &str) {
    let Some(recorded) = step.get("snapshot") else {
        return;
    };
    let mgr = &scenario.managers[field(step, "sm").as_str().unwrap()];
    let actual = scenario.unsub(&snapshot(mgr));
    let mut expected = recorded.clone();
    expected.as_object_mut().unwrap().remove("persisted");

    for key in expected.as_object().unwrap().keys() {
        assert_eq!(field(&actual, key), field(&expected, key), "{context}: snapshot.{key}");
    }
    assert_eq!(actual, expected, "{context}: snapshot");
}

fn replay(name: &str) {
    let fixture = parse_json(FIXTURE);
    let scenario_def = field(&fixture, "scenarios")
        .as_array()
        .unwrap()
        .iter()
        .find(|item| field(item, "name").as_str() == Some(name))
        .expect("scenario");

    let dir = TempDir::new("fixture");
    let tmp = dir.path().to_string_lossy().into_owned();
    let encoded = tmp
        .trim_start_matches(['/', '\\'])
        .replace(['/', '\\', ':'], "-");
    let env = FixtureEnv(Rc::new(RefCell::new(State {
        agent_dir: format!("{tmp}/agent"),
        ..State::default()
    })));
    let mut scenario = Scenario {
        tmp,
        encoded,
        env,
        managers: HashMap::new(),
        named: HashMap::new(),
    };

    for (idx, step) in field(scenario_def, "steps").as_array().unwrap().iter().enumerate() {
        if let Some(now) = step.get("now").and_then(JsonValue::as_i64) {
            scenario.env.0.borrow_mut().clock = now;
        }
        let outcome = run_step(&mut scenario, step);
        let preview: String = ultron_json::stringify(step).chars().take(300).collect();
        let context = format!("{name} step {idx}: {preview}");

        match (&outcome, step.get("error")) {
            (Ok(result), None) => {
                assert_eq!(scenario.unsub(result), *field(step, "result"), "{context}");
            }
            (Err(err), Some(expected)) => {
                assert_eq!(scenario.unsub(&error_json(err)), *expected, "{context}");
            }
            (Ok(result), Some(expected)) => {
                panic!("{context}: expected error {expected}, got {result}");
            }
            (Err(err), None) => panic!("{context}: unexpected error {err}"),
        }

        if field(step, "op").as_str() == Some("loadEntries") {
            let path = scenario.sub_str(field(step, "path").as_str().unwrap());
            let after = fs::read_to_string(path).ok();
            assert_eq!(
                scenario.unsub(&opt_string(after)),
                *field(step, "fileAfter"),
                "{context}"
            );
        }
        check_snapshot(&scenario, step, &context);
    }

    let mut files = BTreeMap::new();
    list_files(dir.path(), dir.path(), &mut files);
    let files_map: JsonMap = files.into_iter().collect();
    assert_eq!(
        scenario.unsub(&JsonValue::Object(files_map)),
        *field(scenario_def, "files"),
        "{name}: files left on disk"
    );
}

#[test]
fn fixture_open_edge_cases() {
    replay("open_edge_cases");
}

#[test]
fn fixture_migrations() {
    replay("migrations");
}

#[test]
fn fixture_agent_root_migration() {
    replay("agent_root_migration");
}

#[test]
fn fixture_pure_context() {
    replay("pure_context");
}

#[test]
fn fixture_covers_every_scenario() {
    let fixture = parse_json(FIXTURE);
    let names: Vec<&str> = field(&fixture, "scenarios")
        .as_array()
        .unwrap()
        .iter()
        .map(|item| field(item, "name").as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "persisted_lifecycle",
            "deferred_flush_and_branched_sessions",
            "open_edge_cases",
            "migrations",
            "fork_and_discovery",
            "agent_root_migration",
            "pure_context",
            "tree_order"
        ]
    );
}

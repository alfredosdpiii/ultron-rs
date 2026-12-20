//! Replays `fixtures/storage.json`: every operation's result and every session file's bytes
//! must match the TypeScript format-4 session journal.

use crate::common::TempDir;
use session_journal::fork::ForkOptions;
use session_journal::repo::Metadata;
use session_journal::state::Write;
use session_journal::{Session, SessionRepo, SharedClock, TestClock, context};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap as Map, JsonValue as Value, json_object};

const START: i64 = 1_790_000_000_000;

static NULL_VALUE: Value = Value::Null;

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&NULL_VALUE)
}

fn meta_json(m: &Metadata, root: &Path) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), m.id.clone().into());
    out.insert("createdAt".into(), m.created_at.into());
    out.insert("storageVersion".into(), m.storage_version.into());
    out.insert("cwd".into(), m.cwd.clone().into());
    out.insert(
        "path".into(),
        m.path.strip_prefix(root).unwrap().display().to_string().into(),
    );
    if let Some(p) = &m.parent_session_id {
        out.insert("parentSessionId".into(), p.clone().into());
    }
    if let Some(p) = &m.legacy_parent_session_path {
        out.insert("legacyParentSessionPath".into(), p.clone().into());
    }
    Value::Object(out)
}

fn write_of(value: &Value) -> Write {
    let ns = field(value, "namespace").as_str().unwrap_or("");
    let key = field(value, "key").as_str().unwrap_or("");
    match (field(value, "kind").as_str().unwrap(), field(value, "op").as_str()) {
        ("entry", _) => Write::Entry(field(value, "entry").as_object().unwrap().clone()),
        ("usage", _) => Write::Usage(field(value, "row").as_object().unwrap().clone()),
        ("value", Some("set")) => Write::set(ns, key, field(value, "value").clone()),
        ("value", _) => Write::delete(ns, key),
        ("list", Some("append")) => Write::append(ns, key, field(value, "value").clone()),
        _ => Write::delete_list(ns, key),
    }
}

fn walk_snapshot(dir: &Path, root: &Path, out: &mut BTreeMap<String, String>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            walk_snapshot(&path, root, out);
            continue;
        }
        let rel = path.strip_prefix(root).unwrap().display().to_string();
        out.insert(rel, std::fs::read_to_string(&path).unwrap());
    }
}

fn snapshot(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    walk_snapshot(root, root, &mut out);
    out
}

fn dump(session: &Session) -> Value {
    let state = session.state();
    let strip = |v: &Value| {
        let mut m = v.as_object().unwrap().clone();
        m.remove("kind");
        Value::Object(m)
    };
    let entries: Vec<Value> = state.entries().iter().map(strip).collect();
    let values: Vec<Value> = state
        .values()
        .map(|v| {
            json_object!(
                "namespace" => v.namespace.as_str(),
                "key" => v.key.as_str(),
                "value" => v.value.clone(),
                "seq" => v.seq,
            )
        })
        .collect();
    let lists: Vec<Value> = state
        .lists()
        .into_iter()
        .map(|(namespace, key, elements)| {
            let elems: Vec<Value> = elements
                .iter()
                .map(|e| json_object!("seq" => e.seq, "value" => e.value.clone()))
                .collect();
            json_object!(
                "namespace" => namespace,
                "key" => key,
                "elements" => Value::Array(elems),
            )
        })
        .collect();
    let usage: Vec<Value> = state.usage_rows().into_iter().cloned().collect();
    json_object!(
        "stats" => session.storage().stats(),
        "nextSeq" => state.next_seq(),
        "entries" => Value::Array(entries),
        "values" => Value::Array(values),
        "lists" => Value::Array(lists),
        "usage" => Value::Array(usage),
        "legacyV3" => session.storage().is_legacy_v3(),
    )
}

fn fork_options(options: &Value, nth: &[String]) -> (ForkOptions, Option<String>) {
    let id = field(options, "id").as_str().map(str::to_string);
    if field(options, "scope").as_str() == Some("tree") {
        return (ForkOptions::Tree, id);
    }
    let entry_id = match options.get("entryNth") {
        Some(n) => Some(nth[n.as_u64().unwrap() as usize].clone()),
        None => field(options, "entryId").as_str().map(str::to_string),
    };
    (
        ForkOptions::Branch {
            branch: field(options, "branch").as_str().unwrap().into(),
            entry_id,
            any_tree_entry: field(options, "anyTreeEntry").as_bool() == Some(true),
            before: field(options, "position").as_str() == Some("before"),
        },
        id,
    )
}

fn replace_nth(value: &Value, nth: &[String]) -> Value {
    let text = jsrt::json::stringify(value);
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("\"nth:") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 5..];
        let end = tail.find('"').unwrap();
        let n: usize = tail[..end].parse().unwrap();
        out.push_str(&jsrt::json::stringify(&Value::from(nth[n].as_str())));
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    ultron_json::parse(&out).unwrap()
}

struct Runner {
    root: TempDir,
    repo: SessionRepo,
    sessions: HashMap<String, Session>,
    metas: HashMap<String, Metadata>,
    nth: HashMap<String, Vec<String>>,
}

impl Runner {
    fn root(&self) -> &Path {
        self.root.path()
    }

    fn track(&mut self, key: &str, session: Session) -> Value {
        let meta = meta_json(session.metadata(), self.root());
        self.metas.insert(key.into(), session.metadata().clone());
        self.sessions.insert(key.into(), session);
        meta
    }

    fn session(&mut self, key: &str) -> Result<&mut Session, String> {
        self.sessions
            .get_mut(key)
            .ok_or_else(|| format!("no open session {key}"))
    }

    fn listed(&self, cwd: &str, id: &str) -> Metadata {
        self.repo
            .list(Some(cwd))
            .into_iter()
            .find(|m| m.id == id)
            .unwrap()
    }

    fn fork(&mut self, op: &Value, source: Metadata) -> Result<Value, String> {
        let key = field(op, "source").as_str().unwrap();
        let nth = self.nth.get(key).cloned().unwrap_or_default();
        let (options, id) = fork_options(field(op, "options"), &nth);
        let forked = match self.sessions.get(key) {
            Some(open) => open.fork_into(&self.repo, &options, id.as_deref())?,
            None => self.repo.fork(&source, &options, id.as_deref())?,
        };
        Ok(self.track(field(op, "s").as_str().unwrap(), forked))
    }

    fn commit_result_json(result: session_journal::state::CommitResult) -> Value {
        let seqs: Vec<Value> = result.seqs.into_iter().map(Value::from).collect();
        json_object!(
            "firstSeq" => result.first_seq,
            "seqs" => Value::Array(seqs),
            "timestamp" => result.timestamp,
            "stats" => result.stats,
        )
    }

    fn commit_entry_op(&mut self, s: String, op: &Value) -> Result<Value, String> {
        let id = format!("entry-{}", field(op, "step").as_u64().unwrap());
        let session = self.session(&s)?;
        let tip = session.branch_tip("main").flatten();
        let mut entry = Map::new();
        entry.insert("id".into(), id.clone().into());
        entry.insert("parentId".into(), tip.map_or(Value::Null, Value::from));
        for (k, v) in field(op, "entry").as_object().unwrap() {
            entry.insert(k.clone(), v.clone());
        }
        let result = session.commit(&[
            Write::Entry(entry),
            Write::set("ultron.branch.tip", "main", id.clone().into()),
        ])?;
        self.nth.entry(s).or_default().push(id);
        Ok(Self::commit_result_json(result))
    }

    fn context_op(&mut self, s: &str, op: &Value) -> Result<Value, String> {
        let session = self.session(s)?;
        let mut tip = session.branch_tip("main").flatten();
        if op.get("tipOf").is_some() {
            tip = find_side_entry_id(session);
        }
        let path = session.state().branch_path(tip.as_deref())?;
        Ok(Value::Array(context::build_session_context(&path)))
    }

    fn list_metas(&self, cwd: Option<&str>) -> Value {
        let metas = self.repo.list(cwd);
        Value::Array(metas.iter().map(|m| meta_json(m, self.root())).collect())
    }

    fn run(&mut self, op: &Value) -> Result<Value, String> {
        let s = field(op, "s").as_str().unwrap_or("").to_string();
        Ok(match field(op, "op").as_str().unwrap() {
            "create" => {
                let cwd = field(op, "cwd").as_str().unwrap();
                let session = self.repo.create(cwd, field(op, "id").as_str(), None)?;
                self.track(&s, session)
            }
            "createBranch" => {
                let branch = field(op, "branch").as_str().unwrap();
                self.session(&s)?
                    .commit(&[Write::set("ultron.branch.tip", branch, field(op, "at").clone())])?;
                Value::Null
            }
            "createBranchAtNth" => {
                let at = self.nth[&s][field(op, "nth").as_u64().unwrap() as usize].clone();
                let branch = field(op, "branch").as_str().unwrap();
                self.session(&s)?
                    .commit(&[Write::set("ultron.branch.tip", branch, at.into())])?;
                Value::Null
            }
            "commit" | "commitOn" => {
                let writes: Vec<Write> = field(op, "writes")
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(write_of)
                    .collect();
                Self::commit_result_json(self.session(&s)?.commit(&writes)?)
            }
            "commitEntry" => self.commit_entry_op(s, op)?,

            "append" | "appendBranch" => {
                let branch = field(op, "branch").as_str().unwrap_or("main").to_string();
                let msg = field(op, "message").clone();
                let id = self.session(&s)?.append_message(&branch, msg)?;
                self.nth.entry(s).or_default().push(id.clone());
                id.into()
            }

            "appendCustom" => {
                let data = replace_nth(
                    field(op, "data"),
                    self.nth.get(&s).map_or(&[][..], Vec::as_slice),
                );
                let custom_type = field(op, "customType").as_str().unwrap();
                let id = self.session(&s)?.append_custom("main", custom_type, Some(data))?;
                self.nth.entry(s).or_default().push(id.clone());
                id.into()
            }
            "setName" => {
                self.session(&s)?.set_name(field(op, "name").as_str())?;
                Value::Null
            }
            "setLabelNth" => {
                let target = self.nth[&s][field(op, "nth").as_u64().unwrap() as usize].clone();
                self.session(&s)?.set_label(&target, field(op, "label").as_str())?;
                Value::Null
            }
            "close" => {
                self.sessions.remove(&s).ok_or("no session")?;
                Value::Null
            }
            "open" => {
                let session = self.repo.open(&self.metas[&s].clone())?;
                self.track(&s, session)
            }
            "openListed" => {
                let cwd = field(op, "cwd").as_str().unwrap();
                let id = field(op, "id").as_str().unwrap();
                let meta = self.listed(cwd, id);
                let session = self.repo.open(&meta)?;
                self.track(&s, session)
            }
            "appendRaw" => {
                let path = self.metas[&s].path.clone();
                let mut text = std::fs::read_to_string(&path).unwrap();
                text.push_str(field(op, "text").as_str().unwrap());
                std::fs::write(&path, text).unwrap();
                Value::Null
            }
            "writeFile" => {
                let path = self.root().join(field(op, "path").as_str().unwrap());
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let text = field(op, "text")
                    .as_str()
                    .unwrap()
                    .replace("<ROOT>", &self.root().display().to_string());
                std::fs::write(&path, text).unwrap();
                Value::Null
            }
            "list" => self.list_metas(field(op, "cwd").as_str()),
            "listAll" => self.list_metas(None),
            "fork" | "forkOpen" => {
                let source = self.metas[field(op, "source").as_str().unwrap()].clone();
                self.fork(op, source)?
            }
            "forkListed" => {
                let cwd = field(op, "cwd").as_str().unwrap();
                let src = field(op, "source").as_str().unwrap();
                let source = self.listed(cwd, src);
                self.fork(op, source)?
            }
            "dump" => dump(self.session(&s)?),
            "context" | "contextBranch" => self.context_op(&s, op)?,
            other => panic!("unknown op {other}"),
        })
    }
}

fn find_side_entry_id(session: &Session) -> Option<String> {
    session
        .state()
        .entries()
        .iter()
        .find(|e| {
            field(field(e, "message"), "content")
                .get_index(0)
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
                == Some("side")
        })
        .map(|e| field(e, "id").as_str().unwrap().to_string())
}

fn files_from_json(value: &Value) -> BTreeMap<String, String> {
    value
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect()
}

fn check_step_files(
    files: &BTreeMap<String, String>,
    previous: &BTreeMap<String, String>,
    step: &Value,
    ctx: &str,
) {
    let Some(want) = step.get("files") else {
        assert_eq!(files, previous, "{ctx}: files changed unexpectedly");
        return;
    };
    let want = files_from_json(want);
    for (path, text) in &want {
        assert_eq!(files.get(path), Some(text), "{ctx}: file {path}");
    }
    let got_keys: Vec<_> = files.keys().collect();
    let want_keys: Vec<_> = want.keys().collect();
    assert_eq!(got_keys, want_keys, "{ctx}: file set");
}

fn run_scenario(scenario: &Value, clock: &Arc<Mutex<TestClock>>) {
    clock.lock().unwrap().time = START;
    let shared: SharedClock = clock.clone();
    let root = TempDir::new("storage-fix");
    let repo = SessionRepo::new(root.path(), shared);
    let mut runner = Runner {
        root,
        repo,
        sessions: HashMap::new(),
        metas: HashMap::new(),
        nth: HashMap::new(),
    };

    let name = field(scenario, "name").as_str().unwrap();
    let mut previous = BTreeMap::new();
    let ops = field(scenario, "ops").as_array().unwrap();
    let steps = field(scenario, "steps").as_array().unwrap();

    for (index, (op, step)) in ops.iter().zip(steps).enumerate() {
        let mut op = op.clone();
        if let Some(obj) = op.as_object_mut() {
            obj.insert("step".into(), index.into());
        }
        let root_text = runner.root().display().to_string();
        let got = match runner.run(&op) {
            Ok(value) => value,
            Err(error) => json_object!("error" => error),
        };
        let got_str = jsrt::json::stringify(&got).replace(&root_text, "<ROOT>");
        let got = ultron_json::parse(&got_str).unwrap();

        let want = field(step, "result");
        let ctx = format!("{name} step {index} {}", field(&op, "op"));
        match (
            want.get("error").and_then(Value::as_str),
            got.get("error").and_then(Value::as_str),
        ) {
            (Some(want), Some(got)) => assert!(
                got.starts_with(want),
                "{ctx}: error {got:?} does not start with {want:?}"
            ),
            _ => assert_eq!(got, *want, "{ctx}"),
        }

        let files: BTreeMap<String, String> = snapshot(runner.root())
            .into_iter()
            .map(|(k, v)| (k, v.replace(&root_text, "<ROOT>")))
            .collect();
        check_step_files(&files, &previous, step, &ctx);
        previous = files;
    }
}

#[test]
fn storage_matches_typescript() {
    let fixture = ultron_json::parse(include_str!("../fixtures/storage.json")).unwrap();
    let clock = Arc::new(Mutex::new(TestClock::new(START, 1)));
    for scenario in fixture.as_array().unwrap() {
        run_scenario(scenario, &clock);
    }
}

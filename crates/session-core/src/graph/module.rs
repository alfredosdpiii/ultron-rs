//! `knowledge.*` from the REPL (`rlm/knowledge_api.py`), over the session directory's git repository at `HEAD`:
//!
//! - `knowledge.relations {kinds, paths}`: the relations of the files under `paths` (crates/knowledge
//!   `relations`), pruned for the task, with the ones plain code could not settle as `pending` (each with its
//!   lines and the judge's question). The client asks the judge about those and settles them.
//! - `knowledge.settle {rev, verdicts}`: the judge's verdicts, cached with their relations.
//! - `knowledge.mirror {}`: the whole mirror again: the relations read so far at `HEAD`, and memorantado's memory
//!   relations.
//!
//! When `graph.neo4j.url` is set, `relations` and `settle` also mirror what they accepted (and remove what the
//! judge refused); a mirror that fails is reported in the reply (`mirror.error`) and the request still succeeds.

use crate::graph::ael;
use crate::graph::neo4j::{Neo4j, Password};
use blocking_http::Transport;
use config::keys::Neo4jSettings;
use kernel::Signal;
use kernel_apis::{ApiModule, Request};
use knowledge::relations::{Kind, Relation};
use knowledge::{Settled, Settlement, Store};
use ultron_json::{JsonMap as Map, JsonValue as Value};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Stdio};
use std::sync::{Arc, Mutex};

/// The services the mirror writes to and reads from, as the global settings name them now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mirrors {
    pub neo4j: Option<Neo4jSettings>,
    /// Set when memory lives in memorantado (the session's backend choice).
    pub memorantado: Option<memorantado::Endpoint>,
}

pub type MirrorSource = Arc<dyn Fn() -> Mirrors + Send + Sync>;
/// The HTTP transport, built at the first mirror.
pub type TransportFactory = Arc<dyn Fn() -> Result<Arc<dyn Transport>, String> + Send + Sync>;

/// Paths, kinds and verdicts one request may carry.
pub const MAX_PATHS: usize = 200;
pub const MAX_VERDICTS: usize = 2000;

/// The backend and model of a judge receipt (`judge:<call id>`) when this session's judge seat issued it for a
/// settled verdict (judge::JudgeModule::issued).
pub type IssuedReceipts = Arc<dyn Fn(&str) -> Option<(String, String)> + Send + Sync>;

pub struct KnowledgeModule {
    db: PathBuf,
    cwd: PathBuf,
    mirrors: MirrorSource,
    build: TransportFactory,
    transport: Mutex<Option<Arc<dyn Transport>>>,
    password: Password,
    issued: IssuedReceipts,
    ael_env: Option<(Option<OsString>, Option<OsString>)>,
    ael_auto_init: bool,
}

/// The repository of the session directory: (its stable name in the store, its top-level directory).
fn repository(cwd: &Path) -> Result<(String, PathBuf), String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--show-toplevel"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| format!("git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "knowledge needs a git repository, and {} is not in one",
            cwd.display()
        ));
    }
    let top = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    Ok((format!("local:{}", top.display()), top))
}

fn head(top: &Path) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(top)
        .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| format!("git: {error}"))?;
    if !output.status.success() {
        return Err("the repository has no commit yet: relations are read from HEAD".into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn strings(op: &str, field: &str, value: Option<&Value>, max: usize) -> Result<Vec<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) if items.len() <= max => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("{op} {field} must be a list of strings"))
            })
            .collect(),
        Some(Value::Array(_)) => Err(format!("{op} {field} takes at most {max} entries")),
        Some(_) => Err(format!("{op} {field} must be a list of strings")),
    }
}

fn kinds(value: Option<&Value>) -> Result<Vec<Kind>, String> {
    let names = strings("knowledge.relations", "kinds", value, Kind::ALL.len())?;
    names
        .iter()
        .map(|name| {
            Kind::parse(name).ok_or_else(|| {
                let known: Vec<&str> = Kind::ALL.iter().map(|kind| kind.name()).collect();
                format!(
                    "knowledge.relations kinds: unknown kind {name:?} (known: {})",
                    known.join(", ")
                )
            })
        })
        .collect()
}

/// Repository-relative paths: no absolute path, no `..`.
fn paths(value: Option<&Value>) -> Result<Vec<String>, String> {
    let paths = strings("knowledge.relations", "paths", value, MAX_PATHS)?;
    for path in &paths {
        if path.starts_with('/') || path.split('/').any(|part| part == "..") {
            return Err(format!(
                "knowledge.relations paths are relative to the repository root: {path:?}"
            ));
        }
    }
    Ok(paths)
}

fn relation_json(relation: &Relation) -> Value {
    json!({
        "id": relation.id,
        "kind": relation.kind.name(),
        "subject": relation.subject,
        "object": relation.object,
        "path": relation.path,
        "line": relation.line,
        "evidence": relation.evidence(),
        "quote": relation.quote,
        "status": relation.status,
        "checked_by": relation.checked_by,
        "rung": relation.rung,
        "model": relation.model,
        "confidence": relation.confidence,
    })
}

/// `checked_by` of a verdict no judge receipt of this session vouches for.
pub const MODEL_CHECKED: &str = "model";

fn settlement(value: &Value) -> Result<Settlement, String> {
    let invalid = || {
        "knowledge.settle verdicts are {id, status: accepted|rejected|review, backend, rung, model, confidence, \
         receipt}"
            .to_string()
    };
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    Ok(Settlement {
        id: value.get("id").and_then(Value::as_i64).ok_or_else(invalid)?,
        status: text("status").and_then(|s| Settled::parse(&s)).ok_or_else(invalid)?,
        backend: text("backend"),
        rung: text("rung"),
        model: text("model"),
        confidence: value.get("confidence").and_then(Value::as_f64),
    })
}

impl KnowledgeModule {
    /// The module over the store at `db`, for the repository of `cwd`. `password` is Neo4j's (env or auth.json);
    /// `issued` tells a verdict the session's judge gave from one the model only names.
    pub fn new(
        db: PathBuf,
        cwd: PathBuf,
        mirrors: MirrorSource,
        build: TransportFactory,
        password: Password,
        issued: IssuedReceipts,
    ) -> KnowledgeModule {
        KnowledgeModule {
            db,
            cwd,
            mirrors,
            build,
            transport: Mutex::new(None),
            password,
            issued,
            ael_env: None,
            ael_auto_init: false,
        }
    }

    pub fn with_ael_env(mut self, ael_bin: Option<OsString>, path: Option<OsString>) -> Self {
        self.ael_env = Some((ael_bin, path));
        self
    }

    pub fn with_ael_auto_init(mut self, enabled: bool) -> Self {
        self.ael_auto_init = enabled;
        self
    }

    fn ensure_ael_initialized(&self, repo_root: &Path) {
        if !self.ael_auto_init || repo_root.join(".ael").join("kcl.mod").is_file() {
            return;
        }
        match &self.ael_env {
            Some((ael_bin, path)) => {
                let _ = ael::ensure_initialized_with(repo_root, ael_bin.as_deref(), path.as_deref());
            }
            None => {
                let _ = ael::ensure_initialized(repo_root);
            }
        }
    }

    fn ael_availability(&self, repo_root: &Path) -> ael::AelAvailability {
        match &self.ael_env {
            Some((ael_bin, path)) => ael::resolve_availability_with(repo_root, ael_bin.as_deref(), path.as_deref()),
            None => ael::resolve_availability(repo_root),
        }
    }

    /// `verdict` as it is kept: the judge's backend and model when its `receipt` is one this session's judge issued
    /// for that backend, else checked by the model (what a cell says a judge decided is not taken as the judge's).
    fn vouched(&self, mut verdict: Settlement, receipt: Option<&str>) -> Settlement {
        match receipt.and_then(|id| (self.issued)(id)) {
            Some((backend, model)) if verdict.backend.as_deref() == Some(backend.as_str()) => {
                verdict.model = Some(model);
            }
            _ => {
                verdict.backend = Some(MODEL_CHECKED.into());
                verdict.rung = None;
                verdict.model = None;
            }
        }
        verdict
    }

    fn transport(&self) -> Result<Arc<dyn Transport>, String> {
        let mut slot = self.transport.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(transport) = slot.as_ref() {
            return Ok(transport.clone());
        }
        let built = (self.build)()?;
        *slot = Some(built.clone());
        Ok(built)
    }

    /// The Neo4j mirror, when `graph.neo4j.url` is set.
    fn neo4j(&self, mirrors: &Mirrors) -> Option<Result<Neo4j, String>> {
        let settings = mirrors.neo4j.clone()?;
        Some(
            self.transport()
                .map(|transport| Neo4j::new(transport, settings, self.password.clone())),
        )
    }

    /// Runs `work` on the mirror: `null` when there is none, else `{mirrored}` or `{error}`.
    fn mirror(&self, work: impl FnOnce(&Neo4j) -> Result<usize, String>) -> Value {
        match self.neo4j(&(self.mirrors)()) {
            None => Value::Null,
            Some(Ok(neo4j)) => match work(&neo4j) {
                Ok(count) => json!({"mirrored": count}),
                Err(error) => json!({"error": error}),
            },
            Some(Err(error)) => json!({"error": error}),
        }
    }

    fn relations(&self, request: &Request<'_>) -> Result<Value, String> {
        kernel::ops::fields("knowledge.relations", request.payload)?;
        let kinds = kinds(request.payload.get("kinds"))?;
        let scope = paths(request.payload.get("paths"))?;
        let (repo, top) = repository(&self.cwd)?;
        let rev = head(&top)?;
        let found = knowledge::relations(&self.db, &repo, &top, &rev, &kinds, &scope).map_err(|e| e.to_string())?;
        let kept = &found.pruned.kept;
        let accepted: Vec<Relation> = kept.iter().filter(|r| r.status == "accepted").cloned().collect();
        let mirror = if accepted.is_empty() {
            Value::Null
        } else {
            self.mirror(|neo4j| neo4j.upsert_relations(&repo, &found.rev, &accepted, request.signal))
        };
        let pending: Vec<Value> = kept
            .iter()
            .filter(|r| r.status == "proposed")
            .map(|r| {
                json!({
                    "id": r.id,
                    "kind": r.kind.name(),
                    "subject": r.subject,
                    "object": r.object,
                    "path": r.path,
                    "line": r.line,
                    "context": r.context,
                    "question": r.kind.question(&r.subject, &r.object),
                })
            })
            .collect();
        Ok(json!({
            "repo": repo,
            "rev": found.rev,
            "relations": kept.iter().map(relation_json).collect::<Vec<_>>(),
            "pending": pending,
            "pruned": found.pruned.dropped.into_iter().map(|(k, v)| (k.to_string(), v)).collect::<std::collections::BTreeMap<_, _>>(),
            "files": found.files,
            "read": found.read,
            "truncated": found.truncated,
            "mirror": mirror,
        }))
    }

    fn settle(&self, request: &Request<'_>) -> Result<Value, String> {
        kernel::ops::fields("knowledge.settle", request.payload)?;
        let rev = request
            .payload
            .get("rev")
            .and_then(Value::as_str)
            .ok_or("knowledge.settle rev must be the commit knowledge.relations answered")?;
        let verdicts = self.parse_verdicts(request.payload)?;
        let (repo, _) = repository(&self.cwd)?;
        let (settled, accepted, removed) = self.apply_settle_store(&repo, rev, &verdicts)?;
        let mirror = self.mirror(|neo4j| {
            neo4j.remove_relations(&repo, &removed, request.signal)?;
            neo4j.upsert_relations(&repo, rev, &accepted, request.signal)
        });
        Ok(json!({"settled": settled, "mirror": mirror}))
    }

    fn parse_verdicts(&self, payload: &Map) -> Result<Vec<Settlement>, String> {
        match payload.get("verdicts") {
            Some(Value::Array(items)) if items.len() <= MAX_VERDICTS => items
                .iter()
                .map(|item| Ok(self.vouched(settlement(item)?, item.get("receipt").and_then(Value::as_str))))
                .collect(),
            _ => Err(format!(
                "knowledge.settle verdicts must be a list of at most {MAX_VERDICTS}"
            )),
        }
    }

    fn apply_settle_store(
        &self,
        repo: &str,
        rev: &str,
        verdicts: &[Settlement],
    ) -> Result<(usize, Vec<Relation>, Vec<Relation>), String> {
        let mut store = Store::open(&self.db).map_err(|e| e.to_string())?;
        let tree = store
            .tree_id(repo, rev)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("knowledge.settle: no relations were read at {rev}"))?;
        let settled = store.settle_relations(verdicts).map_err(|e| e.to_string())?;
        let ids: std::collections::HashSet<i64> = verdicts.iter().map(|v| v.id).collect();
        let changed: Vec<Relation> = store
            .relations(tree, None)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|r| ids.contains(&r.id))
            .collect();
        let (accepted, removed) = changed.into_iter().partition(|r| r.status == "accepted");
        Ok((settled, accepted, removed))
    }

    /// The relations read so far at `HEAD`, mirrored as they are now (judged ones by their verdicts).
    fn mirror_relations(&self, neo4j: &Neo4j, signal: &Signal) -> Result<usize, String> {
        let (repo, top) = repository(&self.cwd)?;
        let rev = head(&top)?;
        let read = Store::open(&self.db)
            .and_then(|store| match store.tree_id(&repo, &rev)? {
                Some(tree) => store.relation_paths(tree),
                None => Ok(Vec::new()),
            })
            .map_err(|e| e.to_string())?;
        let accepted: Vec<Relation> = if read.is_empty() {
            Vec::new()
        } else {
            knowledge::relations(&self.db, &repo, &top, &rev, &[], &read)
                .map_err(|e| e.to_string())?
                .pruned
                .kept
                .into_iter()
                .filter(|r| r.status == "accepted")
                .collect()
        };
        neo4j.replace_relations(&repo, &rev, &accepted, signal)
    }

    fn contract(&self, request: &Request<'_>) -> Result<Value, String> {
        kernel::ops::fields("knowledge.contract", request.payload)?;
        let scope = strings(
            "knowledge.contract",
            "paths",
            request.payload.get("paths"),
            ael::MAX_AEL_PATHS,
        )?;
        ael::validate_paths("knowledge.contract", &scope, true)?;
        let (_, top) = repository(&self.cwd)?;
        self.ensure_ael_initialized(&top);
        ael::query_contract_with(&scope, self.ael_availability(&top))
    }

    fn check(&self, request: &Request<'_>) -> Result<Value, String> {
        kernel::ops::fields("knowledge.check", request.payload)?;
        let scope = strings(
            "knowledge.check",
            "paths",
            request.payload.get("paths"),
            ael::MAX_AEL_PATHS,
        )?;
        ael::validate_paths("knowledge.check", &scope, false)?;
        let (_, top) = repository(&self.cwd)?;
        self.ensure_ael_initialized(&top);
        ael::query_check_with(&scope, self.ael_availability(&top))
    }

    fn mirror_all(&self, request: &Request<'_>) -> Result<Value, String> {
        kernel::ops::fields("knowledge.mirror", request.payload)?;
        let mirrors = (self.mirrors)();
        let neo4j = match self.neo4j(&mirrors) {
            None => return Err("knowledge.mirror: graph.neo4j.url is not set, so there is no mirror".into()),
            Some(neo4j) => neo4j?,
        };
        let mut out = Map::new();
        let mut errors = Vec::new();
        match self.mirror_relations(&neo4j, request.signal) {
            Ok(count) => {
                out.insert("relations".into(), json!(count));
            }
            Err(error) => errors.push(format!("relations: {error}")),
        }
        if let Some(endpoint) = mirrors.memorantado {
            let mirrored = endpoint
                .graph_backend(Some(self.transport()?))
                .map_err(|e| e.to_string())
                .and_then(|memorantado| memorantado.project_graph(request.signal))
                .and_then(|graph| neo4j.replace_memories(&endpoint.project, &graph, request.signal));
            match mirrored {
                Ok(count) => {
                    out.insert("memories".into(), json!(count));
                }
                Err(error) => errors.push(format!("memories: {error}")),
            }
        }
        out.insert("errors".into(), json!(errors));
        Ok(Value::Object(out))
    }
}

impl ApiModule for KnowledgeModule {
    fn prefixes(&self) -> &[&str] {
        &["knowledge."]
    }

    fn handle(&self, request: &Request<'_>) -> Result<Value, String> {
        match request.kind {
            "knowledge.relations" => self.relations(request),
            "knowledge.settle" => self.settle(request),
            "knowledge.contract" => self.contract(request),
            "knowledge.check" => self.check(request),
            "knowledge.mirror" => self.mirror_all(request),
            other => Err(format!("Unknown knowledge request: {other}")),
        }
    }
}

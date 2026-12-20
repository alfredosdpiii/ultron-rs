//! `skills.*` requests (port of `ultron/skills.ts`): the version-pinned, explainable skill catalog and the code-skill
//! requests, journaled in the module document. Selection never grants capabilities: frontmatter keys that would
//! grant tools, models, budgets or permissions are reported and ignored.

use crate::TaskHost;
use crate::code_skills::{CodeSkillKind, CodeSkills};
use crate::store::read_versioned;
use crate::util::JsonExt;
use crate::util::{Clock, object};
use kernel::Signal;
use kernel::store::DocumentStore;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

/// A skill as Pi's loader discovered it; this module never discovers skills itself.
#[derive(Debug, Clone)]
pub struct SkillSource {
    pub name: String,
    pub description: String,
    pub file_path: String,
    pub content: String,
    pub disable_model_invocation: bool,
}

pub type SkillLoader = Arc<dyn Fn() -> Result<Vec<SkillSource>, String> + Send + Sync>;

const CAPABILITY_KEYS: &[&str] = &[
    "allowed-tools",
    "allowed_tools",
    "allowedTools",
    "tools",
    "grants",
    "permissions",
    "capabilities",
    "model",
    "budget",
    "timeout",
];
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "for", "how", "i", "in", "is", "it", "me", "my", "of", "on",
    "or", "the", "this", "to", "with",
];
const EXACT_NAME_BONUS: i64 = 5;
const MAX_RECORDS: usize = 2000;
const MAX_QUERY_CHARS: usize = 4000;

struct Skill {
    name: String,
    description: String,
    file_path: String,
    version: String,
    invocable: bool,
    content: String,
    body: String,
    ignored: JsonMap,
}

fn parse_skill(source: &SkillSource) -> Skill {
    let (frontmatter, body) = match resources::frontmatter::parse(&source.content) {
        Ok(parsed) => (parsed.frontmatter, parsed.body),
        Err(_) => (JsonValue::Null, source.content.clone()),
    };
    let mut ignored = JsonMap::new();
    if let JsonValue::Object(map) = &frontmatter {
        for key in CAPABILITY_KEYS {
            if let Some(value) = map.get(key) {
                ignored.insert((*key).to_string(), value.clone());
            }
        }
    }
    Skill {
        name: source.name.clone(),
        description: source.description.clone(),
        file_path: source.file_path.clone(),
        version: jsrt::hash::sha256_hex(source.content.as_bytes()),
        invocable: !source.disable_model_invocation,
        content: source.content.clone(),
        body,
        ignored,
    }
}

fn tokens(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    lower
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

fn query_terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    tokens(query)
        .into_iter()
        .filter(|term| {
            term.len() > 1
                && !STOPWORDS.contains(&term.as_str())
                && seen.insert(term.clone())
        })
        .collect()
}

fn score(skill: &Skill, terms: &[String], query: &str) -> Option<JsonValue> {
    let set = |text: &str| -> HashSet<String> { tokens(text).into_iter().collect() };
    let (name, description, body) =
        (set(&skill.name), set(&skill.description), set(&skill.body));
    let mut matches = Vec::new();
    let mut total = 0;
    for term in terms {
        let mut matched = Vec::new();
        for (field, tokens, weight) in [
            ("name", &name, 3),
            ("description", &description, 2),
            ("body", &body, 1),
        ] {
            if tokens.contains(term) {
                matched.push(field);
                total += weight;
            }
        }
        if !matched.is_empty() {
            matches.push(json!({"term": term, "fields": matched}));
        }
    }
    if skill.name.to_lowercase() == query.trim().to_lowercase() {
        total += EXACT_NAME_BONUS;
    }
    (total > 0).then(|| {
        json!({
            "name": skill.name,
            "version": skill.version,
            "score": total,
            "matches": matches,
        })
    })
}

fn version_string(value: Option<&JsonValue>) -> Result<String, String> {
    match value.and_then(JsonValue::as_str) {
        Some(text)
            if text.len() == 64
                && text
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
        {
            Ok(text.to_string())
        }
        _ => Err("version must be a lowercase sha256 hex digest".into()),
    }
}

fn empty_document() -> JsonValue {
    json!({
        "format": 1,
        "generation": 0,
        "catalog": [],
        "changes": [],
        "decisions": [],
        "loads": [],
        "invocations": [],
    })
}

fn read_document(saved: Option<JsonValue>) -> Result<JsonValue, String> {
    let Some(document) = read_versioned("ultron.module/skills", saved, "format")? else {
        return Ok(empty_document());
    };
    let valid = document.at("format").as_i64() == Some(1)
        && document
            .get("generation")
            .and_then(jsrt::number::safe_integer)
            .is_some()
        && ["catalog", "changes", "decisions", "loads", "invocations"]
            .iter()
            .all(|key| document.at(key).is_array());
    if !valid {
        return Err("Skill module document is invalid".into());
    }
    Ok(document)
}

fn append(document: &mut JsonValue, key: &str, record: JsonValue) {
    if document.get(key).is_none() {
        document.set(key, json!([]));
    }
    if let Some(JsonValue::Array(records)) = document.get_mut(key) {
        records.push(record);
        if records.len() > MAX_RECORDS {
            let excess = records.len() - MAX_RECORDS;
            records.drain(..excess);
        }
    }
}

/// `invocationPrompt`: the skill block of Pi's `/skill` expansion, its version and the input as JSON.
fn invocation_prompt(skill: &Skill, input: &JsonValue) -> String {
    let dir = match skill.file_path.rfind('/') {
        Some(0) => "/",
        Some(at) => &skill.file_path[..at],
        None => ".",
    };
    format!(
        concat!(
            "<skill name=\"{}\" location=\"{}\">\n",
            "References are relative to {dir}.\n\n{}\n</skill>\n\n",
            "Skill version: {}\n\nInput (JSON):\n{}"
        ),
        skill.name,
        skill.file_path,
        skill.body,
        skill.version,
        jsrt::json::stringify(input),
        dir = dir,
    )
}

struct Snapshot {
    generation: i64,
    skills: Vec<Skill>,
}

impl Snapshot {
    fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.iter().find(|skill| skill.name == name)
    }
}

/// One catalog skill as pinned for a caller outside this module (skill procedures, `delegation::skill_runs`).
#[derive(Debug, Clone)]
pub struct PinnedSkill {
    pub name: String,
    /// sha256 of the file content.
    pub version: String,
    pub file_path: String,
    pub content: String,
}

/// Serves `skills.*`. Durable mutations and snapshot installation run one at a time.
pub struct SkillsModule {
    store: Arc<dyn DocumentStore>,
    load_skills: SkillLoader,
    now: Clock,
    code: Option<CodeSkills>,
    snapshot: Mutex<Option<Arc<Snapshot>>>,
    exclusive: Mutex<()>,
}

impl SkillsModule {
    pub fn new(
        store: Arc<dyn DocumentStore>,
        load_skills: SkillLoader,
        now: Clock,
        code: Option<CodeSkills>,
    ) -> Self {
        Self {
            store,
            load_skills,
            now,
            code,
            snapshot: Mutex::new(None),
            exclusive: Mutex::new(()),
        }
    }

    pub fn code(&self) -> Option<&CodeSkills> {
        self.code.as_ref()
    }

    fn mutate<T>(&self, change: impl FnOnce(&mut JsonValue) -> T) -> Result<T, String> {
        let mut document = read_document(self.store.read()?)?;
        let result = change(&mut document);
        self.store.write(&document)?;
        Ok(result)
    }

    /// Caller holds `exclusive`.
    fn refresh_locked(&self) -> Result<JsonValue, String> {
        let sources = (self.load_skills)()?;
        let mut seen = HashSet::new();
        for source in &sources {
            if source.name.is_empty() {
                return Err("loadSkills returned an invalid skill".into());
            }
            if !seen.insert(source.name.clone()) {
                return Err(format!("Duplicate skill name: {}", source.name));
            }
        }
        let skills: Vec<Skill> = sources.iter().map(parse_skill).collect();
        let at = (self.now)();
        let outcome = self.mutate(|document| apply_catalog_refresh(document, &skills, at))?;

        *jsrt::sync::lock(&self.snapshot) = Some(Arc::new(Snapshot {
            generation: outcome.at("generation").as_i64().unwrap_or(0),
            skills,
        }));
        Ok(outcome)
    }

    /// One consistent catalog for the whole request, loaded on first use.
    fn current(&self) -> Result<Arc<Snapshot>, String> {
        if let Some(snapshot) = jsrt::sync::lock(&self.snapshot).clone() {
            return Ok(snapshot);
        }
        let _exclusive = jsrt::sync::lock(&self.exclusive);
        if jsrt::sync::lock(&self.snapshot).is_none() {
            self.refresh_locked()?;
        }
        Ok(jsrt::sync::lock(&self.snapshot)
            .clone()
            .expect("installed by refresh"))
    }

    fn pinned<'a>(
        snapshot: &'a Snapshot,
        name: &str,
        version: Option<&str>,
    ) -> Result<&'a Skill, String> {
        let Some(skill) = snapshot.get(name) else {
            return Err(match version {
                Some(version) => {
                    format!(
                        "Stale skill version: {name}@{version} is no longer in the catalog (skill removed)"
                    )
                }
                None => format!("Unknown skill: {name}"),
            });
        };
        if let Some(version) = version
            && skill.version != version
        {
            return Err(format!(
                concat!(
                    "Stale skill version: {name}@{version} was requested ",
                    "but the catalog has {name}@{}; select or load again"
                ),
                skill.version,
                name = name,
                version = version,
            ));
        }
        Ok(skill)
    }

    /// Module start: loads the catalog.
    pub fn start(&self) -> Result<(), String> {
        self.current().map(drop)
    }

    /// A request without a task runtime (`skills.invoke` is refused: nothing can spawn the skill's task).
    pub fn handle(
        &self,
        kind: &str,
        payload: &JsonMap,
        caller: Option<&str>,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        let host = crate::RootOnly {
            now: crate::util::system_clock(),
        };
        self.handle_with_host(kind, payload, caller, &host, signal)
    }

    fn handle_refresh(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        kernel::ops::fields("skills.refresh", payload)?;
        let _exclusive = jsrt::sync::lock(&self.exclusive);
        self.refresh_locked()
    }

    fn handle_list(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        kernel::ops::fields("skills.list", payload)?;
        let snapshot = self.current()?;
        let skills: Vec<JsonValue> = snapshot
            .skills
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "description": s.description,
                    "version": s.version,
                    "invocable": s.invocable,
                })
            })
            .collect();
        Ok(json!({"generation": snapshot.generation, "skills": skills}))
    }

    fn handle_why(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        kernel::ops::fields("skills.why", payload)?;
        let id = jsrt::payload::nonempty_string(payload.get("decision_id"), "decision_id")?;
        let document = read_document(self.store.read()?)?;
        document
            .at("decisions")
            .as_array()
            .and_then(|decisions| {
                decisions
                    .iter()
                    .find(|decision| decision.at("id").as_str() == Some(id.as_str()))
            })
            .cloned()
            .ok_or_else(|| format!("Unknown skill decision: {id}"))
    }

    fn handle_code_list(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        kernel::ops::fields("skills.code_list", payload)?;
        let filter_kind = match payload.get("kind") {
            None => None,
            Some(JsonValue::String(kind)) if kind == "code" || kind == "policy" => {
                Some(kind.as_str())
            }
            Some(_) => return Err("kind must be \"code\" or \"policy\"".into()),
        };
        let family = match payload.get("family") {
            None => None,
            value => Some(jsrt::payload::nonempty_string(value, "family")?),
        };
        Ok(JsonValue::Array(
            self.code_skills()?.list(filter_kind, family.as_deref()),
        ))
    }

    fn handle_code_request(
        &self,
        kind: &str,
        payload: &JsonMap,
        caller: Option<&str>,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        match kind {
            "skills.propose_code" | "skills.propose_policy" | "skills.rollback" => {
                self.change_code(kind, payload, caller, signal)
            }
            "skills.code_list" => self.handle_code_list(payload),
            "skills.code_history" => {
                kernel::ops::fields("skills.code_history", payload)?;
                self.code_skills()?.history(payload.get("name"))
            }
            _ => Err(format!("Unsupported skills request: {kind}")),
        }
    }

    /// A request whose `skills.invoke` spawns through `host`.
    pub fn handle_with_host(
        &self,
        kind: &str,
        payload: &JsonMap,
        caller: Option<&str>,
        host: &dyn TaskHost,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        match kind {
            "skills.refresh" => self.handle_refresh(payload),
            "skills.list" => self.handle_list(payload),
            "skills.select" => self.select(payload, caller),
            "skills.load" => self.load(payload, caller),
            "skills.why" => self.handle_why(payload),
            "skills.invoke" => self.invoke(payload, caller, host),
            _ => self.handle_code_request(kind, payload, caller, signal),
        }
    }

    /// `invoke`: the pinned skill as an `rlm-child@1` task of the caller. Only definition, input and key reach the
    /// host: frontmatter never changes the child's model, tools or budget. Each invocation is journaled
    /// (`admitting`, then `spawned` with its task, or `failed` with the error).
    fn invoke(
        &self,
        payload: &JsonMap,
        caller: Option<&str>,
        host: &dyn TaskHost,
    ) -> Result<JsonValue, String> {
        let (name, version, input) = parse_invoke_args(payload)?;
        let snapshot = self.current()?;
        let skill = Self::pinned(&snapshot, &name, Some(&version))?;
        if !skill.invocable {
            return Err(format!("Skill {name} disables model invocation"));
        }
        let invocation = json!({
            "id": jsrt::random::uuid_v4(),
            "at": (self.now)(),
            "name": name,
            "version": skill.version,
            "caller_task_id": caller,
            "state": "admitting",
        });
        let id = invocation.at("id").as_str().unwrap_or_default().to_string();
        let record = |change: JsonValue| self.upsert("invocations", &invocation, &change);
        record(json!({}))?;
        let request = json!({
            "definition": "rlm-child@1",
            "input": {"prompt": invocation_prompt(skill, input)},
            "key": format!("skills.invoke:{id}"),
        });
        let task_id = match host.spawn(&request, caller) {
            Ok(task) => task.at("id").as_str().unwrap_or_default().to_string(),
            Err(error) => {
                record(json!({"state": "failed", "error": error}))?;
                return Err(error);
            }
        };
        record(json!({"state": "spawned", "task_id": task_id}))?;
        Ok(json!({
            "invocation_id": id,
            "task_id": task_id,
            "name": name,
            "version": skill.version,
            "ignored_capability_requests": skill.ignored,
        }))
    }

    /// Merge `change` into the record of `key` (a journal list of the module document) whose `id` is `base`'s, or
    /// append `base` with `change` merged when there is none.
    pub fn upsert(
        &self,
        key: &str,
        base: &JsonValue,
        change: &JsonValue,
    ) -> Result<(), String> {
        let _exclusive = jsrt::sync::lock(&self.exclusive);
        self.mutate(|document| upsert_record(document, key, base, change))
    }

    /// The records of `key` (a journal list of the module document), oldest first.
    pub fn records(&self, key: &str) -> Result<Vec<JsonValue>, String> {
        let document = read_document(self.store.read()?)?;
        Ok(document.at(key).as_array().cloned().unwrap_or_default())
    }

    /// The catalog's `name` (at `version`, when given: an older version is refused as stale).
    pub fn pinned_skill(
        &self,
        name: &str,
        version: Option<&str>,
    ) -> Result<PinnedSkill, String> {
        let snapshot = self.current()?;
        let skill = Self::pinned(&snapshot, name, version)?;
        Ok(PinnedSkill {
            name: skill.name.clone(),
            version: skill.version.clone(),
            file_path: skill.file_path.clone(),
            content: skill.content.clone(),
        })
    }

    fn code_skills(&self) -> Result<&CodeSkills, String> {
        self.code
            .as_ref()
            .ok_or_else(|| "Code skills are not configured in this worker".to_string())
    }

    /// Proposals and rollbacks, recorded in this module's journal whatever their outcome.
    fn change_code(
        &self,
        kind: &str,
        payload: &JsonMap,
        caller: Option<&str>,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        let code = self.code_skills()?;
        let action = &kind["skills.".len()..];
        let name = payload
            .get("name")
            .and_then(JsonValue::as_str)
            .map_or_else(Default::default, |name| jsrt::utf16::head(name, 64).to_string());
        let base = vec![
            ("id", JsonValue::from(jsrt::random::uuid_v4())),
            ("at", JsonValue::from((self.now)())),
            ("action", JsonValue::from(action)),
            ("name", JsonValue::from(name)),
            (
                "caller_task_id",
                caller.map_or(JsonValue::Null, JsonValue::from),
            ),
        ];
        let outcome = if kind == "skills.rollback" {
            code.rollback(payload)
                .map(|result| rollback_record(base.clone(), result))
        } else {
            let kind = if kind == "skills.propose_policy" {
                CodeSkillKind::Policy
            } else {
                CodeSkillKind::Code
            };
            code.propose(kind, payload, signal)
                .map(|result| propose_record(base.clone(), result))
        };
        let (record, result) = match outcome {
            Ok(done) => (done.0, Ok(done.1)),
            Err(error) => {
                let mut record = base;
                record.extend([
                    ("version", JsonValue::Null),
                    ("status", "failed".into()),
                    ("error", jsrt::utf16::head(&error, 500).into()),
                ]);
                (object(record), Err(error))
            }
        };
        {
            let _exclusive = jsrt::sync::lock(&self.exclusive);
            self.mutate(|document| append(document, "code", record))?;
        }
        result
    }

    fn select(&self, payload: &JsonMap, caller: Option<&str>) -> Result<JsonValue, String> {
        let (query, limit) = parse_select_args(payload)?;
        let snapshot = self.current()?;
        let terms = query_terms(&query);
        let (considered, excluded, scored) =
            score_catalog(&snapshot, &terms, &query, limit);
        let chosen: Vec<JsonValue> = scored
            .iter()
            .map(|candidate| json!({"name": candidate.at("name"), "version": candidate.at("version")}))
            .collect();
        let decision = json!({
            "id": jsrt::random::uuid_v4(),
            "at": (self.now)(),
            "query": query,
            "terms": terms,
            "caller_task_id": caller,
            "catalog_generation": snapshot.generation,
            "considered": considered,
            "excluded": excluded,
            "candidates": scored,
            "chosen": chosen,
        });
        let _exclusive = jsrt::sync::lock(&self.exclusive);
        self.mutate(|document| append(document, "decisions", decision.clone()))?;
        Ok(decision)
    }

    fn load(&self, payload: &JsonMap, caller: Option<&str>) -> Result<JsonValue, String> {
        kernel::ops::fields("skills.load", payload)?;
        let name = jsrt::payload::nonempty_string(payload.get("name"), "name")?;
        let version = match payload.get("version") {
            None => None,
            value => Some(version_string(value)?),
        };
        let snapshot = self.current()?;
        let skill = Self::pinned(&snapshot, &name, version.as_deref())?;
        let id = jsrt::random::uuid_v4();
        let context_chars = jsrt::utf16::len(&skill.content);
        let record = json!({"id": id, "at": (self.now)(), "name": name, "version": skill.version,
            "caller_task_id": caller, "context_chars": context_chars});
        {
            let _exclusive = jsrt::sync::lock(&self.exclusive);
            self.mutate(|document| append(document, "loads", record))?;
        }
        Ok(json!({
            "load_id": id,
            "name": name,
            "version": skill.version,
            "description": skill.description,
            "invocable": skill.invocable,
            "content": skill.content,
            "context_chars": context_chars,
            "ignored_capability_requests": skill.ignored,
        }))
    }
}

fn previous_catalog_versions(document: &JsonValue) -> Vec<(String, String)> {
    let Some(entries) = document.at("catalog").as_array() else {
        return Vec::new();
    };
    entries
        .iter()
        .map(|entry| {
            let name = entry.at("name").as_str().unwrap_or_default().to_string();
            let version = entry.at("version").as_str().unwrap_or_default().to_string();
            (name, version)
        })
        .collect()
}

fn lookup_version(list: &[(String, String)], name: &str) -> Option<String> {
    list.iter()
        .find(|(key, _)| key == name)
        .map(|(_, version)| version.clone())
}

fn catalog_entry(skill: &Skill) -> JsonValue {
    json!({
        "name": skill.name,
        "description": skill.description,
        "file_path": skill.file_path,
        "version": skill.version,
        "invocable": skill.invocable,
    })
}

fn apply_catalog_refresh(document: &mut JsonValue, skills: &[Skill], at: i64) -> JsonValue {
    let previous = previous_catalog_versions(document);
    let generation = document.at("generation").as_i64().unwrap_or(0) + 1;
    let next: Vec<(String, String)> = skills
        .iter()
        .map(|skill| (skill.name.clone(), skill.version.clone()))
        .collect();

    let mut names: Vec<String> = previous
        .iter()
        .chain(next.iter())
        .map(|(name, _)| name.clone())
        .collect();
    names.sort();
    names.dedup();

    let mut changes = Vec::new();
    for name in names {
        let from = lookup_version(&previous, &name);
        let to = lookup_version(&next, &name);
        if from != to {
            changes.push(json!({
                "at": at,
                "generation": generation,
                "name": name,
                "from": from,
                "to": to,
            }));
        }
    }

    let catalog: Vec<JsonValue> = skills.iter().map(catalog_entry).collect();
    document.set("generation", generation.into());
    document.set("catalog", JsonValue::Array(catalog));
    for change in &changes {
        append(document, "changes", change.clone());
    }

    json!({"generation": generation, "changes": changes})
}

fn merge_fields(target: &mut JsonValue, change: &JsonValue) {
    for (field, value) in change.as_object().into_iter().flatten() {
        target.set(field, value.clone());
    }
}

fn upsert_record(document: &mut JsonValue, key: &str, base: &JsonValue, change: &JsonValue) {
    let id = &base.at("id");
    let existing = document
        .get_mut(key)
        .and_then(JsonValue::as_array_mut)
        .and_then(|items| items.iter_mut().find(|item| &item.at("id") == id));

    if let Some(existing) = existing {
        merge_fields(existing, change);
        return;
    }

    let mut next = base.clone();
    merge_fields(&mut next, change);
    append(document, key, next);
}

fn rollback_record(
    mut record: Vec<(&'static str, JsonValue)>,
    result: JsonValue,
) -> (JsonValue, JsonValue) {
    record.extend([
        ("version", result.at("rolledBack").clone()),
        ("status", "rolled_back".into()),
        ("active", result.at("active").clone()),
    ]);
    (object(record), result)
}

fn summarize_test_result(test: &JsonMap) -> JsonValue {
    let tests = test
        .get("tests")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default();

    let failed: Vec<JsonValue> = tests
        .iter()
        .filter(|item| item.at("ok").as_bool() != Some(true))
        .map(|item| item.at("name").clone())
        .collect();

    let passed = test.get("passed").cloned().unwrap_or(JsonValue::Null);
    let mut summary = vec![
        ("passed", passed),
        ("tests", tests.len().into()),
        ("failed", failed.into()),
    ];

    let error = test
        .get("error")
        .and_then(JsonValue::as_str)
        .filter(|e| !e.is_empty());
    if let Some(error) = error {
        summary.push(("error", jsrt::utf16::head(error, 500).into()));
    }

    object(summary)
}

fn propose_record(
    mut record: Vec<(&'static str, JsonValue)>,
    result: JsonValue,
) -> (JsonValue, JsonValue) {
    record.extend([
        ("version", result.at("version").clone()),
        ("status", result.at("status").clone()),
        ("secretCheck", result.at("secretCheck").clone()),
    ]);
    if let Some(test) = result.at("test").as_object() {
        record.push(("test", summarize_test_result(test)));
    }
    (object(record), result)
}

fn parse_invoke_args(payload: &JsonMap) -> Result<(String, String, &JsonValue), String> {
    kernel::ops::fields("skills.invoke", payload)?;
    let name = jsrt::payload::nonempty_string(payload.get("name"), "name")?;
    let version = version_string(payload.get("version"))?;
    let input = payload.get("input").ok_or("input must be JSON")?;
    Ok((name, version, input))
}

fn parse_select_args(payload: &JsonMap) -> Result<(String, usize), String> {
    kernel::ops::fields("skills.select", payload)?;
    let query = jsrt::payload::nonempty_string(payload.get("query"), "query")?;
    if jsrt::utf16::len(&query) > MAX_QUERY_CHARS {
        return Err(format!(
            "query must be at most {MAX_QUERY_CHARS} characters"
        ));
    }
    let limit = match payload.get("limit") {
        None => 5,
        Some(value) => jsrt::number::safe_integer(value)
            .filter(|limit| (1..=50).contains(limit) && value.is_number())
            .ok_or("limit must be an integer between 1 and 50")?,
    };
    Ok((query, limit as usize))
}

fn score_catalog(
    snapshot: &Snapshot,
    terms: &[String],
    query: &str,
    limit: usize,
) -> (JsonMap, Vec<JsonValue>, Vec<JsonValue>) {
    let mut considered = JsonMap::new();
    let mut excluded = Vec::new();
    let mut scored = Vec::new();
    let mut ordered: Vec<&Skill> = snapshot.skills.iter().collect();
    ordered.sort_by(|a, b| jsrt::collate::locale_compare(&a.name, &b.name));
    for skill in ordered {
        considered.insert(skill.name.clone(), skill.version.clone().into());
        if !skill.invocable {
            excluded.push(json!({
                "name": skill.name,
                "version": skill.version,
                "reason": "not_invocable",
            }));
            continue;
        }
        if let Some(candidate) = score(skill, terms, query) {
            scored.push(candidate);
        }
    }
    scored.sort_by(|a, b| {
        b.at("score")
            .as_i64()
            .cmp(&a.at("score").as_i64())
            .then_with(|| a.at("name").as_str().cmp(&b.at("name").as_str()))
    });
    scored.truncate(limit);
    (considered, excluded, scored)
}

impl crate::ApiModule for SkillsModule {
    fn prefixes(&self) -> &[&str] {
        &["skills."]
    }

    fn start(&self, _host: &dyn crate::TaskHost) -> Result<(), String> {
        SkillsModule::start(self)
    }

    fn handle(&self, request: &crate::Request<'_>) -> Result<JsonValue, String> {
        SkillsModule::handle_with_host(
            self,
            request.kind,
            request.payload,
            request.caller_task,
            request.host,
            request.signal,
        )
    }
}

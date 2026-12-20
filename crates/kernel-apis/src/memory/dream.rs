//! Dreaming over a curating backend (the memory log or memorantado; `supports("claims")`): re-checking kept claims, and the pages
//! dreaming writes (the startup brief and topic pages) that a backend without a model cannot write itself.
//!
//! [`MemoryService::dream`]: the claims of each scope not confirmed for `days` are checked in plain code first: a
//! claim whose quoted files still hold their quotes is confirmed (with the files as evidence), with no model call. A
//! claim whose quote is gone goes to the judge (`judge.decide`: supported, stale or contradicted; anything it is not
//! sure of is left for review): supported is revised (the claim kept with the quotes that still hold), stale and
//! contradicted are retracted. A claim kept in the window and not looked at yet that shares its situation with an
//! older claim of the same scope is asked about too: contradicting claims are flagged as a conflict for a person or
//! a later dream, and once settled the newer claim is confirmed so it is not asked again. Nothing changed, nothing
//! asked: the judge is called only for those two cases.

use super::{ErrorCode, MemoryError, MemoryService, Quote, Result, quoted_path, staleness};
use crate::util::JsonExt;
use kernel::Signal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use ultron_json::{JsonMap, JsonValue};

/// `judge.decide(state, questions, kind)` as the session asks it: the verdict's JSON.
pub type Decide = Arc<
    dyn Fn(&str, &JsonValue, &str, &Signal) -> std::result::Result<JsonValue, String>
        + Send
        + Sync,
>;

/// The startup brief's budget: it opens every context, so it stays short.
pub const BRIEF_MAX_LINES: usize = 200;
pub const BRIEF_MAX_CHARS: usize = 4000;
/// A topic page's budget.
pub const TOPIC_MAX_LINES: usize = 120;
pub const TOPIC_MAX_CHARS: usize = 6000;
/// Claims of a scope one dream reads, and checks at most.
const LIST_LIMIT: u64 = 200;
const DEFAULT_LIMIT: usize = 50;
const DEFAULT_DAYS: i64 = 7;
const DAY_MS: i64 = 86_400_000;
/// The most of a changed file the judge is shown.
const FILE_CHARS: usize = 6000;

fn status_question() -> JsonValue {
    json!({"status": {
        "type": "choice",
        "instructions": concat!(
            "A coding agent kept the memory claim below because the quoted file text backed it. ",
            "That text is no longer in the file. Judge the claim against the file as it is now."
        ),
        "criteria": {
            "supported": "The current file still backs the claim: the text moved or was reworded.",
            "stale": "The claim no longer applies: what it describes is gone or changed.",
            "contradicted": "The current file says the opposite of the claim.",
        },
    }})
}

fn contradiction_question() -> JsonValue {
    json!({"contradict": {
        "type": "yesno",
        "instructions": concat!(
            "Do these two memory claims contradict each other, ",
            "so that an agent cannot follow both?"
        ),
    }})
}

/// The answer to `name` when the verdict settled it (judge::Verdict `settled`), else `None` (review, abstained).
fn settled<'a>(verdict: &'a JsonValue, name: &str) -> Option<&'a JsonValue> {
    (verdict.at("settled").as_bool() == Some(true))
        .then(|| verdict.at("answers").at(name).at("value"))
}

fn quotes_of(metadata: &JsonValue) -> Vec<Quote> {
    let parsed: Vec<JsonValue> = metadata
        .at("ultron_quotes")
        .as_str()
        .and_then(|text| ultron_json::from_json_str(text).ok())
        .unwrap_or_default();
    parsed
        .iter()
        .filter_map(|q| {
            Some(Quote {
                path: quoted_path(q.at("path").as_str()?)?.to_string(),
                quote: q.at("quote").as_str()?.to_string(),
            })
        })
        .collect()
}

/// When a claim was last confirmed, else made (ISO strings compare in time order).
fn confirmed_at(claim: &JsonValue) -> &str {
    claim
        .at("lastConfirmedAt")
        .as_str()
        .or(claim.at("createdAt").as_str())
        .unwrap_or("")
}

fn situation(claim: &JsonValue) -> Option<&str> {
    claim
        .at("metadata")
        .at("ultron_situation")
        .as_str()
        .map(jsrt::string::trim)
        .filter(|s| !s.is_empty())
}

/// Whether `text` fits a page's budget: the reason when it does not.
pub fn page_budget(text: &str, topic: bool) -> std::result::Result<(), String> {
    let (lines, chars) = if topic {
        (TOPIC_MAX_LINES, TOPIC_MAX_CHARS)
    } else {
        (BRIEF_MAX_LINES, BRIEF_MAX_CHARS)
    };
    let what = if topic { "a topic page" } else { "the brief" };
    if jsrt::string::trim(text).is_empty() {
        return Err(format!("{what} is empty"));
    }
    if text.lines().count() > lines || text.chars().count() > chars {
        return Err(format!(
            "{what} is over its budget ({lines} lines, {chars} characters)"
        ));
    }
    Ok(())
}

impl MemoryService {
    /// Have dreaming's verdicts asked of the judge (the session's `judge.decide`).
    pub fn with_judge(mut self, decide: Decide) -> Self {
        self.judge = Some(decide);
        self
    }

    fn claims_backend(&self) -> Result<()> {
        if self.backend.supports("claims") {
            Ok(())
        } else {
            Err(MemoryError::code(ErrorCode::UnsupportedApi))
        }
    }

    fn backend_call<T>(&self, outcome: std::result::Result<T, String>) -> Result<T> {
        outcome.map_err(|error| MemoryError::of(&error))
    }

    /// The files under `root` that `quotes` cite, as they are now, for a confirmation's evidence.
    fn evidence_of(&self, root: &Path, quotes: &[Quote]) -> JsonValue {
        JsonValue::Array(self.quoted_files_in(root, quotes))
    }

    /// The project a dream or page names (`project`: its directory), else the session's: its tags, and the
    /// directory its quotes are checked in.
    fn project_scope(&self, payload: &JsonMap) -> Result<(Vec<String>, Option<PathBuf>)> {
        match payload.get("project").and_then(JsonValue::as_str) {
            Some(path) if Path::new(path).is_absolute() => {
                let tags = vec![format!(
                    "ultron:project:{}",
                    super::directory_identity(path)
                )];
                Ok((tags, Some(PathBuf::from(path))))
            }
            Some(_) => Err(MemoryError::code(ErrorCode::InvalidInput)),
            None => Ok((self.tags("project")?, self.root.clone())),
        }
    }

    /// The scopes a dream re-checks: the project's (with its directory) and the global one (whose quotes name
    /// files of whatever project they came from, so they are not checked).
    fn dream_scopes(
        &self,
        payload: &JsonMap,
    ) -> Result<Vec<(Vec<String>, Option<PathBuf>)>> {
        let mut scopes = Vec::new();
        if let Ok((tags, root)) = self.project_scope(payload) {
            scopes.push((tags, root));
        } else if payload.contains_key("project") {
            return Err(MemoryError::code(ErrorCode::InvalidInput));
        }
        if let Ok(tags) = self.tags("global") {
            scopes.push((tags, None));
        }
        Ok(scopes)
    }

    /// The identity a page of `scope` is named by: the project's (`project`, else the session's) or the global one.
    fn page_identity(&self, scope: &str, payload: &JsonMap) -> Result<String> {
        let tag = match scope {
            "project" => self.project_scope(payload)?.0.into_iter().next(),
            _ => self.tags(scope)?.into_iter().next(),
        };
        tag.and_then(|tag| super::tag_identity(&tag))
            .ok_or(MemoryError::code(ErrorCode::UnsupportedScope))
    }
}

#[derive(Default)]
struct DreamOutcome {
    confirmed: Vec<JsonValue>,
    revised: Vec<JsonValue>,
    retracted: Vec<JsonValue>,
    conflicts: Vec<JsonValue>,
    review: Vec<JsonValue>,
    unchecked: usize,
    judged: usize,
}

impl DreamOutcome {
    fn into_json(self) -> JsonValue {
        json!({
            "confirmed": self.confirmed,
            "revised": self.revised,
            "retracted": self.retracted,
            "conflicts": self.conflicts,
            "review": self.review,
            "unchecked": self.unchecked,
            "judged": self.judged,
        })
    }
}

struct ChangedClaim {
    claim: JsonValue,
    quotes: Vec<Quote>,
    why: String,
    root: PathBuf,
}

fn collect_conflict_pairs(
    claims: &[JsonValue],
    cutoff: &str,
    pairs: &mut Vec<(JsonValue, JsonValue)>,
) {
    for newer in claims.iter().filter(|c| {
        c.at("createdAt").as_str() >= Some(cutoff) && c.at("lastConfirmedAt").is_null()
    }) {
        for older in claims {
            if older.at("createdAt").as_str() < newer.at("createdAt").as_str()
                && older.at("id") != newer.at("id")
                && situation(older).is_some()
                && situation(older) == situation(newer)
            {
                pairs.push((newer.clone(), older.clone()));
            }
        }
    }
}

fn build_evidence_state(
    claim: &JsonValue,
    quotes: &[Quote],
    root: &Path,
) -> (String, Vec<Quote>) {
    let mut state = format!(
        "Memory claim: {}\n",
        claim.at("text").as_str().unwrap_or_default()
    );
    let mut held = Vec::new();
    for quote in quotes {
        let current = super::read_quoted(&root.join(&quote.path));
        let holds = current.as_deref().is_some_and(|text| {
            super::squeezed(text).contains(&super::squeezed(&quote.quote))
        });
        state.push_str(&format!(
            "\nQuoted from {}: \"{}\"\n",
            quote.path, quote.quote
        ));
        match (&current, holds) {
            (_, true) => {
                state.push_str("The file still holds this text.\n");
                held.push(quote.clone());
            }
            (Some(text), false) => {
                let shown: String = text.chars().take(FILE_CHARS).collect();
                state.push_str(&format!("The file now reads:\n{shown}\n"));
            }
            (None, false) => state.push_str("The file is gone.\n"),
        }
    }
    (state, held)
}

fn updated_claim_metadata(claim: &JsonValue, held: &[Quote]) -> JsonValue {
    let mut metadata = claim.at("metadata").clone();
    if held.is_empty() {
        if let Some(map) = metadata.as_object_mut() {
            map.remove("ultron_quotes");
        }
    } else {
        let kept: Vec<JsonValue> = held
            .iter()
            .map(|q| json!({"path": q.path, "quote": q.quote}))
            .collect();
        metadata.set("ultron_quotes", JsonValue::Array(kept).to_string().into());
        metadata.set("ultron_evidence_class", "verified".into());
    }
    metadata
}

fn review_without_judge(
    changed: &[ChangedClaim],
    pairs: &[(JsonValue, JsonValue)],
    outcome: &mut DreamOutcome,
) {
    for item in changed {
        outcome
            .review
            .push(json!({"id": item.claim.at("id"), "why": item.why}));
    }
    for (newer, older) in pairs {
        outcome
            .review
            .push(json!({"id": newer.at("id"), "why": format!("may contradict {}", older.at("id"))}));
    }
}

fn validate_page_input(text: &str, scope: &str, topic: Option<&str>) -> Result<()> {
    if page_budget(text, topic.is_some()).is_err()
        || topic.is_some_and(|t| !crate::memory_records::is_kebab(t))
        || scope == "session"
    {
        return Err(MemoryError::code(ErrorCode::InvalidInput));
    }
    Ok(())
}

impl MemoryService {
    fn scan_dream_claim(
        &self,
        claim: &JsonValue,
        tags: &[String],
        root: Option<&Path>,
        signal: &Signal,
        outcome: &mut DreamOutcome,
        changed: &mut Vec<ChangedClaim>,
    ) -> Result<()> {
        let quotes = quotes_of(claim.at("metadata"));
        let (Some(root), false) = (root, quotes.is_empty()) else {
            outcome.unchecked += 1;
            return Ok(());
        };

        if let Some(why) = staleness(root, claim.at("metadata")) {
            changed.push(ChangedClaim {
                claim: claim.clone(),
                quotes,
                why,
                root: root.to_path_buf(),
            });
            return Ok(());
        }

        let id = claim.at("id").as_str().unwrap_or_default();
        let evidence = json!({
            "evidence": self.evidence_of(root, &quotes),
            "tags": tags.to_vec(),
        });
        self.backend_call(self.backend.confirm(id, &evidence, signal))?;
        outcome.confirmed.push(JsonValue::from(id));
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal dreaming helper passing accumulated scope state"
    )]
    fn scan_dream_scope(
        &self,
        tags: &[String],
        root: Option<&Path>,
        cutoff: &str,
        limit: usize,
        signal: &Signal,
        outcome: &mut DreamOutcome,
        changed: &mut Vec<ChangedClaim>,
        pairs: &mut Vec<(JsonValue, JsonValue)>,
    ) -> Result<()> {
        let request = json!({
            "tags": tags.to_vec(),
            "tagsMatch": "exact",
            "status": "active",
            "sort": "confirmed",
            "limit": LIST_LIMIT,
        });
        let listed = self.backend_call(self.backend.list(&request, signal))?;
        let claims: Vec<JsonValue> =
            listed.at("claims").as_array().cloned().unwrap_or_default();

        for claim in claims
            .iter()
            .filter(|c| confirmed_at(c) < cutoff)
            .take(limit)
        {
            self.scan_dream_claim(claim, tags, root, signal, outcome, changed)?;
        }

        collect_conflict_pairs(&claims, cutoff, pairs);
        Ok(())
    }

    fn judge_changed_claim(
        &self,
        judge: &Decide,
        item: ChangedClaim,
        signal: &Signal,
        outcome: &mut DreamOutcome,
    ) -> Result<()> {
        let id = item.claim.at("id").as_str().unwrap_or_default().to_string();
        let (state, held) = build_evidence_state(&item.claim, &item.quotes, &item.root);
        outcome.judged += 1;
        let verdict = judge(&state, &status_question(), "memory.evidence", signal)
            .map_err(|_| MemoryError::code(ErrorCode::OperationError))?;
        let status = settled(&verdict, "status").and_then(JsonValue::as_str);
        if status == Some("supported") {
            let metadata = updated_claim_metadata(&item.claim, &held);
            let evidence = self.evidence_of(&item.root, &held);
            let request = json!({
                "text": item.claim.at("text"),
                "metadata": metadata,
                "evidence": evidence,
                "tags": item.claim.at("tags"),
            });

            let new = self.backend_call(self.backend.supersede(&id, &request, signal))?;
            outcome.revised.push(json!({"id": id, "by": new.at("id")}));
            return Ok(());
        }

        if let Some(answer @ ("stale" | "contradicted")) = status {
            let reason = format!("dream: {answer} ({})", item.why);
            let request = json!({"state": "invalidated", "reason": reason});
            self.backend_call(self.backend.curate(&id, &request, signal))?;
            outcome.retracted.push(json!({"id": id, "reason": reason}));
            return Ok(());
        }

        outcome
            .review
            .push(json!({"id": id, "why": item.why, "verdict": verdict.at("rung")}));
        Ok(())
    }

    fn judge_conflict_pair(
        &self,
        judge: &Decide,
        newer: &JsonValue,
        older: &JsonValue,
        looked_at: &mut Vec<JsonValue>,
        signal: &Signal,
        outcome: &mut DreamOutcome,
    ) -> Result<()> {
        let state = format!(
            "Both claims apply when: {}\n\nClaim A (kept recently): {}\n\nClaim B (kept earlier): {}",
            situation(newer).unwrap_or_default(),
            newer.at("text").as_str().unwrap_or_default(),
            older.at("text").as_str().unwrap_or_default(),
        );
        outcome.judged += 1;
        let verdict = judge(&state, &contradiction_question(), "memory.conflict", signal)
            .map_err(|_| MemoryError::code(ErrorCode::OperationError))?;
        let answer = settled(&verdict, "contradict");
        if answer.is_none() {
            let why = format!("may contradict {}", older.at("id"));
            outcome.review.push(json!({
                "id": newer.at("id"),
                "why": why,
            }));
            return Ok(());
        }

        if answer == Some(&JsonValue::Bool(true)) {
            let when = situation(newer).unwrap_or_default();
            let reason = format!("dream: the claims contradict when {when}");
            let request = json!({
                "id": newer.at("id"),
                "conflictingId": older.at("id"),
                "reason": reason,
            });
            self.backend_call(self.backend.conflict(&request, signal))?;
            let entry = json!({"id": newer.at("id"), "conflictingId": older.at("id")});
            outcome.conflicts.push(entry);
        }
        if !looked_at.contains(newer.at("id")) {
            let id = newer.at("id").as_str().unwrap_or_default();
            self.backend_call(self.backend.confirm(id, &json!({}), signal))?;
            looked_at.push(newer.at("id").clone());
        }
        Ok(())
    }

    /// `memory.dream({days?, limit?})`: see the module docs. `{confirmed, revised, retracted, conflicts, review,
    /// unchecked, judged}`; ids are the backend's claim ids.
    pub fn dream(&self, payload: &JsonMap, signal: &Signal) -> Result<JsonValue> {
        self.claims_backend()?;
        let days = payload
            .get("days")
            .and_then(JsonValue::as_i64)
            .unwrap_or(DEFAULT_DAYS);
        let limit = payload
            .get("limit")
            .and_then(JsonValue::as_u64)
            .map_or(DEFAULT_LIMIT, |n| n as usize);
        let cutoff = jsrt::date::iso_string((self.clock)() - days * DAY_MS);
        let mut outcome = DreamOutcome::default();
        let mut changed = Vec::new();
        let mut pairs = Vec::new();
        for (tags, root) in self.dream_scopes(payload)? {
            self.scan_dream_scope(
                &tags,
                root.as_deref(),
                &cutoff,
                limit,
                signal,
                &mut outcome,
                &mut changed,
                &mut pairs,
            )?;
        }
        let Some(judge) = self.judge.clone() else {
            review_without_judge(&changed, &pairs, &mut outcome);
            return Ok(outcome.into_json());
        };
        for item in changed {
            self.judge_changed_claim(&judge, item, signal, &mut outcome)?;
        }
        let mut looked_at = Vec::new();
        for (newer, older) in &pairs {
            self.judge_conflict_pair(
                &judge,
                newer,
                older,
                &mut looked_at,
                signal,
                &mut outcome,
            )?;
        }
        Ok(outcome.into_json())
    }

    /// The id of the brief of `scope` (`project`: the project brief, `global`: the user's brief), or of its topic
    /// page `topic`, for the scope's `identity`.
    pub(super) fn page_id(scope: &str, identity: &str, topic: Option<&str>) -> String {
        match (scope, topic) {
            (_, Some(topic)) => format!("ultron-topic-{scope}-{identity}-{topic}"),
            ("global", None) => format!("ultron-user-{identity}"),
            _ => format!("ultron-project-{identity}"),
        }
    }

    fn pages_tag(scope: &str, identity: &str) -> String {
        format!("ultron:pages:{scope}:{identity}")
    }

    fn gate_page(&self, text: &str, scope: &str, signal: &Signal) -> Result<()> {
        let check = json!({"action": "propose", "text": text, "scope": scope});
        let decision = super::gate_decision(
            &(self.gate)(&check, signal)
                .map_err(|_| MemoryError::code(ErrorCode::OperationError))?,
            false,
        )?;
        if decision.at("action").as_str() != Some("keep") {
            return Err(MemoryError::code(ErrorCode::InvalidInput));
        }
        Ok(())
    }

    /// `memory.brief(text, scope, topic?)` (dreaming): writes the startup brief of `scope` (what opens each context
    /// as the project's or the user's brief), or its topic page `topic`, replacing the one before. Within
    /// [`page_budget`]; a text holding a secret is refused. `{id, scope, topic}`.
    pub fn write_page(&self, payload: &JsonMap, signal: &Signal) -> Result<JsonValue> {
        self.claims_backend()?;
        let text = payload
            .get("text")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let scope = super::scope_of(payload.get("scope").unwrap_or(&json!("project")))?;
        let topic = payload.get("topic").and_then(JsonValue::as_str);
        validate_page_input(text, scope, topic)?;
        self.gate_page(text, scope, signal)?;
        let identity = self.page_identity(scope, payload)?;
        let id = Self::page_id(scope, &identity, topic);
        let page_kind = if topic.is_some() { "topic" } else { "brief" };
        let mut metadata = json!({
            "ultron_source": "dream",
            "ultron_page": page_kind,
        });
        if let Some(topic) = topic {
            metadata.set("ultron_topic", topic.into());
        }
        let request = json!({
            "items": [{"content": text, "document_id": id, "tags": [Self::pages_tag(scope, &identity)],
                "update_mode": "replace", "metadata": metadata}],
            "async": false,
        });
        self.backend_call(self.backend.retain(&request, signal))?;
        Ok(json!({"id": id, "scope": scope, "topic": topic}))
    }

    /// `memory.topic(topic?, scope)`: the topic page `topic` of `scope` (`{topic, content, refreshedAt}`, null when
    /// there is none), or without a topic the names of the scope's topic pages.
    pub fn topic(&self, payload: &JsonMap, signal: &Signal) -> Result<JsonValue> {
        self.claims_backend()?;
        let scope = super::scope_of(payload.get("scope").unwrap_or(&json!("project")))?;
        let identity = self.page_identity(scope, payload)?;

        if let Some(topic) = payload.get("topic").and_then(JsonValue::as_str) {
            let id = Self::page_id(scope, &identity, Some(topic));
            let page = self.backend_call(self.backend.mental_model(&id, signal))?;
            let Some(content) = page.at("content").as_str() else {
                return Ok(JsonValue::Null);
            };
            return Ok(json!({
                "topic": topic,
                "content": content,
                "refreshedAt": page.at("last_refreshed_at"),
            }));
        }

        let request = json!({
            "tags": [Self::pages_tag(scope, &identity)],
            "tagsMatch": "exact",
            "status": "active",
            "limit": LIST_LIMIT,
        });
        let listed = self.backend_call(self.backend.list(&request, signal))?;
        let topics: Vec<JsonValue> = listed
            .at("claims")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|claim| claim.at("metadata").at("ultron_topic").as_str())
            .map(JsonValue::from)
            .collect();
        Ok(JsonValue::Array(topics))
    }
}

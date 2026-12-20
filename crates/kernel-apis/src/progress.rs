//! `progress.*` (port of `ultron/progress.ts`): evidence-based progress receipts and reassessment. Progress is
//! inferred only from recorded evidence and task state; reassessment never raises a budget, and a completion claim
//! is verified only by a verifier task the host ran that returned `passed: true`. The document is
//! `{version: 1, receipts, decisions}`; a verifier still pending when the owner ended is settled as unverified on load.

use crate::store::read_versioned;
use crate::util::JsonExt;
use crate::{ApiModule, Request, TaskHost};
use kernel::store::DocumentStore;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

const DEFAULT_STALL_AFTER_MS: i64 = 10 * 60 * 1000;
const DEFAULT_MAX_RECEIPTS: usize = 256;
const MAX_EVIDENCE: usize = 32;
const MAX_METRICS: usize = 32;
const MAX_SUMMARY: usize = 4096;
const MAX_REF: usize = 1024;
const DURABILITY_ERROR: &str = "Progress store durability is uncertain; reopen the owner";
const TERMINAL: &[&str] = &["completed", "failed", "cancelled", "interrupted"];
const CLASSIFICATIONS: &[&str] = &["progressing", "busy", "stalled", "finished"];
const CLAIM_DECISIONS: &[&str] = &["pending", "verified", "unverified", "rejected"];

fn task_id_field(value: Option<&JsonValue>) -> Result<String, String> {
    match value.and_then(JsonValue::as_str) {
        Some(text) if !jsrt::string::trim(text).is_empty() => Ok(text.to_string()),
        _ => Err("task_id must be a nonempty string".into()),
    }
}

fn plain_object<'a>(value: &'a JsonValue, name: &str) -> Result<&'a JsonMap, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{name} must be a JSON object"))
}

/// `/^[a-z][a-z0-9_.-]{0,63}$/`
fn valid_kind(kind: &str) -> bool {
    let bytes = kind.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(b))
}

fn valid_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn parse_optional_sha256(index: usize, entry: &JsonMap) -> Result<Option<String>, String> {
    match entry.get("sha256").filter(|sha| !sha.is_null()) {
        None => Ok(None),
        Some(sha) => sha
            .as_str()
            .filter(|sha| valid_sha256(sha))
            .map(|sha| Some(sha.to_string()))
            .ok_or_else(|| {
                format!("evidence[{index}].sha256 must be a lowercase SHA-256 hex string")
            }),
    }
}

fn parse_evidence_entry(index: usize, item: &JsonValue) -> Result<JsonValue, String> {
    let entry = plain_object(item, &format!("evidence[{index}]"))?;
    jsrt::payload::fields(entry, &["kind", "ref", "sha256"])?;
    let kind = entry
        .get("kind")
        .and_then(JsonValue::as_str)
        .filter(|kind| valid_kind(kind))
        .ok_or_else(|| {
            format!("evidence[{index}].kind must be a short lowercase identifier")
        })?;
    let reference = entry
        .get("ref")
        .and_then(JsonValue::as_str)
        .filter(|r| !jsrt::string::trim(r).is_empty() && jsrt::utf16::len(r) <= MAX_REF)
        .ok_or_else(|| {
            format!(
                "evidence[{index}].ref must be a nonempty string of at most {MAX_REF} characters"
            )
        })?;
    match parse_optional_sha256(index, entry)? {
        Some(sha) => Ok(json!({"kind": kind, "ref": reference, "sha256": sha})),
        None => Ok(json!({"kind": kind, "ref": reference})),
    }
}

fn evidence_list(value: Option<&JsonValue>) -> Result<Vec<JsonValue>, String> {
    let items = value
        .and_then(JsonValue::as_array)
        .filter(|items| !items.is_empty() && items.len() <= MAX_EVIDENCE)
        .ok_or_else(|| format!("evidence must be a list of 1 to {MAX_EVIDENCE} entries"))?;
    items
        .iter()
        .enumerate()
        .map(|(index, item)| parse_evidence_entry(index, item))
        .collect()
}

fn metrics_field(value: Option<&JsonValue>) -> Result<Option<JsonValue>, String> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let metrics = plain_object(value, "metrics")?;
    if metrics.len() > MAX_METRICS {
        return Err(format!("metrics may hold at most {MAX_METRICS} entries"));
    }
    for (key, metric) in metrics {
        let length = jsrt::utf16::len(key);
        if length == 0 || length > 64 {
            return Err("metric names must be 1 to 64 characters".into());
        }
        if !metric.is_number() {
            return Err(format!("metric {key} must be a finite number"));
        }
    }
    Ok(Some(value.clone()))
}

fn evidence_key(entry: &JsonValue) -> String {
    format!(
        "{}:{}",
        entry.at("kind").as_str().unwrap_or(""),
        entry.at("ref").as_str().unwrap_or("")
    )
}

fn nonempty_text(value: Option<&JsonValue>) -> bool {
    value
        .and_then(JsonValue::as_str)
        .is_some_and(|text| !text.is_empty())
}

fn text_or_null(value: Option<&JsonValue>) -> bool {
    value.is_some_and(|value| {
        value.is_null() || value.as_str().is_some_and(|text| !text.is_empty())
    })
}

fn strings(value: Option<&JsonValue>) -> bool {
    value
        .and_then(JsonValue::as_array)
        .is_some_and(|items| items.iter().all(JsonValue::is_string))
}

fn exact(map: &JsonMap, keys: &[&str]) -> bool {
    map.keys().all(|key| keys.contains(&key.as_str()))
}

fn valid_receipt_evidence(value: Option<&JsonValue>) -> bool {
    value.and_then(JsonValue::as_array).is_some_and(|items| {
        items.iter().all(|e| {
            e.as_object().is_some_and(|e| {
                exact(e, &["kind", "ref", "sha256"])
                    && e.get("kind").is_some_and(JsonValue::is_string)
                    && e.get("ref").is_some_and(JsonValue::is_string)
                    && e.get("sha256").is_none_or(JsonValue::is_string)
            })
        })
    })
}

fn valid_receipt(receipt: &JsonValue) -> bool {
    let Some(r) = receipt.as_object() else {
        return false;
    };
    exact(
        r,
        &[
            "id",
            "task_id",
            "reporter_task_id",
            "at",
            "summary",
            "evidence",
            "metrics",
            "new_evidence",
        ],
    ) && nonempty_text(r.get("id"))
        && nonempty_text(r.get("task_id"))
        && text_or_null(r.get("reporter_task_id"))
        && r.get("at").is_some_and(JsonValue::is_number)
        && r.get("summary").is_some_and(JsonValue::is_string)
        && valid_receipt_evidence(r.get("evidence"))
        && r.get("metrics").is_none_or(|m| {
            m.as_object()
                .is_some_and(|m| m.values().all(JsonValue::is_number))
        })
        && strings(r.get("new_evidence"))
}

fn valid_assessment(value: Option<&JsonValue>) -> bool {
    value.and_then(JsonValue::as_object).is_some_and(|a| {
        exact(a, &["classification", "reasons", "receipts"])
            && a.get("classification")
                .and_then(JsonValue::as_str)
                .is_some_and(|c| CLASSIFICATIONS.contains(&c))
            && strings(a.get("reasons"))
            && strings(a.get("receipts"))
    })
}

fn valid_budget(value: Option<&JsonValue>) -> bool {
    value.is_none_or(|b| {
        b.as_object().is_some_and(|b| {
            exact(b, &["requested", "decision", "reason"])
                && b.contains_key("requested")
                && b.get("decision") == Some(&json!("denied"))
                && b.get("reason").is_some_and(JsonValue::is_string)
        })
    })
}

fn valid_claim(value: Option<&JsonValue>) -> bool {
    let Some(value) = value else {
        return true;
    };
    let Some(claim) = value.as_object() else {
        return false;
    };
    let keys = [
        "claim",
        "decision",
        "reason",
        "verifier",
        "verifier_task_id",
        "verifier_status",
    ];
    let valid_decision = claim
        .get("decision")
        .and_then(JsonValue::as_str)
        .is_some_and(|decision| CLAIM_DECISIONS.contains(&decision));
    let valid_optional_strings = ["verifier", "verifier_task_id", "verifier_status"]
        .iter()
        .all(|key| claim.get(key).is_none_or(JsonValue::is_string));
    exact(claim, &keys)
        && claim.get("claim") == Some(&json!("complete"))
        && valid_decision
        && claim.get("reason").is_some_and(JsonValue::is_string)
        && valid_optional_strings
}

fn valid_decision(decision: &JsonValue) -> bool {
    let Some(d) = decision.as_object() else {
        return false;
    };
    exact(
        d,
        &[
            "id",
            "task_id",
            "requester_task_id",
            "at",
            "assessment",
            "budget",
            "claim",
        ],
    ) && nonempty_text(d.get("id"))
        && nonempty_text(d.get("task_id"))
        && text_or_null(d.get("requester_task_id"))
        && d.get("at").is_some_and(JsonValue::is_number)
        && valid_assessment(d.get("assessment"))
        && valid_budget(d.get("budget"))
        && valid_claim(d.get("claim"))
}

fn valid_document(document: &JsonValue) -> bool {
    document.as_object().is_some_and(|d| {
        exact(d, &["version", "receipts", "decisions"])
            && d.get("version") == Some(&json!(1))
            && d.get("receipts")
                .and_then(JsonValue::as_array)
                .is_some_and(|r| r.iter().all(valid_receipt))
            && d.get("decisions")
                .and_then(JsonValue::as_array)
                .is_some_and(|r| r.iter().all(valid_decision))
    })
}

struct State {
    document: JsonValue,
    /// The outcome of the first load, kept like TS keeps its loading promise.
    loaded: Option<Result<(), String>>,
    broken: bool,
}

pub struct ProgressModule {
    store: Arc<dyn DocumentStore>,
    stall_after_ms: i64,
    max_receipts: usize,
    state: Mutex<State>,
}

fn is_pending_claim(decision: &JsonValue) -> bool {
    decision.at("claim").at("decision").as_str() == Some("pending")
}

fn settle_pending_decision(mut decision: JsonValue) -> JsonValue {
    if is_pending_claim(&decision)
        && let Some(claim) = decision.get_mut("claim")
    {
        claim.set("decision", "unverified".into());
        claim.set("reason", "Owner ended before the verifier returned".into());
    }
    decision
}

fn novel_evidence_reason(receipt: &JsonValue) -> JsonValue {
    let keys: Vec<&str> = receipt
        .at("new_evidence")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(JsonValue::as_str)
        .collect();
    let id = receipt.at("id").as_str().unwrap_or("");
    JsonValue::from(format!(
        "Receipt {id} added new or changed evidence: {}",
        keys.join(", ")
    ))
}

impl ProgressModule {
    pub fn new(store: Arc<dyn DocumentStore>) -> Self {
        Self::with_limits(store, DEFAULT_STALL_AFTER_MS, DEFAULT_MAX_RECEIPTS)
    }

    /// `stallAfterMs` and `maxReceiptsPerTask`.
    pub fn with_limits(
        store: Arc<dyn DocumentStore>,
        stall_after_ms: i64,
        max_receipts: usize,
    ) -> Self {
        Self {
            store,
            stall_after_ms,
            max_receipts,
            state: Mutex::new(State {
                document: json!({"version": 1, "receipts": [], "decisions": []}),
                loaded: None,
                broken: false,
            }),
        }
    }

    fn write(&self, state: &mut State, next: JsonValue) -> Result<(), String> {
        if self.store.write(&next).is_err() {
            state.broken = true;
            return Err(DURABILITY_ERROR.into());
        }
        state.document = next;
        Ok(())
    }

    fn load(&self, state: &mut State) -> Result<(), String> {
        let raw = self.store.read()?;
        let Some(saved) = read_versioned("ultron.module/progress", raw, "version")? else {
            return Ok(());
        };
        if !valid_document(&saved) {
            return Err("Invalid progress document".into());
        }

        let decisions = saved
            .at("decisions")
            .as_array()
            .cloned()
            .unwrap_or_default();
        if !decisions.iter().any(is_pending_claim) {
            state.document = saved;
            return Ok(());
        }

        let settled: Vec<JsonValue> = decisions
            .into_iter()
            .map(settle_pending_decision)
            .collect();
        let mut next = saved;
        next.set("decisions", settled.into());
        self.write(state, next)
    }

    /// Runs `change` on the loaded document, one at a time (TS `enqueue`).
    fn enqueue<T>(
        &self,
        change: impl FnOnce(&mut State) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut state = jsrt::sync::lock(&self.state);
        if state.broken {
            return Err(DURABILITY_ERROR.into());
        }
        if state.loaded.is_none() {
            let outcome = self.load(&mut state);
            state.loaded = Some(outcome);
        }
        state.loaded.clone().expect("loaded")?;
        if state.broken {
            return Err(DURABILITY_ERROR.into());
        }
        change(&mut state)
    }

    fn find_task(
        host: &dyn TaskHost,
        task_id: &str,
    ) -> Result<(JsonValue, Vec<JsonValue>), String> {
        let all = host.tasks()?;
        let task = all
            .iter()
            .find(|task| task.at("id").as_str() == Some(task_id))
            .cloned()
            .ok_or("Unknown Ultron task")?;
        Ok((task, all))
    }

    /// The caller itself, the root agent, or any ancestor of the task may inspect and reassess it.
    fn owner_or_ancestor(
        caller: Option<&str>,
        task: &JsonValue,
        all: &[JsonValue],
    ) -> Result<(), String> {
        let Some(caller) = caller else {
            return Ok(());
        };
        if task.at("id").as_str() == Some(caller) {
            return Ok(());
        }
        let mut seen = std::collections::HashSet::new();
        let mut parent = task.at("parentId").as_str().map(str::to_string);
        while let Some(id) = parent {
            if id == caller {
                return Ok(());
            }
            if !seen.insert(id.clone()) {
                break;
            }
            parent = all
                .iter()
                .find(|candidate| candidate.at("id").as_str() == Some(id.as_str()))
                .and_then(|candidate| {
                    candidate.at("parentId").as_str().map(str::to_string)
                });
        }
        Err("Caller may only access its own progress or that of its descendants".into())
    }

    fn receipts_of(document: &JsonValue, task_id: &str) -> Vec<JsonValue> {
        document
            .at("receipts")
            .as_array()
            .into_iter()
            .flatten()
            .filter(|receipt| receipt.at("task_id").as_str() == Some(task_id))
            .cloned()
            .collect()
    }

    fn assess(&self, document: &JsonValue, task: &JsonValue, now: i64) -> JsonValue {
        let task_id = task.at("id").as_str().unwrap_or_default();
        let task_state = task.at("state").as_str().unwrap_or_default();
        let receipts = Self::receipts_of(document, task_id);
        let ids = |items: &[&JsonValue]| -> Vec<JsonValue> {
            items.iter().map(|r| r.at("id").clone()).collect()
        };
        let mut out = json!({
            "task_id": task_id,
            "task_state": task.at("state"),
            "stall_after_ms": self.stall_after_ms,
            "assessed_at": now,
            "verification": "unverified",
        });
        let all: Vec<&JsonValue> = receipts.iter().collect();
        if TERMINAL.contains(&task_state) {
            out.set("classification", "finished".into());
            let result = task.get("result").filter(|result| !result.is_null());
            if let Some(result) = result {
                out.set("result_status", result.at("status").clone());
            }
            let with = result.map_or_else(Default::default, |result| {
                format!(
                    " with result {}",
                    result.at("status").as_str().unwrap_or("")
                )
            });
            out.set("reasons", json!([
                format!("Task is {task_state}{with}"),
                "A terminal state is not verification; only a passing verifier can verify completion",
            ]));
            out.set("receipts", JsonValue::Array(ids(&all)));
            return out;
        }
        let at = |receipt: &JsonValue| receipt.at("at").as_i64().unwrap_or(0);
        let recent: Vec<&JsonValue> = receipts
            .iter()
            .filter(|receipt| now - at(receipt) <= self.stall_after_ms)
            .collect();
        if recent.is_empty() {
            let last = receipts.last();
            out.set("classification", "stalled".into());
            let reason = match last {
                None => format!("Task is {task_state} and has never reported progress"),
                Some(last) => format!(
                    "Task is {task_state} and its last receipt is {}ms old, beyond the {}ms window",
                    now - at(last),
                    self.stall_after_ms
                ),
            };
            out.set("reasons", json!([reason]));
            out.set(
                "receipts",
                json!(last.map_or_else(Default::default, |last| vec![last.at("id").clone()])),
            );
            return out;
        }
        let novel: Vec<&JsonValue> = recent
            .iter()
            .copied()
            .filter(|receipt| {
                receipt
                    .at("new_evidence")
                    .as_array()
                    .is_some_and(|n| !n.is_empty())
            })
            .collect();
        if !novel.is_empty() {
            let reasons: Vec<JsonValue> = novel
                .iter()
                .map(|receipt| novel_evidence_reason(receipt))
                .collect();
            out.set("classification", "progressing".into());
            out.set("reasons", reasons.into());
            out.set("receipts", JsonValue::Array(ids(&novel)));
            return out;
        }
        out.set("classification", "busy".into());
        out.set("reasons", json!([format!(
            "{} receipt(s) within {}ms repeated previously seen evidence; activity is not progress",
            recent.len(),
            self.stall_after_ms
        )]));
        out.set("receipts", JsonValue::Array(ids(&recent)));
        out
    }

    fn report(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        let input = parse_report_input(request)?;
        let caller = request.caller_task;
        let (task, _) = Self::find_task(request.host, &input.task_id)?;
        if task.at("id") != &caller.map_or(JsonValue::Null, JsonValue::from)
            && task.at("parentId").as_str() != caller
        {
            return Err(
                "Caller may only report progress for itself or its direct children".into(),
            );
        }
        self.enqueue(|state| {
            let previous = Self::receipts_of(&state.document, &input.task_id);
            if previous.len() >= self.max_receipts {
                return Err(format!(
                    "Task {} already has the maximum of {} progress receipts",
                    input.task_id, self.max_receipts
                ));
            }
            let fresh = compute_fresh_evidence(&previous, &input.evidence);
            let mut receipt = json!({
                "id": format!("progress-receipt-{}", jsrt::random::uuid_v4()),
                "task_id": input.task_id,
                "reporter_task_id": caller,
                "at": request.host.now(),
                "summary": input.summary,
                "evidence": input.evidence,
            });
            if let Some(metrics) = input.metrics {
                receipt.set("metrics", metrics);
            }
            receipt.set("new_evidence", json!(fresh));
            let mut next = state.document.clone();
            if let Some(JsonValue::Array(receipts)) = next.get_mut("receipts") {
                receipts.push(receipt.clone());
            }
            self.write(state, next)?;
            Ok(receipt)
        })
    }

    fn record_decision(&self, decision: &JsonValue) -> Result<(), String> {
        self.enqueue(|state| {
            let mut next = state.document.clone();
            if let Some(JsonValue::Array(decisions)) = next.get_mut("decisions") {
                decisions.push(decision.clone());
            }
            self.write(state, next)
        })
    }

    fn verify(
        request: &Request<'_>,
        task: &JsonValue,
        verifier: &str,
        input: JsonValue,
        caller: Option<&str>,
    ) -> JsonValue {
        let host = request.host;
        let mut claim = json!({"claim": "complete", "verifier": verifier});
        let spawned = host.spawn(&json!({"definition": verifier, "input": input}), caller);
        let verifier_task_id = match spawned {
            Ok(task) => task.at("id").as_str().unwrap_or_default().to_string(),
            Err(error) => {
                claim.set("decision", "unverified".into());
                claim.set(
                    "reason",
                    format!("Verifier could not be started: {error}").into(),
                );
                return claim;
            }
        };
        claim.set("verifier_task_id", verifier_task_id.clone().into());
        let result = match host.result(&verifier_task_id) {
            Ok(result) => result,
            Err(error) => {
                claim.set("decision", "unverified".into());
                claim.set(
                    "reason",
                    format!("Verifier result is unavailable: {error}").into(),
                );
                return claim;
            }
        };
        let status = result.at("status").as_str().unwrap_or_default().to_string();
        claim.set("verifier_status", status.clone().into());

        if status != "succeeded" {
            let error = result
                .at("error")
                .as_str()
                .filter(|e| !e.is_empty())
                .map_or_else(Default::default, |e| format!(": {e}"));
            claim.set("decision", "unverified".into());
            claim.set("reason", format!("Verifier {status}{error}").into());
            return claim;
        }

        let passed = result
            .get("value")
            .and_then(JsonValue::as_object)
            .and_then(|v| v.get("passed"));
        let (decision, reason) = match passed {
            Some(JsonValue::Bool(true)) => (
                "verified",
                format!(
                    "Verifier {verifier} passed for task {}",
                    task.at("id").as_str().unwrap_or("")
                ),
            ),
            Some(JsonValue::Bool(false)) => {
                ("unverified", format!("Verifier {verifier} did not pass"))
            }
            _ => (
                "unverified",
                "Verifier output has no boolean passed field".to_string(),
            ),
        };
        claim.set("decision", decision.into());
        claim.set("reason", reason.into());
        claim
    }

    fn build_verifier_input(
        &self,
        task_id: &str,
        task: &JsonValue,
        verifier_input: Option<&JsonValue>,
    ) -> JsonValue {
        if let Some(input) = verifier_input {
            return input.clone();
        }
        let evidence: Vec<JsonValue> = {
            let state = jsrt::sync::lock(&self.state);
            Self::receipts_of(&state.document, task_id)
                .iter()
                .flat_map(|receipt| {
                    receipt
                        .at("evidence")
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                })
                .collect()
        };
        let result = task
            .at("result")
            .get("value")
            .cloned()
            .unwrap_or(JsonValue::Null);
        json!({"task_id": task_id, "result": result, "evidence": evidence})
    }

    fn settle_verified_claim(
        &self,
        id: JsonValue,
        outcome: JsonValue,
    ) -> Result<JsonValue, String> {
        self.enqueue(|state| {
            let mut next = state.document.clone();
            let mut updated = JsonValue::Null;
            if let Some(JsonValue::Array(decisions)) = next.get_mut("decisions") {
                for decision in decisions.iter_mut().filter(|d| d.at("id") == &id) {
                    decision.set("claim", outcome.clone());
                    updated = decision.clone();
                }
            }
            self.write(state, next)?;
            Ok(updated)
        })
    }

    fn reassess_claim(
        &self,
        request: &Request<'_>,
        task: &JsonValue,
        input: &ReassessInput<'_>,
        mut decision: JsonValue,
    ) -> Result<JsonValue, String> {
        let state = task.at("state").as_str().unwrap_or_default();
        if state != "completed"
            || task.at("result").at("status").as_str() != Some("succeeded")
        {
            decision.set("claim", json!({
                "claim": "complete",
                "decision": "rejected",
                "reason": format!("Task is {state}; only a succeeded task can be claimed complete"),
            }));
            self.record_decision(&decision)?;
            return Ok(decision);
        }
        let Some(verifier) = input.verifier else {
            decision.set("claim", json!({
                "claim": "complete",
                "decision": "unverified",
                "reason": "No verifier was named; a task result alone is not verification",
            }));
            self.record_decision(&decision)?;
            return Ok(decision);
        };
        decision.set(
            "claim",
            json!({
                "claim": "complete",
                "decision": "pending",
                "reason": "Verifier running",
                "verifier": verifier,
            }),
        );
        self.record_decision(&decision)?;
        let verifier_input =
            self.build_verifier_input(&input.task_id, task, input.verifier_input);
        let outcome =
            Self::verify(request, task, verifier, verifier_input, request.caller_task);
        self.settle_verified_claim(decision.at("id").clone(), outcome)
    }

    fn reassess(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        let input = parse_reassess_input(request)?;
        let caller = request.caller_task;
        let (task, all) = Self::find_task(request.host, &input.task_id)?;
        Self::owner_or_ancestor(caller, &task, &all)?;
        let assessment = self
            .enqueue(|state| Ok(self.assess(&state.document, &task, request.host.now())))?;
        let mut decision = json!({
            "id": format!("progress-decision-{}", jsrt::random::uuid_v4()),
            "task_id": input.task_id,
            "requester_task_id": caller,
            "at": request.host.now(),
            "assessment": {
                "classification": assessment.at("classification"),
                "reasons": assessment.at("reasons"),
                "receipts": assessment.at("receipts"),
            },
        });
        if let Some(extend) = input.extend.filter(|e| **e != JsonValue::Bool(false)) {
            decision.set("budget", json!({
                "requested": extend,
                "decision": "denied",
                "reason": "Budgets are fixed at admission; progress reassessment cannot extend them",
            }));
        }
        if !input.claim {
            self.record_decision(&decision)?;
            return Ok(decision);
        }
        self.reassess_claim(request, &task, &input, decision)
    }

    fn history(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        kernel::ops::fields(request.kind, request.payload)?;
        let task_id = task_id_field(request.payload.get("task_id"))?;
        let (task, all) = Self::find_task(request.host, &task_id)?;
        Self::owner_or_ancestor(request.caller_task, &task, &all)?;
        self.enqueue(|state| {
            let decisions: Vec<JsonValue> = state
                .document
                .at("decisions")
                .as_array()
                .into_iter()
                .flatten()
                .filter(|decision| {
                    decision.at("task_id").as_str() == Some(task_id.as_str())
                })
                .cloned()
                .collect();
            Ok(json!({
                "task_id": task_id,
                "receipts": Self::receipts_of(&state.document, &task_id),
                "decisions": decisions,
            }))
        })
    }

    fn assess_request(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        kernel::ops::fields(request.kind, request.payload)?;
        let task_id = task_id_field(request.payload.get("task_id"))?;
        let (task, all) = Self::find_task(request.host, &task_id)?;
        Self::owner_or_ancestor(request.caller_task, &task, &all)?;
        self.enqueue(|state| Ok(self.assess(&state.document, &task, request.host.now())))
    }

    /// The stored document (loading it first).
    pub fn document(&self) -> Result<JsonValue, String> {
        self.enqueue(|state| Ok(state.document.clone()))
    }
}

struct ReassessInput<'a> {
    task_id: String,
    extend: Option<&'a JsonValue>,
    claim: bool,
    verifier: Option<&'a str>,
    verifier_input: Option<&'a JsonValue>,
}

struct ReportInput<'a> {
    task_id: String,
    summary: &'a str,
    evidence: Vec<JsonValue>,
    metrics: Option<JsonValue>,
}

fn parse_report_input<'a>(request: &'a Request<'_>) -> Result<ReportInput<'a>, String> {
    let payload = request.payload;
    kernel::ops::fields(request.kind, payload)?;
    let task_id = match payload.get("task_id").filter(|value| !value.is_null()) {
        None => request.caller_task.map(str::to_string),
        value => Some(task_id_field(value)?),
    };
    let task_id = task_id.ok_or("The root agent must name the task_id it reports for")?;
    let summary = payload
        .get("summary")
        .and_then(JsonValue::as_str)
        .filter(|s| !jsrt::string::trim(s).is_empty() && jsrt::utf16::len(s) <= MAX_SUMMARY)
        .ok_or_else(|| {
            format!("summary must be a nonempty string of at most {MAX_SUMMARY} characters")
        })?;
    let evidence = evidence_list(payload.get("evidence"))?;
    let metrics = metrics_field(payload.get("metrics"))?;
    Ok(ReportInput {
        task_id,
        summary,
        evidence,
        metrics,
    })
}

fn compute_fresh_evidence(previous: &[JsonValue], evidence: &[JsonValue]) -> Vec<String> {
    let mut known: Vec<(String, Option<String>)> = Vec::new();
    for receipt in previous {
        for entry in receipt.at("evidence").as_array().into_iter().flatten() {
            let key = evidence_key(entry);
            let sha = entry.at("sha256").as_str().map(str::to_string);
            match known.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = sha.or(slot.1.take()),
                None => known.push((key, sha)),
            }
        }
    }
    let mut fresh: Vec<String> = Vec::new();
    for entry in evidence {
        let key = evidence_key(entry);
        let seen = known.iter().find(|(k, _)| *k == key);
        let changed = entry
            .at("sha256")
            .as_str()
            .is_some_and(|sha| seen.and_then(|(_, known)| known.as_deref()) != Some(sha));
        if (seen.is_none() || changed) && !fresh.contains(&key) {
            fresh.push(key);
        }
    }
    fresh
}

fn parse_reassess_input<'a>(request: &'a Request<'_>) -> Result<ReassessInput<'a>, String> {
    let payload = request.payload;
    kernel::ops::fields(request.kind, payload)?;
    let task_id = task_id_field(payload.get("task_id"))?;
    let present = |key: &str| payload.get(key).filter(|value| !value.is_null());
    let extend = present("extend_budget");
    if extend.is_some_and(|e| !e.is_boolean() && !e.is_object()) {
        return Err("extend_budget must be a boolean or a JSON object".into());
    }
    let claim = present("claim");
    if claim.is_some_and(|c| c.as_str() != Some("complete")) {
        return Err("claim must be \"complete\"".into());
    }
    let verifier = present("verifier");
    if verifier.is_some_and(|v| !v.as_str().is_some_and(crate::util::valid_definition)) {
        return Err("verifier must be id@version".into());
    }
    let verifier = verifier.and_then(JsonValue::as_str);
    let verifier_input = present("verifier_input");
    if (verifier.is_some() || verifier_input.is_some()) && claim.is_none() {
        return Err("verifier and verifier_input require claim".into());
    }
    Ok(ReassessInput {
        task_id,
        extend,
        claim: claim.is_some(),
        verifier,
        verifier_input,
    })
}

impl ApiModule for ProgressModule {
    fn prefixes(&self) -> &[&str] {
        &["progress."]
    }

    fn start(&self, _host: &dyn TaskHost) -> Result<(), String> {
        self.enqueue(|_| Ok(()))
    }

    fn handle(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        match request.kind {
            "progress.report" => self.report(request),
            "progress.assess" => self.assess_request(request),
            "progress.reassess" => self.reassess(request),
            "progress.history" => self.history(request),
            other => Err(format!("Unknown progress request: {other}")),
        }
    }
}

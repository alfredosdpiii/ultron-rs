//! Contracts for persistent children: `rlm.spawn(brief, name=..., keep=True, role=, contract=, hop=)`.
//! A kept child answers more than once (its brief, then each `rlm.ask`), so each answer is held to its contract as a
//! one-shot child's end is (`delegation::spawn_contract::enforce`): `returns` against its latest `rlm.finish`
//! verdict, the host's checks in the session's working directory under the session's sandbox, and the hop (a
//! `{"retry": N}` asks the child again with its failures, a `{"review": brief}` spawns a reviewer subagent).
//!
//! - The first answer is checked when `rlm.collect` / `rlm.results` first report it; that checked result is kept and
//!   reported from then on. Each `rlm.ask` answer is checked when it arrives.
//! - Workspace checks compare against the child's start: its metadata snapshot in this process, else the Git
//!   baseline kept with the contract (`delegation::git_baseline`), so they work after a restart too; with neither
//!   they fail closed. Changes are cumulative since the spawn.
//! - A kept child records its verdict with `rlm.finish` as a one-shot child does; each question starts it afresh,
//!   with the same bound on rejected finishes (`MAX_VERDICT_REJECTIONS`, the same messages).
//! - Its answers share one attempt limit, as a one-shot child's runs do: each failed check run is an
//!   attempt, a `{"retry": N}` hop allows N + 1 of them in all (any other hop one), and a retry runs only while
//!   attempts are left. Once they are used up the last failure is final: every later answer reports it
//!   (`contract_failed`) without re-running the checks, and `rlm.finish` says the limit is reached.
//! - The contract, baseline, latest verdict, checked first answer, failed attempts and final failure are the session
//!   value `ultron.kept-contracts` / `<child id>` (Rust-only), so they survive a restart with the child.

use crate::json_ext::JsonExt;
use crate::compose::Stack;
use crate::durable_store::lock as lock_session;
use crate::subagents::DurableChildren;
use delegation::git_baseline::GitBaseline;
use delegation::spawn_contract::{CheckPlace, Enforcer, SPAWN_KEYS, SpawnContract, enforce_after};
use delegation::verdict::MAX_VERDICT_REJECTIONS;
use delegation::workspace::{WorkspaceSnapshot, diff_snapshots, snapshot_workspace};
use jsrt::sync;
use kernel::Signal;
use ultron_json::{JsonMap as Map, JsonValue as Value};
use session_journal::Write;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

/// Where the session keeps each kept child's contract.
pub const KEPT_CONTRACTS_NAMESPACE: &str = "ultron.kept-contracts";

/// Serves a request for the calling lane: `(kind, payload)` -> its answer (the durable runtime's host operations).
pub type Serve<'a> = &'a dyn Fn(&str, &Map) -> Result<Value, String>;

pub struct KeptContracts {
    children: Arc<DurableChildren>,
    stack: Weak<Stack>,
    /// The metadata snapshot of each kept child's start taken in this process.
    before: Mutex<HashMap<String, WorkspaceSnapshot>>,
    /// One answer is checked at a time (checks run commands in the shared working directory).
    checking: Mutex<()>,
}

/// `rlm.finish` once a kept child's attempts are used up: the limit, and that its verdict stands.
fn final_error(contract: &SpawnContract) -> String {
    let limit = contract.hop.attempts();
    format!(
        "rlm.finish: this contract's attempts are used up ({limit} of {limit}, hop {}); its verdict is final: contract_failed. Answer in your reply; the host no longer re-runs the checks.",
        contract.hop.describe()
    )
}

fn count(kept: &Value, key: &str) -> u32 {
    kept.at(key).as_u64().map_or(0, |n| n.min(u64::from(u32::MAX)) as u32)
}

impl KeptContracts {
    pub fn new(children: Arc<DurableChildren>, stack: Weak<Stack>) -> KeptContracts {
        KeptContracts {
            children,
            stack,
            before: Mutex::new(HashMap::new()),
            checking: Mutex::new(()),
        }
    }

    fn kept(&self, id: &str) -> Option<Value> {
        let session = self.children.session()?;
        lock_session(&session).value(KEPT_CONTRACTS_NAMESPACE, id).cloned()
    }

    fn keep(&self, id: &str, value: Value) -> Result<(), String> {
        let session = self.children.session().ok_or("The session is not open")?;
        lock_session(&session)
            .commit(&[Write::set(KEPT_CONTRACTS_NAMESPACE, id, value)])
            .map(drop)
    }

    /// A persistent spawn: one naming a contract is checked, its brief led by the role and checks, and its contract
    /// kept (with the workspace's start) once the child exists. `None`: no contract, served as before.
    pub fn spawn(&self, payload: &Map, serve: Serve<'_>) -> Option<Result<Value, String>> {
        let kwargs = payload.get("kwargs").and_then(Value::as_object)?;
        let contract = match SpawnContract::parse(kwargs) {
            Ok(Some(contract)) => contract,
            Ok(None) => return None,
            Err(error) => return Some(Err(error)),
        };
        Some(self.spawn_with(payload, kwargs, &contract, serve))
    }

    fn spawn_with(
        &self,
        payload: &Map,
        kwargs: &Map,
        contract: &SpawnContract,
        serve: Serve<'_>,
    ) -> Result<Value, String> {
        let stack = self.stack.upgrade().ok_or("The session is closed")?;
        let cwd = stack.config().cwd.clone();
        let (baseline, before) = match contract.needs_baseline() {
            true => (
                GitBaseline::capture(&cwd, &stack.config().child_env()),
                Some(snapshot_workspace(&cwd)),
            ),
            false => (None, None),
        };
        let mut payload = payload.clone();
        let brief = payload.get("prompt").and_then(Value::as_str).unwrap_or_default();
        payload.insert("prompt".into(), json!(contract.prompt(brief)));
        let mut options = kwargs.clone();
        for key in SPAWN_KEYS {
            options.remove(key);
        }
        payload.insert("kwargs".into(), Value::Object(options));
        let handle = serve("rlm.spawn", &payload)?;
        let id = handle.at("rlm_child_id").as_str().unwrap_or_default().to_string();
        let mut kept = json!({ "contract": contract.describe(), "verdict": null, "first": null });
        if let Some(baseline) = &baseline {
            kept.set("baseline", baseline.describe());
        }
        self.keep(&id, kept)?;
        if let Some(before) = before {
            sync::lock(&self.before).insert(id, before);
        }
        Ok(handle)
    }

    /// `rlm.finish` from a kept child's lane: its verdict, held to `returns`, recorded for its answer's check.
    /// `None` when `lane` is not a kept child with a contract.
    pub fn finish(&self, lane: &str, payload: &Map) -> Option<Result<Value, String>> {
        let id = self.children.kept_child_of_lane(lane)?;
        let mut kept = self.kept(&id)?;
        let contract = match SpawnContract::from_described(kept.at("contract")) {
            Ok(contract) => contract,
            Err(error) => return Some(Err(format!("rlm.finish: the kept contract is unreadable: {error}"))),
        };
        if let Some(err) = finish_precondition_error(&kept, &contract) {
            return Some(Err(err));
        }
        let cwd = self
            .stack
            .upgrade()
            .map(|stack| stack.config().cwd.display().to_string());
        let checked = validate_kept_verdict(payload, cwd.as_deref(), &contract);
        Some(match checked {
            Ok(verdict) => self.record_valid_verdict(&id, kept, verdict),
            Err(problems) => self.record_rejected_verdict(&id, &mut kept, &problems),
        })
    }

    fn record_valid_verdict(&self, id: &str, mut kept: Value, verdict: Value) -> Result<Value, String> {
        let status = verdict.at("status").clone();
        kept.set("verdict", verdict);
        self.keep(id, kept).map(|()| {
            json!({ "recorded": true, "status": status,
                "next": "End your turn now with a short reply; the host checks your answer against your contract." })
        })
    }

    fn record_rejected_verdict(&self, id: &str, kept: &mut Value, problems: &[String]) -> Result<Value, String> {
        let rejections = count(kept, "rejections") + 1;
        kept.set("rejections", json!(rejections));
        let list = problems.iter().map(|p| format!("- {p}")).collect::<Vec<_>>().join("\n");
        let left = MAX_VERDICT_REJECTIONS + 1 - rejections.min(MAX_VERDICT_REJECTIONS + 1);
        let error = rejection_error_message(kept, &list, left);
        self.keep(id, kept.clone())?;
        Err(error)
    }

    /// The child's verdict starts afresh: a question (or a retry) is answered on a verdict of its own.
    fn clear_verdict(&self, id: &str) {
        if let Some(mut kept) = self.kept(id)
            && (!kept.at("verdict").is_null() || count(&kept, "rejections") > 0 || kept.at("invalid").as_bool() == Some(true))
        {
            kept.set("verdict", Value::Null);
            kept.set("rejections", json!(0));
            kept.set("invalid", json!(false));
            let _ = self.keep(id, kept);
        }
    }

    /// Before `rlm.ask` reaches kept child `id`.
    pub fn before_ask(&self, id: &str) {
        if self.kept(id).is_some() {
            self.clear_verdict(id);
        }
    }

    /// `rlm.ask`'s answer from kept child `id` (`{"id", "status", "value" | "error"}`), held to its contract.
    pub fn ask_answer(&self, id: &str, answer: Value, lane: &str, signal: &Signal, serve: Serve<'_>) -> Value {
        let _checking = sync::lock(&self.checking);
        let Some(kept) = self.kept(id) else {
            return answer;
        };
        let mut result = answer.clone();
        if let Some(fields) = result.as_object_mut() {
            fields.remove("id");
        }
        let checked = self.check(id, &kept, result, lane, signal, serve);
        let mut out = json!({ "id": answer.at("id") });
        for (key, value) in checked.as_object().into_iter().flatten() {
            out.set(key, value.clone());
        }
        out
    }

    /// `rlm.collect` / `rlm.results` answers (`{"results": [{"id", "result", ...}], ...}`): a kept child's first
    /// answer with a contract is checked once, then reported as checked.
    pub fn reported(&self, mut answer: Value, lane: &str, signal: &Signal, serve: Serve<'_>) -> Value {
        let Some(results) = answer.get_mut("results").and_then(Value::as_array_mut) else {
            return answer;
        };
        for report in results.iter_mut() {
            let Some(id) = report.at("id").as_str().map(String::from) else {
                continue;
            };
            let _checking = sync::lock(&self.checking);
            let Some(mut kept) = self.kept(&id) else {
                continue;
            };
            if kept.at("first").is_null() {
                let checked = self.check(&id, &kept, report.at("result").clone(), lane, signal, serve);
                kept = self.kept(&id).unwrap_or(kept);
                kept.set("first", checked);
                let _ = self.keep(&id, kept.clone());
            }
            report.set("result", kept.at("first").clone());
        }
        answer
    }

    /// Hold one answer (`result`) of kept child `id` to its contract.
    fn check(&self, id: &str, kept: &Value, result: Value, lane: &str, signal: &Signal, serve: Serve<'_>) -> Value {
        let contract = match SpawnContract::from_described(kept.at("contract")) {
            Ok(contract) => contract,
            Err(error) => return unreadable_contract_result(result, &error),
        };
        if let Some(last) = kept.get("final").filter(|f| !f.is_null()) {
            return self.final_failed_result(id, result, last);
        }
        let Some(stack) = self.stack.upgrade() else {
            return result;
        };
        let baseline = GitBaseline::from_value(kept.at("baseline"));
        let used = count(kept, "failed_attempts");
        let failures = Cell::new(0u32);
        let name = self.kept_child_name(id);
        let runner = crate::contract_checks::check_runner(crate::compose::StackRef::from_weak(self.stack.clone()));
        let mut check = || self.evaluate_kept_check(id, &stack, &contract, &baseline, signal, &runner, &failures);
        let mut retry = |note: &str| self.retry_kept_child(id, note, signal, serve);
        let mut review = |name: &str, prompt: &str| {
            let payload = json!({ "prompt": prompt, "kwargs": { "name": name } });
            stack.delegation.handle("rlm.spawn", payload, lane)
        };
        let mut enforcer = Enforcer {
            check: &mut check,
            retry: &mut retry,
            review: &mut review,
        };
        let fallback = result.clone();
        let mut checked = enforce_after(&contract, result, id, &name, &mut enforcer, used).unwrap_or(fallback);
        self.record_failed_attempts(id, &contract, used, failures.get(), &checked);
        checked.set("verdict", self.kept(id).map_or(Value::Null, |kept| kept.at("verdict").clone()));
        checked
    }

    fn final_failed_result(&self, id: &str, mut result: Value, last: &Value) -> Value {
        result.set("status", json!("failed"));
        result.set("error", last.at("error").clone());
        if !result.at("check").is_object() {
            result.set("check", json!({}));
        }
        if let Some(check) = result.get_mut("check") { check.set("contract", last.at("contract").clone()); }
        result.set("verdict", self.kept(id).map_or(Value::Null, |kept| kept.at("verdict").clone()));
        result
    }

    fn kept_child_name(&self, id: &str) -> String {
        self.children
            .chat()
            .and_then(|chat| chat.get_task(durable::TaskId(id.parse().ok()?)).ok().flatten())
            .and_then(|task| task.input.at("name").as_str().map(String::from))
            .unwrap_or_else(|| id.to_string())
    }

    #[expect(clippy::too_many_arguments, reason = "internal kept-contract check helper")]
    fn evaluate_kept_check(
        &self,
        id: &str,
        stack: &Arc<Stack>,
        contract: &SpawnContract,
        baseline: &Option<GitBaseline>,
        signal: &Signal,
        runner: &delegation::spawn_contract::CheckRunner,
        failures: &Cell<u32>,
    ) -> Option<Value> {
        let cwd = stack.config().cwd.clone();
        let verdict = self
            .kept(id)
            .map(|kept| kept.at("verdict").clone())
            .filter(|v| !v.is_null());
        let before = sync::lock(&self.before).get(id).cloned();
        let diff = match (&before, baseline) {
            (Some(before), _) => diff_snapshots(before, &snapshot_workspace(&cwd)).ok(),
            (None, Some(baseline)) => baseline.changes(&cwd, &stack.config().child_env()).ok(),
            (None, None) => None,
        };
        let place = CheckPlace {
            cwd: Some(&cwd),
            env: &[],
            diff: diff.as_ref(),
            signal,
        };
        let report = contract.evaluate(verdict.as_ref(), &place, runner);
        if signal.is_aborted() {
            return None;
        }
        if report.at("verdict").as_str() != Some("verified") {
            failures.set(failures.get() + 1);
        }
        Some(report)
    }

    fn retry_kept_child(&self, id: &str, note: &str, signal: &Signal, serve: Serve<'_>) -> Option<Option<Value>> {
        self.clear_verdict(id);
        let mut ask = Map::new();
        ask.insert("child".into(), json!(id));
        ask.insert("question".into(), json!(note));
        let answer = serve("rlm.ask", &ask);
        if signal.is_aborted() {
            return None;
        }
        Some(Some(match answer {
            Ok(mut answer) => {
                if let Some(fields) = answer.as_object_mut() {
                    fields.remove("id");
                }
                answer
            }
            Err(error) => json!({ "status": "failed", "error": error }),
        }))
    }

    fn record_failed_attempts(&self, id: &str, contract: &SpawnContract, used: u32, delta: u32, checked: &Value) {
        if delta == 0 {
            return;
        }
        if let Some(mut kept) = self.kept(id) {
            let failed = used + delta;
            kept.set("failed_attempts", json!(failed));
            if failed >= contract.hop.attempts() && checked.at("check").at("contract").at("verdict").as_str() == Some("contract_failed") {
                kept.set("final", json!({ "error": checked.at("error"), "contract": checked.at("check").at("contract") }));
            }
            let _ = self.keep(id, kept);
        }
    }
}

fn finish_precondition_error(kept: &Value, contract: &SpawnContract) -> Option<String> {
    if !kept.at("final").is_null() {
        return Some(final_error(contract));
    }
    if kept.at("invalid").as_bool() == Some(true) {
        return Some("rlm.finish: no attempts left; end your turn, your reply is returned unverified".into());
    }
    None
}

fn validate_kept_verdict(
    payload: &Map,
    cwd: Option<&str>,
    contract: &SpawnContract,
) -> Result<Value, Vec<String>> {
    let verdict = delegation::verdict::validate_verdict(payload, cwd)?;
    let problems = contract.returns_problems(verdict.at("outputs"));
    if problems.is_empty() {
        Ok(verdict)
    } else {
        Err(problems)
    }
}

fn rejection_error_message(kept: &mut Value, list: &str, left: u32) -> String {
    if left > 0 || !kept.at("verdict").is_null() {
        let tail = if kept.at("verdict").is_null() {
            format!(" ({left} attempt{} left)", if left == 1 { "" } else { "s" })
        } else {
            "; your earlier verdict stands until then".to_string()
        };
        format!("rlm.finish rejected:\n{list}\nFix these and call rlm.finish again{tail}.")
    } else {
        kept.set("invalid", json!(true));
        format!(
            "rlm.finish rejected:\n{list}\nNo attempts left: end your turn; your reply is returned unverified, with these problems."
        )
    }
}

fn unreadable_contract_result(mut result: Value, error: &str) -> Value {
    result.set("status", json!("failed"));
    result.set("error", json!(format!(
        "Contract failed: the session's kept contract is unreadable: {error}"
    )));
    result
}

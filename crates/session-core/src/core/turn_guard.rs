//! What the host checks when a root run on `main` ends normally with nothing waiting, after the keep-going and
//! persona nudges (core::persona_nudge) had their turn. The first that applies continues the turn with a nudge
//! message (a displayed custom message, journaled like any run's prompt):
//!
//! 1. An empty reply (no text and no call, reasoning at most): "continue", at most [`MAX_EMPTY`] times in a row.
//! 2. Subagents of the root that ended with `rlm.finish(left=[...])`: their items, once per subagent, so each is
//!    done, tracked or dropped with a reason before the turn ends.
//! 3. The `turnEndChecks` setting (commands, as a spawn contract's `run` checks) after a run that made an `rlm`
//!    call: the host runs them off the actor, under the session's sandbox, and continues the turn with the ones
//!    that failed, at most [`MAX_CHECK_CONTINUES`] times since the user's last input.
//!
//! 4. What the after-cell file hooks (Loki, hygiene) found in the turn's last cells: those findings arrive with a
//!    lane's next cell result, and the last cell has none, so the host waits for the checks and continues the turn
//!    with them, under the same count as 3.
//!
//! 1 and 2 are off under `ULTRON_TURN_GUARDS=off` and the TypeScript guide (crate::compose::turn_guards); 3 is on
//! when the setting names checks.

use crate::json_ext::JsonExt;
use super::{Core, Input, MAIN_LANE};
use crate::durable_store::lock as lock_session;
use delegation::spawn_contract::{CheckPlace, Hop, HostCheck, SpawnContract};
use jsrt::sync;
use kernel::Signal;
use ultron_json::{JsonMap as Map, JsonValue as Value};
use session_journal::Write;
use session_journal::ns::MODULE;
use std::collections::HashSet;
use std::sync::Arc;

/// Empty replies in a row that are continued; the next one ends the turn.
pub const MAX_EMPTY: u32 = 2;
/// Turns continued for failed `turnEndChecks` since the user's last input.
pub const MAX_CHECK_CONTINUES: u32 = 5;
/// Times per user turn the host reminds the agent about unresolved open blocking Loki findings.
pub const MAX_LOKI_REMINDERS: u32 = 1;
pub const CHECKS_KEY: &str = "turnEndChecks";
pub const STATE_KEY: &str = "turn_guard";
pub const EMPTY_TEXT: &str = "Your last reply was empty. Continue the work; if it is done, say in a sentence or two what was done and what is left.";

#[derive(Default)]
pub(super) struct TurnGuard {
    /// The run's last assistant message had no text and no call.
    last_empty: bool,
    /// Empty replies continued in a row.
    empty: u32,
    /// Subagents whose left items the root was already given (persisted under `ultron.module/turn_guard`).
    left_seen: HashSet<String>,
    /// Turns continued for failed checks since the user's last input.
    check_continues: u32,
    /// Reminders sent for already-shown open blocking Loki findings since the user's last input.
    loki_reminded: u32,
    /// Last open-blocking reminder already delivered, so unchanged findings do not re-trigger on later turns.
    last_loki_reminder: Option<String>,
    /// The checks running off the actor: their number and the signal that stops them.
    checking: Option<(u64, Signal)>,
    check_seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FindingsSource {
    LastCell,
    OpenBlocking,
}

/// Whether an assistant message (as stored) says and calls nothing.
pub fn is_empty_reply(message: &Value) -> bool {
    let blocks = message.at("content").as_array().map_or(&[][..], Vec::as_slice);
    !blocks.iter().any(|block| {
        block.at("type").as_str() == Some("toolCall")
            || (block.at("type").as_str() == Some("text") && !block.at("text").as_str().unwrap_or("").trim().is_empty())
    })
}

/// The `turnEndChecks` setting: commands, each a string (it must exit 0) or `{"run", "expect", "timeout_ms"}` as in
/// a spawn contract.
pub fn parse_checks(settings: &Map) -> Result<Vec<HostCheck>, String> {
    let items = match settings.get(CHECKS_KEY) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(format!("{CHECKS_KEY} must be a list of commands")),
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let written = match item {
                Value::String(command) => json!({ "run": command }),
                other => other.clone(),
            };
            match HostCheck::parse(&written, index) {
                Ok(check @ HostCheck::Run { .. }) => Ok(check),
                Ok(_) => Err(format!(
                    "{CHECKS_KEY}[{index}] must be a command (a string or {{\"run\": ...}})"
                )),
                Err(error) => Err(error.replace("contract.checks", CHECKS_KEY)),
            }
        })
        .collect()
}

fn nudge(guard: &str, count: Option<(u32, u32)>, text: String) -> Value {
    let mut details = json!({ "guard": guard });
    if let Some((n, max)) = count {
        details.set("nudge", n.into());
        details.set("max", max.into());
    }
    json!({
        "role": "custom",
        "customType": protocol::custom_types::NUDGE,
        "content": text,
        "display": true,
        "details": details,
        "timestamp": jsrt::date::now_ms(),
    })
}

pub fn left_text(left: &[(String, String, Vec<String>)]) -> String {
    let mut lines = vec!["Subagents ended with work left undone or problems found outside their briefs:".to_string()];
    for (id, name, items) in left {
        lines.push(format!("{name} ({id}):"));
        lines.extend(items.iter().map(|item| format!("- {item}")));
    }
    lines.push(
        "Settle each before you end the turn: do it now, track it as a task, or say why it will never need doing (\"later\" is not a reason). One you already settled needs only a line saying so."
            .into(),
    );
    lines.join("\n")
}

pub fn findings_text(findings: &str) -> String {
    format!(
        "Checks of the files your last cells changed finished after their results were returned:\n{findings}\nFix every finding and hygiene/nits note above before ending the turn."
    )
}

pub fn open_blocking_text(findings: &str) -> String {
    format!(
        "Earlier blocking findings are still unresolved:\n\
         {findings}\n\
         Fix them or explain why they remain open before ending the turn."
    )
}

pub fn checks_text(failed: &[String]) -> String {
    format!(
        "The host ran this project's turn-end checks ({CHECKS_KEY}) and these did not pass:\n{}\nFix what they show and end the turn again; if one cannot pass here, say why.",
        failed.iter().map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n")
    )
}

impl Core {
    /// Load persisted turn-guard state (`leftSeen`) from the session journal.
    pub(super) fn turn_guard_load(&mut self) {
        let saved = lock_session(&self.session).value(MODULE, STATE_KEY).cloned();
        let ids = saved
            .as_ref()
            .and_then(|value| value.get("leftSeen"))
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        self.turn_guard.left_seen = ids.iter().filter_map(Value::as_str).map(str::to_string).collect();
    }

    fn turn_guard_save(&self) {
        let mut ids: Vec<&str> = self.turn_guard.left_seen.iter().map(String::as_str).collect();
        ids.sort_unstable();
        let value = json!({ "leftSeen": ids });
        let _ = match &self.runtime.services.values {
            Some(values) => values.set(MODULE, STATE_KEY, &value),
            None => lock_session(&self.session)
                .commit(&[Write::set(MODULE, STATE_KEY, value)])
                .map(drop),
        };
    }

    /// An assistant message of the run ended.
    pub(super) fn turn_guard_assistant(&mut self, message: &Value) {
        self.turn_guard.last_empty = is_empty_reply(message);
    }

    /// The user sent input: the counts start over, and checks still running are for a turn that has moved on.
    pub(super) fn turn_guard_user_input(&mut self) {
        self.turn_guard.empty = 0;
        self.turn_guard.check_continues = 0;
        self.turn_guard.loki_reminded = 0;
        self.turn_guard_cancel();
    }

    /// Stops the checks in progress, if any; their result is dropped.
    pub(super) fn turn_guard_cancel(&mut self) {
        if let Some((_, signal)) = self.turn_guard.checking.take() {
            signal.abort("turn moved on");
        }
    }

    /// Whether turn-end checks are running (the session is not idle).
    pub(super) fn turn_guard_checking(&self) -> bool {
        self.turn_guard.checking.is_some()
    }

    /// The run ended (`aborted`, `failed`) and the persona's nudges had their turn.
    pub(super) fn turn_guard_run_ended(&mut self, aborted: bool, failed: bool) {
        let empty = std::mem::take(&mut self.turn_guard.last_empty);
        if aborted || failed || self.has_pending_turn_work() || self.run.is_some() {
            return;
        }
        if self.runtime.config.turn_guards && self.continue_for_turn_guards(empty) {
            return;
        }
        if self.persona.tool_calls > 0 && self.turn_guard.check_continues < MAX_CHECK_CONTINUES {
            self.turn_guard_check();
        }
    }

    fn has_pending_turn_work(&self) -> bool {
        !sync::lock(&self.queues).items.is_empty() || !self.deferred.is_empty() || !self.after_run.is_empty()
    }

    fn continue_for_turn_guards(&mut self, empty: bool) -> bool {
        if !empty {
            self.turn_guard.empty = 0;
        } else if self.turn_guard.empty < MAX_EMPTY {
            self.turn_guard.empty += 1;
            let message = nudge(
                "empty reply",
                Some((self.turn_guard.empty, MAX_EMPTY)),
                EMPTY_TEXT.into(),
            );
            let _ = self.prompt_with(message, None, true);
            return true;
        }
        let mut left = self.lane.stack.delegation.left_items(MAIN_LANE);
        left.retain(|(id, _, _)| self.turn_guard.left_seen.insert(id.clone()));
        if !left.is_empty() {
            self.turn_guard_save();
            let _ = self.prompt_with(nudge("work left by subagents", None, left_text(&left)), None, true);
            return true;
        }
        false
    }

    /// Runs the settings' turn-end checks off the actor; [`Input::TurnChecked`] brings what failed.
    fn turn_guard_check(&mut self) {
        let config = &self.runtime.config;
        let settings =
            config::settings::SettingsManager::create(&self.env.cwd, &config.agent_dir, config.project_trusted);
        let checks = parse_checks(settings.settings()).unwrap_or_default();
        if checks.is_empty() && !self.lane.stack.host.is_checking() {
            let findings = self.resolve_turn_findings(self.lane.stack.host.take_pending(MAIN_LANE));
            if let Some((source, findings)) = findings {
                self.apply_turn_check(Vec::new(), Some((source, findings)));
            }
            return;
        }
        self.turn_guard.check_seq += 1;
        let (id, signal) = (self.turn_guard.check_seq, Signal::new());
        self.turn_guard.checking = Some((id, signal.clone()));
        let runner = crate::contract_checks::check_runner(crate::compose::StackRef::from_weak(Arc::downgrade(
            &self.lane.stack,
        )));
        let (tx, cwd, env) = (self.tx.clone(), self.env.cwd.clone(), config.child_env());
        let host = self.lane.stack.host.clone();
        std::thread::spawn(move || {
            let findings = host.settled_pending(MAIN_LANE);
            if checks.is_empty() {
                let _ = tx.send(Input::TurnChecked {
                    id,
                    failed: Vec::new(),
                    findings,
                });
                return;
            }
            let contract = SpawnContract {
                role: None,
                checks,
                returns: None,
                hop: Hop::Report,
            };
            let place = CheckPlace {
                cwd: Some(&cwd),
                env: &env,
                diff: None,
                signal: &signal,
            };
            let report = contract.evaluate(None, &place, &runner);
            let failed = report.at("failed")
                .as_array()
                .map_or_else(Vec::new, |items| items.iter().filter_map(Value::as_str).map(str::to_string).collect());
            let _ = tx.send(Input::TurnChecked { id, failed, findings });
        });
        self.report_activity();
    }

    fn resolve_turn_findings(&mut self, pending: Option<String>) -> Option<(FindingsSource, String)> {
        if let Some(findings) = pending {
            return Some((FindingsSource::LastCell, findings));
        }
        self.take_open_blocking_reminder()
            .map(|open| (FindingsSource::OpenBlocking, open))
    }

    fn take_open_blocking_reminder(&mut self) -> Option<String> {
        let Some(open) = self.lane.stack.host.open_blocking_findings() else {
            self.turn_guard.last_loki_reminder = None;
            return None;
        };
        if self.turn_guard.loki_reminded >= MAX_LOKI_REMINDERS {
            return None;
        }
        if self.turn_guard.last_loki_reminder.as_deref() == Some(open.as_str()) {
            return None;
        }
        self.turn_guard.loki_reminded += 1;
        self.turn_guard.last_loki_reminder = Some(open.clone());
        Some(open)
    }

    /// The checks numbered `id` ended with `failed`: the turn continues with them, unless it has moved on.
    pub(super) fn turn_checked(&mut self, id: u64, failed: Vec<String>, findings: Option<String>) {
        if self.turn_guard.checking.as_ref().map(|(current, _)| *current) != Some(id) {
            return;
        }
        self.turn_guard.checking = None;
        let findings = self.resolve_turn_findings(findings);
        self.apply_turn_check(failed, findings);
        self.report_activity();
    }

    fn apply_turn_check(&mut self, failed: Vec<String>, findings: Option<(FindingsSource, String)>) {
        if (!failed.is_empty() || findings.is_some()) && self.run.is_none() {
            self.turn_guard.check_continues += 1;
            let count = Some((self.turn_guard.check_continues, MAX_CHECK_CONTINUES));
            let mut parts: Vec<String> = Vec::new();
            let guard = match findings {
                Some((FindingsSource::LastCell, found)) => {
                    parts.push(findings_text(&found));
                    "findings after the last cell"
                }
                Some((FindingsSource::OpenBlocking, found)) => {
                    parts.push(open_blocking_text(&found));
                    "unresolved blocking findings"
                }
                None => "turn-end checks failed",
            };
            let guard = if failed.is_empty() {
                guard
            } else {
                parts.push(checks_text(&failed));
                "turn-end checks failed"
            };
            let _ = self.prompt_with(nudge(guard, count, parts.join("\n\n")), None, true);
        }
    }
}

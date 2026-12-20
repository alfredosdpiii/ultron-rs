//! `judge.decide(state, questions, kind=None)` from the REPL: one decision through the session's
//! seat, asked on purpose by the model's code (never on a turn's own path). `expect` names answers
//! the caller already holds: a first answer that differs is a dispute, escalated to another family
//! like an unsure one. The seat follows the global `judge.*` settings as they are at each call,
//! keeping its call and spend counts across a change.

use crate::question::parse_questions;
use crate::seat::Seat;
use config::keys::JudgeSettings;
use kernel_apis::{ApiModule, Request};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use ultron_json::JsonValue;

/// The longest `state`, in characters.
pub const MAX_STATE_CHARS: usize = 100_000;

/// The settings as they are now.
pub type SettingsSource = Arc<dyn Fn() -> JudgeSettings + Send + Sync>;
/// A seat for the given settings (`Err`: its HTTP client could not be built).
pub type SeatBuilder = Arc<dyn Fn(JudgeSettings) -> Result<Seat, String> + Send + Sync>;

pub struct JudgeModule {
    settings: SettingsSource,
    build: SeatBuilder,
    seat: Mutex<Option<Arc<Seat>>>,
    /// The settled verdicts' receipts (`judge:<call id>` -> backend, model), so a caller can show
    /// a verdict came from this seat ([`JudgeModule::issued`]); the newest [`MAX_ISSUED`].
    issued: Mutex<VecDeque<(String, String, String)>>,
}

/// Receipts of settled verdicts a module remembers.
pub const MAX_ISSUED: usize = 4096;

impl JudgeModule {
    pub fn new(settings: SettingsSource, build: SeatBuilder) -> JudgeModule {
        JudgeModule {
            settings,
            build,
            seat: Mutex::new(None),
            issued: Mutex::default(),
        }
    }

    /// The backend and model of `receipt` when this module's seat issued it for a settled verdict.
    pub fn issued(&self, receipt: &str) -> Option<(String, String)> {
        let issued = self
            .issued
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        issued
            .iter()
            .find(|(id, _, _)| id == receipt)
            .map(|(_, backend, model)| (backend.clone(), model.clone()))
    }

    /// The seat for the settings now: the same one while they are unchanged.
    fn seat(&self) -> Result<Arc<Seat>, String> {
        let settings = (self.settings)();
        let mut slot = self
            .seat
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(seat) = slot.as_ref().filter(|existing| *existing.settings() == settings) {
            return Ok(seat.clone());
        }

        let fresh = (self.build)(settings)?;
        let fresh = Arc::new(match slot.as_ref() {
            Some(earlier) => fresh.sharing_spend(earlier),
            None => fresh,
        });
        *slot = Some(fresh.clone());
        Ok(fresh)
    }

    fn decide(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        kernel::ops::fields("judge.decide", request.payload)?;
        let state = match request.payload.get("state") {
            Some(JsonValue::String(text)) => text.clone(),
            Some(JsonValue::Null) | None => {
                return Err("judge.decide state must be a string or JSON value".into());
            }
            Some(value) => value.to_string(),
        };
        if jsrt::string::trim(&state).is_empty() {
            return Err("judge.decide state must not be empty".into());
        }
        if state.chars().count() > MAX_STATE_CHARS {
            return Err(format!(
                "judge.decide state is over {MAX_STATE_CHARS} characters"
            ));
        }

        let kind = match request.payload.get("kind") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(kind_name)) => Some(kind_name.as_str()),
            Some(_) => {
                return Err(
                    "judge.decide kind must be a short lowercase name (a-z, 0-9, _ . -)".into(),
                );
            }
        };

        let expect = match request.payload.get("expect") {
            None | Some(JsonValue::Null) => Vec::new(),
            Some(JsonValue::Object(held)) => held
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            Some(_) => return Err("judge.decide expect must be {question: answer}".into()),
        };

        self.decide_json(
            &state,
            request.payload.get("questions").unwrap_or(&JsonValue::Null),
            kind,
            &expect,
            request.signal,
        )
    }

    /// One decision as `judge.decide` answers it (also asked by the host, such as dreaming's
    /// checks); `expect` holds the caller's own answers, and an answer that disputes one is
    /// escalated like an unsure one.
    pub fn decide_json(
        &self,
        state: &str,
        questions: &JsonValue,
        kind: Option<&str>,
        expect: &[(String, JsonValue)],
        signal: &kernel::Signal,
    ) -> Result<JsonValue, String> {
        let parsed = parse_questions(questions)?;
        if kind.is_some_and(|kind_name| !valid_kind(kind_name)) {
            return Err(
                "judge.decide kind must be a short lowercase name (a-z, 0-9, _ . -)".into(),
            );
        }
        if let Some((name, _)) = expect
            .iter()
            .find(|(name, _)| !parsed.iter().any(|question| &question.name == name))
        {
            return Err(format!("judge.decide expect names no question: {name}"));
        }

        let verdict = self
            .seat()?
            .decide_expecting(state, &parsed, kind, expect, signal);
        if let Some(receipt) = verdict.answered_by().filter(|_| verdict.settled()) {
            let mut issued = self
                .issued
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if issued.len() == MAX_ISSUED {
                issued.pop_front();
            }
            issued.push_back((
                receipt.id.clone(),
                receipt.backend.clone(),
                receipt.model.clone(),
            ));
        }

        Ok(verdict.to_json(kind))
    }
}

/// `^[a-z][a-z0-9_.-]{0,63}$`
fn valid_kind(kind: &str) -> bool {
    let bytes = kind.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(byte))
}

impl ApiModule for JudgeModule {
    fn prefixes(&self) -> &[&str] {
        &["judge."]
    }

    fn handle(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        match request.kind {
            "judge.decide" => self.decide(request),
            other => Err(format!("Unknown judge request: {other}")),
        }
    }
}

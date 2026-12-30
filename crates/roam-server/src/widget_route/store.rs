use crate::widget_route::framing::{frame_headers, framed_page, redact_error_text};
use crate::widget_route::tokens::OneTimeTokenStore;
use crate::widget_route::types::{
    AskAnswer, DEFAULT_PRESENCE_TTL_MS, ERRORS_MAX, IssuedLoadToken, OpenFrameRecord, PRESENCE_MAX, PendingAsk,
    RUN_CODE_MAX, RUN_VALUE_MAX, SEND_MAX, STATE_BYTES_MAX, STATE_OPS_MAX, StateDeltaOp, StoredWidgetError,
    WIDGET_BYTES_MAX, WidgetErrorReport, WidgetPresenceEntry, WidgetRouteError, WidgetSendRecord, WidgetState,
    WidgetSummary, WidgetVersionRecord, WidgetVersionSummary,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_PRINCIPAL: &str = "owner";

#[derive(Clone, Debug)]
pub struct ServedWidgetDocument {
    pub widget_id: String,
    pub version: u64,
    pub principal: String,
    pub html: String,
    pub headers: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct IssueLoadTokenInput<'a> {
    pub widget_id: &'a str,
    pub version: Option<u64>,
    pub principal: &'a str,
    pub framer_origin: Option<&'a str>,
    pub now_ms: u64,
    pub ttl_ms: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct SetPresenceInput<'a> {
    pub widget_id: &'a str,
    pub frame_id: &'a str,
    pub principal: &'a str,
    pub name: &'a str,
    pub visible: bool,
    pub value_json: &'a str,
    pub now_ms: u64,
}

#[derive(Clone, Debug)]
pub struct OpenFrameInput<'a> {
    pub widget_id: &'a str,
    pub version: u64,
    pub frame_id: &'a str,
    pub principal: &'a str,
    pub name: &'a str,
    pub width: u32,
    pub height: u32,
    pub visible: bool,
    pub now_ms: u64,
}

#[derive(Clone, Debug)]
struct WidgetEntry {
    widget_id: String,
    title: String,
    versions: BTreeMap<u64, WidgetVersionRecord>,
    latest_version: u64,
    state: WidgetState,
    read_principals: BTreeSet<String>,
    presence: BTreeMap<String, WidgetPresenceEntry>,
    open_frames: BTreeMap<String, OpenFrameRecord>,
    sends: Vec<WidgetSendRecord>,
    errors_version: u64,
    errors: Vec<StoredWidgetError>,
    pending_asks: BTreeMap<String, Vec<PendingAsk>>,
    answers: BTreeMap<String, AskAnswer>,
}

#[derive(Default, Debug)]
struct WidgetStoreInner {
    widgets: BTreeMap<String, WidgetEntry>,
    tokens: OneTimeTokenStore,
    ask_seq: u64,
}

#[derive(Debug, Default)]
pub struct WidgetRouteService {
    inner: RwLock<WidgetStoreInner>,
}

impl WidgetRouteService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }

    fn read_guard(&self) -> Result<RwLockReadGuard<'_, WidgetStoreInner>, WidgetRouteError> {
        self.inner
            .read()
            .map_err(|_| WidgetRouteError::Internal("widget store lock poisoned".to_owned()))
    }

    fn write_guard(&self) -> Result<RwLockWriteGuard<'_, WidgetStoreInner>, WidgetRouteError> {
        self.inner
            .write()
            .map_err(|_| WidgetRouteError::Internal("widget store lock poisoned".to_owned()))
    }

    pub fn create_or_update_widget(
        &self,
        widget_id: &str,
        title: &str,
        html: &str,
        principal: &str,
        now_ms: u64,
    ) -> Result<WidgetVersionRecord, WidgetRouteError> {
        validate_widget_id(widget_id)?;
        if html.is_empty() {
            return Err(WidgetRouteError::BadRequest("widget HTML must not be empty".to_owned()));
        }
        if html.len() > WIDGET_BYTES_MAX {
            return Err(WidgetRouteError::PayloadTooLarge(format!(
                "widget HTML exceeds {WIDGET_BYTES_MAX} bytes"
            )));
        }
        let mut guard = self.write_guard()?;
        let sha256 = sha256_hex(html.as_bytes());
        let entry = guard.widgets.entry(widget_id.to_owned()).or_insert_with(|| {
            let mut read_principals = BTreeSet::new();
            read_principals.insert(DEFAULT_PRINCIPAL.to_owned());
            if !principal.is_empty() {
                read_principals.insert(principal.to_owned());
            }
            WidgetEntry {
                widget_id: widget_id.to_owned(),
                title: if title.trim().is_empty() {
                    widget_id.to_owned()
                } else {
                    title.trim().to_owned()
                },
                versions: BTreeMap::new(),
                latest_version: 0,
                state: WidgetState::default(),
                read_principals,
                presence: BTreeMap::new(),
                open_frames: BTreeMap::new(),
                sends: Vec::new(),
                errors_version: 0,
                errors: Vec::new(),
                pending_asks: BTreeMap::new(),
                answers: BTreeMap::new(),
            }
        });
        if !title.trim().is_empty() {
            entry.title = title.trim().to_owned();
        }
        let next_version = entry.latest_version.saturating_add(1);
        let record = WidgetVersionRecord {
            version: next_version,
            sha256,
            written_at_ms: now_ms,
            html: html.to_owned(),
        };
        entry.versions.insert(next_version, record.clone());
        entry.latest_version = next_version;
        entry.errors_version = next_version;
        entry.errors.clear();
        Ok(record)
    }

    pub fn list_widgets(&self) -> Result<Vec<WidgetSummary>, WidgetRouteError> {
        let guard = self.read_guard()?;
        Ok(guard
            .widgets
            .values()
            .map(|entry| WidgetSummary {
                widget_id: entry.widget_id.clone(),
                title: entry.title.clone(),
                latest_version: entry.latest_version,
                versions: entry
                    .versions
                    .values()
                    .map(|v| WidgetVersionSummary {
                        version: v.version,
                        sha256: v.sha256.clone(),
                        written_at_ms: v.written_at_ms,
                        bytes: v.html.len(),
                    })
                    .collect(),
                revision: entry.state.revision,
            })
            .collect())
    }

    pub fn get_version(
        &self,
        widget_id: &str,
        version: u64,
        principal: &str,
    ) -> Result<WidgetVersionRecord, WidgetRouteError> {
        let guard = self.read_guard()?;
        let entry = require_widget(&guard, widget_id)?;
        require_read(entry, principal)?;
        entry
            .versions
            .get(&version)
            .cloned()
            .ok_or_else(|| WidgetRouteError::NotFound(format!("widget {widget_id} version {version} not found")))
    }

    pub fn set_read_access(&self, widget_id: &str, principal: &str, allow: bool) -> Result<usize, WidgetRouteError> {
        let mut guard = self.write_guard()?;
        let aborted = {
            let entry = require_widget_mut(&mut guard, widget_id)?;
            if allow {
                entry.read_principals.insert(principal.to_owned());
                0
            } else {
                entry.read_principals.remove(principal);
                let removed_frames: Vec<String> = entry
                    .open_frames
                    .iter()
                    .filter(|(_, frame)| frame.principal == principal)
                    .map(|(id, _)| id.clone())
                    .collect();
                for frame_id in &removed_frames {
                    entry.open_frames.remove(frame_id);
                    entry.presence.remove(frame_id);
                    entry.pending_asks.remove(frame_id);
                }
                entry.presence.retain(|_, p| p.principal != principal);
                removed_frames.len()
            }
        };
        if !allow {
            guard.tokens.revoke_for_principal(widget_id, principal);
        }
        Ok(aborted)
    }

    pub fn has_read_access(&self, widget_id: &str, principal: &str) -> Result<bool, WidgetRouteError> {
        let guard = self.read_guard()?;
        let entry = require_widget(&guard, widget_id)?;
        Ok(entry.read_principals.contains(principal))
    }

    pub fn issue_load_token(&self, input: IssueLoadTokenInput<'_>) -> Result<IssuedLoadToken, WidgetRouteError> {
        let mut guard = self.write_guard()?;
        let entry = require_widget(&guard, input.widget_id)?;
        require_read(entry, input.principal)?;
        let target_version = input.version.unwrap_or(entry.latest_version);
        if !entry.versions.contains_key(&target_version) {
            return Err(WidgetRouteError::NotFound(format!(
                "widget {} version {target_version} not found",
                input.widget_id
            )));
        }
        guard.tokens.issue(
            input.widget_id,
            target_version,
            input.principal,
            input.framer_origin,
            input.now_ms,
            input.ttl_ms,
        )
    }

    pub fn consume_load_token_and_serve(
        &self,
        widget_id: &str,
        version: u64,
        token: &str,
        now_ms: u64,
    ) -> Result<ServedWidgetDocument, WidgetRouteError> {
        let mut guard = self.write_guard()?;
        let consumed = guard.tokens.consume(token, widget_id, version, now_ms)?;
        let entry = require_widget(&guard, widget_id)?;
        require_read(entry, &consumed.principal)?;
        let record = entry
            .versions
            .get(&version)
            .ok_or_else(|| WidgetRouteError::NotFound(format!("widget {widget_id} version {version} not found")))?;
        let html = framed_page(&record.html);
        let headers = frame_headers(consumed.framer_origin.as_deref());
        require_read(entry, &consumed.principal)?;
        Ok(ServedWidgetDocument {
            widget_id: consumed.widget_id,
            version: consumed.version,
            principal: consumed.principal,
            html,
            headers,
        })
    }

    pub fn get_state(&self, widget_id: &str, principal: &str) -> Result<WidgetState, WidgetRouteError> {
        let guard = self.read_guard()?;
        let entry = require_widget(&guard, widget_id)?;
        require_read(entry, principal)?;
        Ok(entry.state.clone())
    }

    pub fn apply_state_ops(
        &self,
        widget_id: &str,
        principal: &str,
        ops: &[StateDeltaOp],
    ) -> Result<WidgetState, WidgetRouteError> {
        if ops.is_empty() || ops.len() > STATE_OPS_MAX {
            return Err(WidgetRouteError::BadRequest(format!(
                "state ops count must be between 1 and {STATE_OPS_MAX}"
            )));
        }
        let mut guard = self.write_guard()?;
        let entry = require_widget_mut(&mut guard, widget_id)?;
        require_read(entry, principal)?;
        let mut next = entry.state.value.clone();
        for op in ops {
            apply_single_op(&mut next, op)?;
        }
        let encoded = serde_json::to_vec(&next)
            .map_err(|err| WidgetRouteError::BadRequest(format!("state not serializable: {err}")))?;
        if encoded.len() > STATE_BYTES_MAX {
            return Err(WidgetRouteError::PayloadTooLarge(format!(
                "widget state exceeds {STATE_BYTES_MAX} bytes"
            )));
        }
        entry.state.value = next;
        entry.state.revision = entry.state.revision.saturating_add(1);
        Ok(entry.state.clone())
    }

    pub fn list_presence(
        &self,
        widget_id: &str,
        principal: &str,
        now_ms: u64,
    ) -> Result<Vec<WidgetPresenceEntry>, WidgetRouteError> {
        let mut guard = self.write_guard()?;
        let entry = require_widget_mut(&mut guard, widget_id)?;
        require_read(entry, principal)?;
        prune_stale_presence(&mut entry.presence, now_ms);
        Ok(entry.presence.values().cloned().collect())
    }

    pub fn set_presence(&self, input: SetPresenceInput<'_>) -> Result<Vec<WidgetPresenceEntry>, WidgetRouteError> {
        if input.frame_id.is_empty() || input.frame_id.len() > 64 {
            return Err(WidgetRouteError::BadRequest("invalid frame id".to_owned()));
        }
        if input.value_json.is_empty() || input.value_json.len() > PRESENCE_MAX {
            return Err(WidgetRouteError::PayloadTooLarge(format!(
                "presence value exceeds {PRESENCE_MAX} bytes"
            )));
        }
        let parsed: Value = serde_json::from_str(input.value_json)
            .map_err(|err| WidgetRouteError::BadRequest(format!("invalid presence JSON: {err}")))?;
        let mut guard = self.write_guard()?;
        let entry = require_widget_mut(&mut guard, input.widget_id)?;
        require_read(entry, input.principal)?;
        prune_stale_presence(&mut entry.presence, input.now_ms);
        let since = entry
            .presence
            .get(input.frame_id)
            .map_or(input.now_ms, |existing| existing.since);
        let display_name = if input.name.trim().is_empty() {
            input.principal.to_owned()
        } else {
            input.name.trim().to_owned()
        };
        entry.presence.insert(
            input.frame_id.to_owned(),
            WidgetPresenceEntry {
                frame: input.frame_id.to_owned(),
                principal: input.principal.to_owned(),
                name: display_name,
                since,
                updated_at_ms: input.now_ms,
                visible: input.visible,
                value: parsed,
            },
        );
        Ok(entry.presence.values().cloned().collect())
    }

    pub fn clear_presence(&self, widget_id: &str, frame_id: &str) -> Result<(), WidgetRouteError> {
        let mut guard = self.write_guard()?;
        if let Some(entry) = guard.widgets.get_mut(widget_id) {
            entry.presence.remove(frame_id);
        }
        Ok(())
    }

    pub fn open_frame(&self, input: OpenFrameInput<'_>) -> Result<OpenFrameRecord, WidgetRouteError> {
        if input.frame_id.is_empty() || input.frame_id.len() > 64 {
            return Err(WidgetRouteError::BadRequest("invalid frame id".to_owned()));
        }
        let mut guard = self.write_guard()?;
        let entry = require_widget_mut(&mut guard, input.widget_id)?;
        require_read(entry, input.principal)?;
        if !entry.versions.contains_key(&input.version) {
            return Err(WidgetRouteError::NotFound(format!(
                "widget {} version {} not found",
                input.widget_id, input.version
            )));
        }
        let record = OpenFrameRecord {
            frame_id: input.frame_id.to_owned(),
            widget_id: input.widget_id.to_owned(),
            version: input.version,
            principal: input.principal.to_owned(),
            name: if input.name.trim().is_empty() {
                input.principal.to_owned()
            } else {
                input.name.trim().to_owned()
            },
            opened_at_ms: input.now_ms,
            width: input.width,
            height: input.height,
            visible: input.visible,
        };
        entry.open_frames.insert(input.frame_id.to_owned(), record.clone());
        Ok(record)
    }

    pub fn close_frame(&self, widget_id: &str, frame_id: &str) -> Result<bool, WidgetRouteError> {
        let mut guard = self.write_guard()?;
        let Some(entry) = guard.widgets.get_mut(widget_id) else {
            return Ok(false);
        };
        let existed = entry.open_frames.remove(frame_id).is_some();
        entry.presence.remove(frame_id);
        entry.pending_asks.remove(frame_id);
        Ok(existed)
    }

    pub fn list_frames(&self, widget_id: &str, principal: &str) -> Result<Vec<OpenFrameRecord>, WidgetRouteError> {
        let guard = self.read_guard()?;
        let entry = require_widget(&guard, widget_id)?;
        require_read(entry, principal)?;
        Ok(entry.open_frames.values().cloned().collect())
    }

    pub fn record_send(
        &self,
        widget_id: &str,
        frame_id: &str,
        principal: &str,
        id: &str,
        json: &str,
        now_ms: u64,
    ) -> Result<WidgetSendRecord, WidgetRouteError> {
        if id.is_empty() || id.len() > 64 {
            return Err(WidgetRouteError::BadRequest("invalid send id".to_owned()));
        }
        if json.is_empty() || json.len() > SEND_MAX {
            return Err(WidgetRouteError::PayloadTooLarge(format!(
                "send payload exceeds {SEND_MAX} bytes"
            )));
        }
        let _: Value = serde_json::from_str(json)
            .map_err(|err| WidgetRouteError::BadRequest(format!("send payload is not valid JSON: {err}")))?;
        let mut guard = self.write_guard()?;
        let entry = require_widget_mut(&mut guard, widget_id)?;
        require_read(entry, principal)?;
        let record = WidgetSendRecord {
            id: id.to_owned(),
            frame_id: frame_id.to_owned(),
            principal: principal.to_owned(),
            json: json.to_owned(),
            sent_at_ms: now_ms,
        };
        entry.sends.push(record.clone());
        Ok(record)
    }

    pub fn list_sends(&self, widget_id: &str, principal: &str) -> Result<Vec<WidgetSendRecord>, WidgetRouteError> {
        let guard = self.read_guard()?;
        let entry = require_widget(&guard, widget_id)?;
        require_read(entry, principal)?;
        Ok(entry.sends.clone())
    }

    pub fn record_errors(
        &self,
        widget_id: &str,
        version: u64,
        principal: &str,
        reports: &[WidgetErrorReport],
        now_ms: u64,
    ) -> Result<Vec<StoredWidgetError>, WidgetRouteError> {
        let mut guard = self.write_guard()?;
        let entry = require_widget_mut(&mut guard, widget_id)?;
        require_read(entry, principal)?;
        if version != entry.latest_version {
            return Ok(entry.errors.clone());
        }
        for report in reports.iter().take(ERRORS_MAX) {
            let text = redact_error_text(&report.text, None);
            if text.is_empty() {
                continue;
            }
            if let Some(existing) = entry
                .errors
                .iter_mut()
                .find(|item| item.kind == report.kind && item.text == text)
            {
                existing.count = existing.count.saturating_add(1);
                existing.last_seen_ms = now_ms;
            } else if entry.errors.len() < ERRORS_MAX {
                entry.errors.push(StoredWidgetError {
                    kind: report.kind,
                    text,
                    reported_by: principal.to_owned(),
                    count: 1,
                    first_seen_ms: now_ms,
                    last_seen_ms: now_ms,
                });
            }
        }
        Ok(entry.errors.clone())
    }

    pub fn list_errors(
        &self,
        widget_id: &str,
        principal: &str,
    ) -> Result<(u64, Vec<StoredWidgetError>), WidgetRouteError> {
        let guard = self.read_guard()?;
        let entry = require_widget(&guard, widget_id)?;
        require_read(entry, principal)?;
        Ok((entry.errors_version, entry.errors.clone()))
    }

    pub fn submit_ask(
        &self,
        widget_id: &str,
        frame_id: &str,
        principal: &str,
        code: &str,
        now_ms: u64,
    ) -> Result<PendingAsk, WidgetRouteError> {
        if code.is_empty() || code.len() > RUN_CODE_MAX {
            return Err(WidgetRouteError::PayloadTooLarge(format!(
                "run code must be between 1 and {RUN_CODE_MAX} bytes"
            )));
        }
        let mut guard = self.write_guard()?;
        guard.ask_seq = guard.ask_seq.saturating_add(1);
        let id = format!("ask-{}", guard.ask_seq);
        let entry = require_widget_mut(&mut guard, widget_id)?;
        require_read(entry, principal)?;
        if !entry.open_frames.contains_key(frame_id) {
            return Err(WidgetRouteError::NotFound(format!(
                "open frame {frame_id} not found for widget {widget_id}"
            )));
        }
        let ask = PendingAsk {
            id,
            frame_id: frame_id.to_owned(),
            code: code.to_owned(),
            created_at_ms: now_ms,
        };
        entry
            .pending_asks
            .entry(frame_id.to_owned())
            .or_default()
            .push(ask.clone());
        Ok(ask)
    }

    pub fn take_pending_asks(
        &self,
        widget_id: &str,
        frame_id: &str,
        principal: &str,
    ) -> Result<Vec<PendingAsk>, WidgetRouteError> {
        let mut guard = self.write_guard()?;
        let entry = require_widget_mut(&mut guard, widget_id)?;
        require_read(entry, principal)?;
        Ok(entry.pending_asks.remove(frame_id).unwrap_or_default())
    }

    pub fn submit_answer(
        &self,
        widget_id: &str,
        frame_id: &str,
        principal: &str,
        mut answer: AskAnswer,
    ) -> Result<(), WidgetRouteError> {
        if let Some(json) = &answer.json
            && json.len() > RUN_VALUE_MAX
        {
            answer.ok = false;
            answer.error = Some(format!(
                "The value is {} characters of JSON; at most {RUN_VALUE_MAX}",
                json.len()
            ));
            answer.json = None;
        }
        if let Some(err) = &answer.error {
            answer.error = Some(redact_error_text(err, None));
        }
        let mut guard = self.write_guard()?;
        let entry = require_widget_mut(&mut guard, widget_id)?;
        require_read(entry, principal)?;
        if !entry.open_frames.contains_key(frame_id) {
            return Err(WidgetRouteError::NotFound(format!(
                "open frame {frame_id} not found for widget {widget_id}"
            )));
        }
        entry.answers.insert(answer.id.clone(), answer);
        Ok(())
    }

    pub fn take_answer(&self, widget_id: &str, ask_id: &str) -> Result<Option<AskAnswer>, WidgetRouteError> {
        let mut guard = self.write_guard()?;
        let entry = require_widget_mut(&mut guard, widget_id)?;
        Ok(entry.answers.remove(ask_id))
    }
}

fn validate_widget_id(widget_id: &str) -> Result<(), WidgetRouteError> {
    if widget_id.is_empty() || widget_id.len() > 64 {
        return Err(WidgetRouteError::BadRequest(
            "widget id must be 1..=64 characters".to_owned(),
        ));
    }
    if !widget_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(WidgetRouteError::BadRequest(
            "widget id must contain only ASCII alphanumeric, '-' or '_'".to_owned(),
        ));
    }
    Ok(())
}

fn require_widget<'a>(guard: &'a WidgetStoreInner, widget_id: &str) -> Result<&'a WidgetEntry, WidgetRouteError> {
    guard
        .widgets
        .get(widget_id)
        .ok_or_else(|| WidgetRouteError::NotFound(format!("widget {widget_id} not found")))
}

fn require_widget_mut<'a>(
    guard: &'a mut WidgetStoreInner,
    widget_id: &str,
) -> Result<&'a mut WidgetEntry, WidgetRouteError> {
    guard
        .widgets
        .get_mut(widget_id)
        .ok_or_else(|| WidgetRouteError::NotFound(format!("widget {widget_id} not found")))
}

fn require_read(entry: &WidgetEntry, principal: &str) -> Result<(), WidgetRouteError> {
    if entry.read_principals.contains(principal) {
        Ok(())
    } else {
        Err(WidgetRouteError::Forbidden(format!(
            "principal {principal} lacks Read access to widget {}",
            entry.widget_id
        )))
    }
}

fn apply_single_op(state: &mut BTreeMap<String, Value>, op: &StateDeltaOp) -> Result<(), WidgetRouteError> {
    match op {
        StateDeltaOp::Set { key, value } => {
            if key.is_empty() || key.len() > 256 {
                return Err(WidgetRouteError::BadRequest("invalid state key".to_owned()));
            }
            state.insert(key.clone(), value.clone());
        }
        StateDeltaOp::Delete { key } => {
            state.remove(key);
        }
        StateDeltaOp::Merge { values } => {
            for (k, v) in values {
                if k.is_empty() || k.len() > 256 {
                    return Err(WidgetRouteError::BadRequest("invalid state key".to_owned()));
                }
                state.insert(k.clone(), v.clone());
            }
        }
        StateDeltaOp::Increment { key, delta } => {
            if key.is_empty() || key.len() > 256 || !delta.is_finite() {
                return Err(WidgetRouteError::BadRequest("invalid increment op".to_owned()));
            }
            let current = state.get(key).and_then(Value::as_f64).unwrap_or(0.0);
            let next = current + *delta;
            let num = serde_json::Number::from_f64(next)
                .ok_or_else(|| WidgetRouteError::BadRequest("non-finite state number".to_owned()))?;
            state.insert(key.clone(), Value::Number(num));
        }
    }
    Ok(())
}

fn prune_stale_presence(presence: &mut BTreeMap<String, WidgetPresenceEntry>, now_ms: u64) {
    presence.retain(|_, entry| now_ms.saturating_sub(entry.updated_at_ms) <= DEFAULT_PRESENCE_TTL_MS);
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

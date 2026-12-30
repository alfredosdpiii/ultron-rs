//! Durable place-derived agent network broker with runner-only recipient wakeups.

use super::store::AgentBrokerStore;
use super::types::{
    AgentBrokerError, AgentMessage, AgentMessageKind, AgentMessageStatus, BrokerStatusView, BrokerStoreSnapshot,
    DEFAULT_STOP_DRAIN_MS, InboxSettings, ListPeersResponse, PeerSessionView, ReconcileRedeliveryReport,
    RegisterSessionRequest, ReplyMessageRequest, SendMessageRequest, SessionNetworkRecord, StopAgentRequest,
    StopAgentResponse, UpdateInboxRequest,
};
use crate::workers::WorkerSupervisor;
use roam_core::SessionId;
use std::collections::{BTreeSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const WORKER_REQUIRED_GEN: u64 = 1;

pub struct AgentBrokerManager {
    store: AgentBrokerStore,
    workers: Arc<WorkerSupervisor>,
    state: Mutex<BrokerStoreSnapshot>,
    runner_wakeups: AtomicU64,
    shutting_down: AtomicBool,
}

impl AgentBrokerManager {
    pub fn open(data_dir: &Path, workers: Arc<WorkerSupervisor>) -> Result<Self, AgentBrokerError> {
        let store = AgentBrokerStore::open(data_dir)?;
        let snapshot = store.load()?;
        Ok(Self {
            store,
            workers,
            state: Mutex::new(snapshot),
            runner_wakeups: AtomicU64::new(0),
            shutting_down: AtomicBool::new(false),
        })
    }

    pub fn store_path(&self) -> &Path {
        self.store.path()
    }

    pub fn runner_wakeup_count(&self) -> u64 {
        self.runner_wakeups.load(Ordering::Acquire)
    }

    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
    }

    pub fn register_session(&self, req: RegisterSessionRequest) -> Result<SessionNetworkRecord, AgentBrokerError> {
        let session_id = require_non_empty(&req.session_id, "sessionId")?;
        let place_id = require_non_empty(&req.place_id, "placeId")?;
        validate_session_id(&session_id)?;

        let network_id = trim_non_empty(req.network_id.as_deref()).unwrap_or_else(|| format!("place-net:{place_id}"));
        let display_name = trim_non_empty(req.display_name.as_deref()).unwrap_or_else(|| session_id.clone());
        let now = now_ms();

        let record = SessionNetworkRecord {
            session_id: session_id.clone(),
            place_id,
            network_id,
            display_name,
            admin: req.admin,
            active: true,
            is_child: req.is_child,
            allow_network_tools: req.allow_network_tools,
            allow_stop: req.allow_stop,
            updated_at_ms: now,
        };

        let mut snap = self.lock_state()?;
        snap.sessions.insert(session_id.clone(), record.clone());
        snap.inboxes
            .entry(session_id.clone())
            .or_insert_with(|| InboxSettings::default_for(session_id, now));
        self.store.save(&snap)?;
        Ok(record)
    }

    pub fn close_session(&self, session_id: &str) -> Result<usize, AgentBrokerError> {
        let session_id = require_non_empty(session_id, "sessionId")?;
        let mut snap = self.lock_state()?;
        let session = snap
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| AgentBrokerError::SessionNotFound(format!("session `{session_id}` not found")))?;
        session.active = false;
        session.updated_at_ms = now_ms();
        let blocked = block_matching_messages(
            &mut snap,
            |msg| {
                msg.status.is_undelivered()
                    && (msg.sender_session_id == session_id || msg.recipient_session_id == session_id)
            },
            "session closed",
        );
        self.store.save(&snap)?;
        Ok(blocked)
    }

    pub fn leave_network(&self, session_id: &str, network_id: &str) -> Result<usize, AgentBrokerError> {
        let session_id = require_non_empty(session_id, "sessionId")?;
        let network_id = require_non_empty(network_id, "networkId")?;
        let mut snap = self.lock_state()?;
        let session = snap
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| AgentBrokerError::SessionNotFound(format!("session `{session_id}` not found")))?;
        if session.network_id == network_id {
            session.network_id.clear();
            session.updated_at_ms = now_ms();
        }
        let blocked = block_matching_messages(
            &mut snap,
            |msg| {
                msg.status.is_undelivered()
                    && msg.network_id == network_id
                    && (msg.sender_session_id == session_id || msg.recipient_session_id == session_id)
            },
            "network membership revoked",
        );
        self.store.save(&snap)?;
        Ok(blocked)
    }

    pub fn revoke_relation(&self, session_id: &str, network_id: &str) -> Result<usize, AgentBrokerError> {
        self.leave_network(session_id, network_id)
    }

    pub fn get_inbox(&self, session_id: &str) -> Result<InboxSettings, AgentBrokerError> {
        let session_id = require_non_empty(session_id, "sessionId")?;
        let snap = self.lock_state()?;
        Ok(inbox_or_default(&snap, &session_id))
    }

    pub async fn set_inbox(
        &self,
        req: UpdateInboxRequest,
    ) -> Result<(InboxSettings, Vec<AgentMessage>), AgentBrokerError> {
        let session_id = require_non_empty(&req.session_id, "sessionId")?;
        let (settings, to_release) = self.apply_inbox_update(&session_id, &req)?;

        let mut delivered = Vec::new();
        for msg_id in to_release {
            if let Some(msg) = self.deliver_pending_message(&msg_id).await? {
                delivered.push(msg);
            }
        }
        Ok((settings, delivered))
    }

    fn apply_inbox_update(
        &self,
        session_id: &str,
        req: &UpdateInboxRequest,
    ) -> Result<(InboxSettings, Vec<String>), AgentBrokerError> {
        let now = now_ms();
        let mut snap = self.lock_state()?;
        if !snap.sessions.contains_key(session_id) {
            return Err(AgentBrokerError::SessionNotFound(format!(
                "session `{session_id}` not found"
            )));
        }
        let entry = snap
            .inboxes
            .entry(session_id.to_owned())
            .or_insert_with(|| InboxSettings::default_for(session_id, now));
        if let Some(enabled) = req.enabled {
            entry.enabled = enabled;
        }
        if let Some(held) = req.held {
            entry.held = held;
        }
        if let Some(replies_only) = req.replies_only {
            entry.replies_only = replies_only;
        }
        entry.updated_at_ms = now;
        let updated = entry.clone();

        let release_ids = if updated.enabled && !updated.held {
            collect_released_held_ids(&mut snap, session_id)
        } else {
            Vec::new()
        };
        self.store.save(&snap)?;
        Ok((updated, release_ids))
    }

    pub fn list_peers(&self, caller_session_id: &str) -> Result<ListPeersResponse, AgentBrokerError> {
        let caller_id = require_non_empty(caller_session_id, "sessionId")?;
        let snap = self.lock_state()?;
        let caller = snap
            .sessions
            .get(&caller_id)
            .ok_or_else(|| AgentBrokerError::SessionNotFound(format!("session `{caller_id}` not found")))?;
        validate_peer_list_caller(caller)?;

        let peers = collect_authorized_peers(&snap, caller);
        Ok(ListPeersResponse {
            caller_session_id: caller_id,
            network_id: caller.network_id.clone(),
            peers,
        })
    }

    pub async fn send_message(&self, req: SendMessageRequest) -> Result<AgentMessage, AgentBrokerError> {
        self.enqueue_and_dispatch(req, AgentMessageKind::Message).await
    }

    pub async fn ask(&self, req: SendMessageRequest) -> Result<AgentMessage, AgentBrokerError> {
        self.enqueue_and_dispatch(req, AgentMessageKind::Ask).await
    }

    async fn enqueue_and_dispatch(
        &self,
        req: SendMessageRequest,
        kind: AgentMessageKind,
    ) -> Result<AgentMessage, AgentBrokerError> {
        let msg = self.persist_new_message(req, kind)?;
        if msg.status != AgentMessageStatus::Pending {
            return Ok(msg);
        }
        self.deliver_pending_message(&msg.msg_id)
            .await?
            .ok_or_else(|| AgentBrokerError::UnauthorizedNetwork("message blocked before delivery".to_owned()))
    }

    fn persist_new_message(
        &self,
        req: SendMessageRequest,
        kind: AgentMessageKind,
    ) -> Result<AgentMessage, AgentBrokerError> {
        let sender_id = require_non_empty(&req.sender_session_id, "senderSessionId")?;
        let recipient_id = require_non_empty(&req.recipient_session_id, "recipientSessionId")?;
        let payload = require_non_empty(&req.payload, "payload")?;
        if sender_id == recipient_id {
            return Err(AgentBrokerError::SelfDeliveryForbidden(format!(
                "session `{sender_id}` cannot message itself"
            )));
        }

        let mut snap = self.lock_state()?;
        let network_id = authorize_sender_recipient(&snap, &sender_id, &recipient_id, false)?;
        let inbox = check_recipient_inbox(&snap, &sender_id, &recipient_id)?;
        if kind == AgentMessageKind::Ask && creates_ask_cycle(&snap, &sender_id, &recipient_id) {
            return Err(AgentBrokerError::CycleDetected(format!(
                "ask from `{sender_id}` to `{recipient_id}` would form a cycle"
            )));
        }

        let msg = build_new_message(
            &mut snap,
            NewMessageDraft {
                sender_id,
                recipient_id,
                network_id,
                kind,
                payload,
                requested_corr: req.correlation_id.as_deref(),
                held: inbox.held,
            },
        )?;
        snap.messages.insert(msg.msg_id.clone(), msg.clone());
        self.store.save(&snap)?;
        Ok(msg)
    }

    pub async fn reply(&self, req: ReplyMessageRequest) -> Result<AgentMessage, AgentBrokerError> {
        let (reply_id, target_session_id) = self.persist_reply(req)?;
        self.wake_recipient_via_runner(&target_session_id).await?;
        self.mark_reply_delivered(&reply_id)
    }

    fn persist_reply(&self, req: ReplyMessageRequest) -> Result<(String, String), AgentBrokerError> {
        let sender_id = require_non_empty(&req.sender_session_id, "senderSessionId")?;
        let correlation_id = require_non_empty(&req.correlation_id, "correlationId")?;
        let payload = require_non_empty(&req.payload, "payload")?;

        let mut snap = self.lock_state()?;
        let ask = find_ask_for_reply(&snap, &correlation_id, &sender_id)?;
        if !is_pair_still_authorized(
            &snap,
            &ask.sender_session_id,
            &ask.recipient_session_id,
            &ask.network_id,
        ) {
            if let Some(m) = snap.messages.get_mut(&ask.msg_id) {
                m.status = AgentMessageStatus::Blocked;
                m.blocked_reason = Some("network membership revoked".to_owned());
            }
            self.store.save(&snap)?;
            return Err(AgentBrokerError::UnauthorizedNetwork(
                "network membership revoked before reply".to_owned(),
            ));
        }

        let now = now_ms();
        if let Some(m) = snap.messages.get_mut(&ask.msg_id) {
            m.status = AgentMessageStatus::Answered;
            m.answered_at_ms = Some(now);
            m.answer_payload = Some(payload.clone());
        }
        let seq = next_seq(&mut snap);
        let reply_id = format!("msg-{seq}");
        let reply_msg = AgentMessage {
            msg_id: reply_id.clone(),
            correlation_id: ask.correlation_id,
            sender_session_id: sender_id,
            recipient_session_id: ask.sender_session_id.clone(),
            network_id: ask.network_id,
            kind: AgentMessageKind::Reply,
            status: AgentMessageStatus::Pending,
            created_at_ms: now,
            delivered_at_ms: None,
            answered_at_ms: Some(now),
            payload,
            answer_payload: None,
            blocked_reason: None,
        };
        snap.messages.insert(reply_id.clone(), reply_msg);
        self.store.save(&snap)?;
        Ok((reply_id, ask.sender_session_id))
    }

    fn mark_reply_delivered(&self, reply_id: &str) -> Result<AgentMessage, AgentBrokerError> {
        let mut snap = self.lock_state()?;
        let now = now_ms();
        let delivered = snap.messages.get_mut(reply_id).map(|m| {
            m.status = AgentMessageStatus::Delivered;
            m.delivered_at_ms = Some(now);
            m.clone()
        });
        self.store.save(&snap)?;
        delivered.ok_or_else(|| AgentBrokerError::Internal("reply disappeared after persist".to_owned()))
    }

    pub async fn stop_agent(&self, req: StopAgentRequest) -> Result<StopAgentResponse, AgentBrokerError> {
        let (stop_msg, withdrawn) = self.persist_stop(req)?;
        let sid = validate_session_id(&stop_msg.recipient_session_id)?;
        let stopped_worker = self
            .workers
            .stop_worker(&sid, Duration::from_millis(DEFAULT_STOP_DRAIN_MS))
            .await
            .is_ok();

        Ok(StopAgentResponse {
            message: stop_msg,
            stopped_worker,
            withdrawn_messages: withdrawn,
        })
    }

    fn persist_stop(&self, req: StopAgentRequest) -> Result<(AgentMessage, usize), AgentBrokerError> {
        let sender_id = require_non_empty(&req.sender_session_id, "senderSessionId")?;
        let recipient_id = require_non_empty(&req.recipient_session_id, "recipientSessionId")?;
        if sender_id == recipient_id {
            return Err(AgentBrokerError::SelfDeliveryForbidden(format!(
                "session `{sender_id}` cannot stop itself"
            )));
        }

        let mut snap = self.lock_state()?;
        let network_id = authorize_sender_recipient(&snap, &sender_id, &recipient_id, true)?;
        let withdrawn = block_matching_messages(
            &mut snap,
            |msg| msg.status.is_undelivered() && msg.recipient_session_id == recipient_id,
            "withdrawn by stop",
        );
        let seq = next_seq(&mut snap);
        let now = now_ms();
        let msg = AgentMessage {
            msg_id: format!("msg-{seq}"),
            correlation_id: format!("stop-{seq}"),
            sender_session_id: sender_id,
            recipient_session_id: recipient_id,
            network_id,
            kind: AgentMessageKind::Stop,
            status: AgentMessageStatus::Delivered,
            created_at_ms: now,
            delivered_at_ms: Some(now),
            answered_at_ms: None,
            payload: req.reason.unwrap_or_else(|| "stop requested".to_owned()),
            answer_payload: None,
            blocked_reason: None,
        };
        snap.messages.insert(msg.msg_id.clone(), msg.clone());
        self.store.save(&snap)?;
        Ok((msg, withdrawn))
    }

    pub async fn reconcile_redelivery(&self) -> Result<ReconcileRedeliveryReport, AgentBrokerError> {
        let (pending_ids, mut report) = self.plan_redelivery()?;
        for msg_id in pending_ids {
            if self.deliver_pending_message(&msg_id).await?.is_some() {
                report.redelivered += 1;
            } else {
                report.blocked += 1;
            }
        }
        Ok(report)
    }

    fn plan_redelivery(&self) -> Result<(Vec<String>, ReconcileRedeliveryReport), AgentBrokerError> {
        let mut snap = self.lock_state()?;
        let mut pending_ids = Vec::new();
        let mut report = ReconcileRedeliveryReport {
            redelivered: 0,
            blocked: 0,
            held: 0,
            unchanged: 0,
        };
        let ids: Vec<String> = snap.messages.keys().cloned().collect();
        for id in ids {
            classify_message_for_redelivery(&mut snap, &id, &mut pending_ids, &mut report);
        }
        self.store.save(&snap)?;
        Ok((pending_ids, report))
    }

    pub fn list_messages(&self, session_id: Option<&str>) -> Result<Vec<AgentMessage>, AgentBrokerError> {
        let snap = self.lock_state()?;
        let items = snap
            .messages
            .values()
            .filter(|m| session_id.is_none_or(|sid| m.sender_session_id == sid || m.recipient_session_id == sid))
            .cloned()
            .collect();
        Ok(items)
    }

    pub fn get_message(&self, msg_id: &str) -> Result<Option<AgentMessage>, AgentBrokerError> {
        let snap = self.lock_state()?;
        Ok(snap.messages.get(msg_id).cloned())
    }

    pub fn status(&self) -> Result<BrokerStatusView, AgentBrokerError> {
        let snap = self.lock_state()?;
        Ok(build_status_view(&snap, self.runner_wakeup_count()))
    }

    async fn deliver_pending_message(&self, msg_id: &str) -> Result<Option<AgentMessage>, AgentBrokerError> {
        let Some(recipient_id) = self.prepare_delivery_recipient(msg_id)? else {
            return Ok(None);
        };
        self.wake_recipient_via_runner(&recipient_id).await?;
        self.finalize_delivery(msg_id)
    }

    fn prepare_delivery_recipient(&self, msg_id: &str) -> Result<Option<String>, AgentBrokerError> {
        let mut snap = self.lock_state()?;
        let Some(msg) = snap.messages.get(msg_id).cloned() else {
            return Ok(None);
        };
        if msg.status != AgentMessageStatus::Pending {
            return Ok(None);
        }
        if !is_pair_still_authorized(
            &snap,
            &msg.sender_session_id,
            &msg.recipient_session_id,
            &msg.network_id,
        ) {
            set_message_blocked(&mut snap, msg_id, "network membership revoked");
            self.store.save(&snap)?;
            return Ok(None);
        }
        Ok(Some(msg.recipient_session_id))
    }

    fn finalize_delivery(&self, msg_id: &str) -> Result<Option<AgentMessage>, AgentBrokerError> {
        let mut snap = self.lock_state()?;
        let Some(msg_copy) = snap.messages.get(msg_id).cloned() else {
            return Ok(None);
        };
        if msg_copy.status != AgentMessageStatus::Pending {
            return Ok(None);
        }
        if !is_pair_still_authorized(
            &snap,
            &msg_copy.sender_session_id,
            &msg_copy.recipient_session_id,
            &msg_copy.network_id,
        ) {
            set_message_blocked(&mut snap, msg_id, "network membership revoked during wakeup");
            self.store.save(&snap)?;
            return Ok(None);
        }
        let now = now_ms();
        let delivered = snap.messages.get_mut(msg_id).map(|m| {
            m.status = AgentMessageStatus::Delivered;
            m.delivered_at_ms = Some(now);
            m.clone()
        });
        self.store.save(&snap)?;
        Ok(delivered)
    }

    async fn wake_recipient_via_runner(&self, recipient_session_id: &str) -> Result<(), AgentBrokerError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(AgentBrokerError::RunnerWakeupFailed(
                "agent broker is shutting down".to_owned(),
            ));
        }
        let sid = validate_session_id(recipient_session_id)?;
        let _lease = self
            .workers
            .ensure_worker(&sid, WORKER_REQUIRED_GEN)
            .await
            .map_err(|err| AgentBrokerError::RunnerWakeupFailed(format!("runner ensure_worker failed: {err}")))?;
        self.runner_wakeups.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, BrokerStoreSnapshot>, AgentBrokerError> {
        self.state
            .lock()
            .map_err(|_| AgentBrokerError::Internal("agent broker lock poisoned".to_owned()))
    }
}

fn trim_non_empty(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|s| !s.is_empty()).map(ToOwned::to_owned)
}

fn require_non_empty(value: &str, field: &str) -> Result<String, AgentBrokerError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(AgentBrokerError::InvalidRequest(format!("{field} is required")));
    }
    Ok(trimmed.to_owned())
}

fn validate_session_id(raw: &str) -> Result<SessionId, AgentBrokerError> {
    SessionId::try_from(raw)
        .map_err(|err| AgentBrokerError::InvalidRequest(format!("invalid sessionId `{raw}`: {err}")))
}

fn next_seq(snap: &mut BrokerStoreSnapshot) -> u64 {
    snap.next_seq = snap.next_seq.saturating_add(1);
    snap.next_seq
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn inbox_or_default(snap: &BrokerStoreSnapshot, session_id: &str) -> InboxSettings {
    snap.inboxes
        .get(session_id)
        .cloned()
        .unwrap_or_else(|| InboxSettings::default_for(session_id, 0))
}

fn set_message_blocked(snap: &mut BrokerStoreSnapshot, msg_id: &str, reason: &str) {
    if let Some(m) = snap.messages.get_mut(msg_id) {
        m.status = AgentMessageStatus::Blocked;
        m.blocked_reason = Some(reason.to_owned());
    }
}

fn block_matching_messages<F>(snap: &mut BrokerStoreSnapshot, predicate: F, reason: &str) -> usize
where
    F: Fn(&AgentMessage) -> bool,
{
    let mut blocked = 0usize;
    for msg in snap.messages.values_mut() {
        if predicate(msg) {
            msg.status = AgentMessageStatus::Blocked;
            msg.blocked_reason = Some(reason.to_owned());
            blocked += 1;
        }
    }
    blocked
}

fn collect_released_held_ids(snap: &mut BrokerStoreSnapshot, recipient_id: &str) -> Vec<String> {
    let held_ids: Vec<String> = snap
        .messages
        .values()
        .filter(|m| m.recipient_session_id == recipient_id && m.status == AgentMessageStatus::Held)
        .map(|m| m.msg_id.clone())
        .collect();
    let mut release_ids = Vec::new();
    for id in held_ids {
        let Some(msg) = snap.messages.get(&id).cloned() else {
            continue;
        };
        if is_pair_still_authorized(snap, &msg.sender_session_id, &msg.recipient_session_id, &msg.network_id) {
            if let Some(m) = snap.messages.get_mut(&id) {
                m.status = AgentMessageStatus::Pending;
            }
            release_ids.push(id);
        } else {
            set_message_blocked(snap, &id, "network membership revoked");
        }
    }
    release_ids
}

fn validate_peer_list_caller(caller: &SessionNetworkRecord) -> Result<(), AgentBrokerError> {
    if !caller.active {
        return Err(AgentBrokerError::UnauthorizedNetwork(format!(
            "session `{}` is not active",
            caller.session_id
        )));
    }
    if caller.is_child && !caller.allow_network_tools {
        return Err(AgentBrokerError::ChildSenderForbidden(
            "child sessions cannot list or reach agent network peers".to_owned(),
        ));
    }
    Ok(())
}

fn collect_authorized_peers(snap: &BrokerStoreSnapshot, caller: &SessionNetworkRecord) -> Vec<PeerSessionView> {
    if caller.network_id.is_empty() && !caller.admin {
        return Vec::new();
    }
    let can_stop = !caller.is_child || caller.allow_stop;
    snap.sessions
        .values()
        .filter(|peer| {
            peer.session_id != caller.session_id
                && peer.active
                && (caller.admin || (!caller.network_id.is_empty() && caller.network_id == peer.network_id))
        })
        .map(|peer| {
            let inbox = inbox_or_default(snap, &peer.session_id);
            PeerSessionView {
                session_id: peer.session_id.clone(),
                display_name: peer.display_name.clone(),
                place_id: peer.place_id.clone(),
                network_id: peer.network_id.clone(),
                inbox_enabled: inbox.enabled,
                inbox_held: inbox.held,
                replies_only: inbox.replies_only,
                can_stop,
            }
        })
        .collect()
}

fn check_recipient_inbox(
    snap: &BrokerStoreSnapshot,
    sender_id: &str,
    recipient_id: &str,
) -> Result<InboxSettings, AgentBrokerError> {
    let inbox = inbox_or_default(snap, recipient_id);
    if !inbox.enabled {
        return Err(AgentBrokerError::InboxDisabled(format!(
            "recipient `{recipient_id}` inbox is disabled"
        )));
    }
    let sender_is_admin = snap.sessions.get(sender_id).is_some_and(|s| s.admin);
    if inbox.replies_only && !sender_is_admin {
        return Err(AgentBrokerError::RepliesOnlyInbox(format!(
            "recipient `{recipient_id}` inbox accepts replies only"
        )));
    }
    Ok(inbox)
}

struct NewMessageDraft<'a> {
    sender_id: String,
    recipient_id: String,
    network_id: String,
    kind: AgentMessageKind,
    payload: String,
    requested_corr: Option<&'a str>,
    held: bool,
}

fn build_new_message(
    snap: &mut BrokerStoreSnapshot,
    draft: NewMessageDraft<'_>,
) -> Result<AgentMessage, AgentBrokerError> {
    let seq = next_seq(snap);
    let correlation_id = trim_non_empty(draft.requested_corr).unwrap_or_else(|| format!("corr-{seq}"));
    let corr_taken = snap
        .messages
        .values()
        .any(|m| m.correlation_id == correlation_id && m.kind == AgentMessageKind::Ask);
    if corr_taken {
        return Err(AgentBrokerError::InvalidRequest(format!(
            "correlationId `{correlation_id}` is already in use"
        )));
    }
    Ok(AgentMessage {
        msg_id: format!("msg-{seq}"),
        correlation_id,
        sender_session_id: draft.sender_id,
        recipient_session_id: draft.recipient_id,
        network_id: draft.network_id,
        kind: draft.kind,
        status: if draft.held {
            AgentMessageStatus::Held
        } else {
            AgentMessageStatus::Pending
        },
        created_at_ms: now_ms(),
        delivered_at_ms: None,
        answered_at_ms: None,
        payload: draft.payload,
        answer_payload: None,
        blocked_reason: None,
    })
}

fn find_ask_for_reply(
    snap: &BrokerStoreSnapshot,
    correlation_id: &str,
    sender_id: &str,
) -> Result<AgentMessage, AgentBrokerError> {
    let ask = snap
        .messages
        .values()
        .find(|m| m.correlation_id == correlation_id && m.kind == AgentMessageKind::Ask)
        .cloned()
        .ok_or_else(|| AgentBrokerError::AskNotFound(format!("ask `{correlation_id}` not found")))?;

    if ask.recipient_session_id != sender_id {
        return Err(AgentBrokerError::UnauthorizedNetwork(format!(
            "session `{sender_id}` is not the recipient of ask `{correlation_id}`"
        )));
    }
    if ask.sender_session_id == sender_id {
        return Err(AgentBrokerError::SelfDeliveryForbidden(
            "cannot reply to self".to_owned(),
        ));
    }
    match ask.status {
        AgentMessageStatus::Answered => Err(AgentBrokerError::AlreadyAnswered(format!(
            "ask `{correlation_id}` was already answered"
        ))),
        AgentMessageStatus::Blocked => Err(AgentBrokerError::LateResponse(format!(
            "ask `{correlation_id}` is closed or revoked"
        ))),
        AgentMessageStatus::Pending | AgentMessageStatus::Held => Err(AgentBrokerError::LateResponse(format!(
            "ask `{correlation_id}` has not been delivered yet"
        ))),
        AgentMessageStatus::Delivered => Ok(ask),
    }
}

fn classify_message_for_redelivery(
    snap: &mut BrokerStoreSnapshot,
    id: &str,
    pending_ids: &mut Vec<String>,
    report: &mut ReconcileRedeliveryReport,
) {
    let Some(msg) = snap.messages.get(id).cloned() else {
        return;
    };
    match msg.status {
        AgentMessageStatus::Pending => {
            if !is_pair_still_authorized(snap, &msg.sender_session_id, &msg.recipient_session_id, &msg.network_id) {
                set_message_blocked(snap, id, "network membership revoked");
                report.blocked += 1;
                return;
            }
            let inbox = inbox_or_default(snap, &msg.recipient_session_id);
            if !inbox.enabled {
                set_message_blocked(snap, id, "inbox disabled");
                report.blocked += 1;
            } else if inbox.held {
                if let Some(m) = snap.messages.get_mut(id) {
                    m.status = AgentMessageStatus::Held;
                }
                report.held += 1;
            } else {
                pending_ids.push(id.to_owned());
            }
        }
        AgentMessageStatus::Held => {
            if !is_pair_still_authorized(snap, &msg.sender_session_id, &msg.recipient_session_id, &msg.network_id) {
                set_message_blocked(snap, id, "network membership revoked");
                report.blocked += 1;
            } else {
                report.held += 1;
            }
        }
        AgentMessageStatus::Delivered | AgentMessageStatus::Answered | AgentMessageStatus::Blocked => {
            report.unchanged += 1;
        }
    }
}

fn build_status_view(snap: &BrokerStoreSnapshot, runner_wakeups: u64) -> BrokerStatusView {
    let mut view = BrokerStatusView {
        active_sessions: snap.sessions.values().filter(|s| s.active).count(),
        total_messages: snap.messages.len(),
        pending_messages: 0,
        held_messages: 0,
        delivered_messages: 0,
        answered_messages: 0,
        blocked_messages: 0,
        runner_wakeups,
    };
    for m in snap.messages.values() {
        match m.status {
            AgentMessageStatus::Pending => view.pending_messages += 1,
            AgentMessageStatus::Held => view.held_messages += 1,
            AgentMessageStatus::Delivered => view.delivered_messages += 1,
            AgentMessageStatus::Answered => view.answered_messages += 1,
            AgentMessageStatus::Blocked => view.blocked_messages += 1,
        }
    }
    view
}

fn authorize_sender_recipient(
    snap: &BrokerStoreSnapshot,
    sender_id: &str,
    recipient_id: &str,
    require_stop: bool,
) -> Result<String, AgentBrokerError> {
    let sender = snap
        .sessions
        .get(sender_id)
        .ok_or_else(|| AgentBrokerError::SessionNotFound(format!("sender session `{sender_id}` not found")))?;
    let recipient = snap
        .sessions
        .get(recipient_id)
        .ok_or_else(|| AgentBrokerError::SessionNotFound(format!("recipient session `{recipient_id}` not found")))?;

    if !sender.active || !recipient.active {
        return Err(AgentBrokerError::UnauthorizedNetwork(
            "sender and recipient must both be active sessions".to_owned(),
        ));
    }
    if sender.is_child && !sender.allow_network_tools {
        return Err(AgentBrokerError::ChildSenderForbidden(
            "child session lacks main-agent network permission".to_owned(),
        ));
    }
    if require_stop && sender.is_child && !sender.allow_stop {
        return Err(AgentBrokerError::StopForbidden(
            "child session lacks stop permission".to_owned(),
        ));
    }

    if !sender.network_id.is_empty() && sender.network_id == recipient.network_id {
        return Ok(sender.network_id.clone());
    }
    if sender.admin && !recipient.network_id.is_empty() {
        return Ok(recipient.network_id.clone());
    }
    Err(AgentBrokerError::UnauthorizedNetwork(format!(
        "sessions `{sender_id}` and `{recipient_id}` do not share an authorized network"
    )))
}

fn is_pair_still_authorized(
    snap: &BrokerStoreSnapshot,
    sender_id: &str,
    recipient_id: &str,
    expected_network_id: &str,
) -> bool {
    let (Some(sender), Some(recipient)) = (snap.sessions.get(sender_id), snap.sessions.get(recipient_id)) else {
        return false;
    };
    if !sender.active || !recipient.active || expected_network_id.is_empty() {
        return false;
    }
    let same_net = sender.network_id == expected_network_id && recipient.network_id == expected_network_id;
    let admin_override = sender.admin && recipient.network_id == expected_network_id;
    same_net || admin_override
}

fn open_ask_targets<'a>(snap: &'a BrokerStoreSnapshot, from: &'a str) -> impl Iterator<Item = &'a str> {
    snap.messages
        .values()
        .filter(move |m| m.kind == AgentMessageKind::Ask && m.status.is_open_ask() && m.sender_session_id == from)
        .map(|m| m.recipient_session_id.as_str())
}

fn creates_ask_cycle(snap: &BrokerStoreSnapshot, sender_id: &str, recipient_id: &str) -> bool {
    if sender_id == recipient_id {
        return true;
    }
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(recipient_id.to_owned());
    queue.push_back(recipient_id.to_owned());

    while let Some(current) = queue.pop_front() {
        for next in open_ask_targets(snap, &current) {
            if next == sender_id {
                return true;
            }
            if visited.insert(next.to_owned()) {
                queue.push_back(next.to_owned());
            }
        }
    }
    false
}

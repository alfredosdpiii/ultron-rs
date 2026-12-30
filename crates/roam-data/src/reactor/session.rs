//! Per-link Chord v6 protocol session loop enforcing `NoDeltaBeforeSnapshot`, `ContiguousOrReset`, and `BoundedQueues`.

use super::calls::{
    CallAdmission, CallCancelToken, CallHandler, CallInvocation, CallTracker, SettledCallOutcome, chord_wire_error,
    resolve_reply,
};
use super::contract::ContractDeclaration;
use super::{ReactorShared, SessionEvent, event_channel_for, view_id_for};
use crate::link::compression::{Compression, RawDeflateCompression, open_part_json, origin_part_value};
use crate::link::{Link, LinkError, LinkReceiver, LinkSender};
use crate::view::DeltaLookup;
use chord_delta::{Encoder, Op, PendingOps, PendingTake};
use roam_core::wire::{
    BoundEntry, BoundMember, CallPayload, CauseKind, ChordErrorCode, ChordErrorReason, ChordFrame, ChordMessage,
    EventEntry, FailureCause, HelloPayload, HoldPayload, PROTOCOL_VERSION, ResultPayload, StateEntry, StateMember,
    WirePart,
};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;

struct MemberSub {
    member_index: u64,
    member_name: String,
    view_id: String,
    cursor_rev: u64,
    encoder: Encoder,
}

struct EventMemberBinding {
    member_index: u64,
    subscriber_id: u64,
}

struct ActiveHold {
    hold_id: u64,
    origin: Option<u64>,
    contract_name: String,
    hold_payload: Box<HoldPayload>,
    granted_indices: Vec<u64>,
    state_members: Vec<MemberSub>,
    method_names: Vec<String>,
    event_bindings: Vec<EventMemberBinding>,
    snapshot_sent: bool,
    dirty: bool,
    force_resnapshot: bool,
}

struct CallDone {
    origin: Option<u64>,
    call_id: u64,
    outcome: Option<SettledCallOutcome>,
}

pub(crate) struct SessionInit {
    pub(crate) session_id: u64,
    pub(crate) shared: Arc<ReactorShared>,
    pub(crate) link: Link,
    pub(crate) event_rx: mpsc::Receiver<SessionEvent>,
    pub(crate) overflow_flag: Arc<AtomicBool>,
}

/// Drives one connected peer link from `hello` handshake through reactive holds, calls, and teardown.
pub(crate) struct SessionRunner {
    session_id: u64,
    shared: Arc<ReactorShared>,
    sender: LinkSender,
    receiver: LinkReceiver,
    event_rx: mpsc::Receiver<SessionEvent>,
    overflow_flag: Arc<AtomicBool>,
    call_done_tx: mpsc::Sender<CallDone>,
    call_done_rx: mpsc::Receiver<CallDone>,
    holds: HashMap<(u64, u64), ActiveHold>,
    reported_holds: usize,
    calls: CallTracker,
    in_flight: usize,
    outbound_queue: VecDeque<ChordFrame>,
    compressor: RawDeflateCompression,
}

impl SessionRunner {
    pub(crate) fn new(init: SessionInit) -> Self {
        let (sender, receiver) = init.link.split();
        let window = init.shared.config.call_window as usize;
        let (call_done_tx, call_done_rx) = mpsc::channel(window.max(16));
        Self {
            session_id: init.session_id,
            shared: init.shared,
            sender,
            receiver,
            event_rx: init.event_rx,
            overflow_flag: init.overflow_flag,
            call_done_tx,
            call_done_rx,
            holds: HashMap::new(),
            reported_holds: 0,
            calls: CallTracker::new(window),
            in_flight: 0,
            outbound_queue: VecDeque::new(),
            compressor: RawDeflateCompression,
        }
    }

    pub(crate) async fn run(mut self) -> Result<(), LinkError> {
        let handshake_res = self.perform_handshake().await;
        if let Err(err) = handshake_res {
            self.teardown();
            return Err(err);
        }
        let loop_res = self.event_loop().await;
        self.teardown();
        loop_res
    }

    fn sync_hold_count(&mut self) {
        let current = self.holds.len();
        if current > self.reported_holds {
            self.shared
                .stats
                .active_holds
                .fetch_add(current - self.reported_holds, Ordering::Relaxed);
        } else if self.reported_holds > current {
            self.shared
                .stats
                .active_holds
                .fetch_sub(self.reported_holds - current, Ordering::Relaxed);
        }
        self.reported_holds = current;
    }

    fn teardown(&mut self) {
        self.calls.cancel_all();
        self.holds.clear();
        self.sync_hold_count();
        self.outbound_queue.clear();
        self.sender.close();
        self.receiver.close();
        self.shared.remove_session(self.session_id);
    }

    async fn perform_handshake(&mut self) -> Result<(), LinkError> {
        let server_hello = ChordFrame::new(ChordMessage::Hello(HelloPayload {
            protocol: u64::from(PROTOCOL_VERSION),
            incarnation: self.shared.config.incarnation.clone(),
            calls: Some(self.shared.config.call_window),
        }));
        self.sender.send_frame(&server_hello).await?;

        let Some(peer_frame) = self.receiver.recv_frame().await? else {
            return Err(LinkError::Closed);
        };
        match peer_frame.message {
            ChordMessage::Hello(hello) => {
                hello.validate().map_err(LinkError::Codec)?;
                Ok(())
            }
            other => Err(LinkError::Protocol(format!(
                "expected hello as first frame, got {}",
                other.kind_name()
            ))),
        }
    }

    async fn event_loop(&mut self) -> Result<(), LinkError> {
        loop {
            tokio::select! {
                biased;
                frame = self.receiver.recv_frame() => {
                    let Some(frame) = frame? else {
                        return Ok(());
                    };
                    self.handle_peer_frame(frame).await?;
                }
                done = self.call_done_rx.recv() => {
                    if let Some(done) = done {
                        self.handle_call_done(done).await?;
                    }
                }
                ev = self.event_rx.recv() => {
                    match ev {
                        Some(SessionEvent::ReevaluateAdmission { done }) => {
                            let revoked = self.reevaluate_admission().await?;
                            if done.send(revoked).is_err() {
                                // Barrier receiver dropped; revocation already flushed on the link.
                            }
                        }
                        Some(SessionEvent::ViewChanged { view_id }) => {
                            self.mark_view_dirty(&view_id);
                            self.flush_dirty_holds().await?;
                        }
                        Some(SessionEvent::EventsPending) => {
                            self.flush_pending_events().await?;
                        }
                        Some(SessionEvent::Shutdown) | None => return Ok(()),
                    }
                }
            }
        }
    }

    async fn handle_peer_frame(&mut self, frame: ChordFrame) -> Result<(), LinkError> {
        let origin = frame.origin;
        match frame.message {
            ChordMessage::Hold(payload) => self.handle_hold(origin, *payload).await?,
            ChordMessage::Release { hold } => {
                if let Some(removed) = self.holds.remove(&(origin.unwrap_or(0), hold)) {
                    self.sync_hold_count();
                    let mut bus = self.shared.lock_events();
                    for binding in removed.event_bindings {
                        bus.unsubscribe(binding.subscriber_id);
                    }
                }
            }
            ChordMessage::Call(payload) => self.handle_call(origin, payload).await?,
            ChordMessage::Abort { call } => {
                if self.calls.abort(origin, call) {
                    self.shared.stats.calls_aborted.fetch_add(1, Ordering::Relaxed);
                }
            }
            ChordMessage::Ack { events: None } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.drain_outbound_queue().await?;
                self.flush_dirty_holds().await?;
            }
            ChordMessage::Ping => {
                self.sender.send_frame(&ChordFrame::new(ChordMessage::Pong)).await?;
            }
            ChordMessage::Hello(_) => {
                return Err(LinkError::Protocol("unexpected duplicate hello frame".to_owned()));
            }
            ChordMessage::Ack { events: Some(_) } | ChordMessage::Pong | ChordMessage::Follow { .. } => {}
            _ => {}
        }
        Ok(())
    }

    async fn handle_hold(&mut self, origin: Option<u64>, payload: HoldPayload) -> Result<(), LinkError> {
        let Some(contract) = self.shared.get_contract(&payload.type_name) else {
            return self
                .send_failed(
                    origin,
                    payload.hold,
                    CauseKind::Broken,
                    ChordErrorCode::Invalid,
                    Some(ChordErrorReason::HostAddress),
                    format!("unknown contract '{}'", payload.type_name),
                )
                .await;
        };
        let decision = match contract.admit(&payload) {
            Ok(decision) => decision,
            Err(cause) => {
                return self
                    .sender
                    .send_frame(&ChordFrame {
                        origin,
                        trace: None,
                        message: ChordMessage::Failed {
                            hold: payload.hold,
                            cause: *cause,
                            retry_in: None,
                        },
                    })
                    .await;
            }
        };

        let (state_members, bound_members) = self.build_snapshot_members(&contract, &decision.state_members)?;
        let bound_frame = ChordFrame {
            origin,
            trace: None,
            message: ChordMessage::Bound {
                holds: vec![BoundEntry {
                    hold: payload.hold,
                    granted: decision.granted_indices.clone(),
                    members: bound_members,
                    failed: Vec::new(),
                    follows: None,
                }],
            },
        };
        let event_bindings = self.bind_hold_events(&contract.name, &decision.event_names);
        let hold_id = payload.hold;
        self.holds.insert(
            (origin.unwrap_or(0), hold_id),
            ActiveHold {
                hold_id,
                origin,
                contract_name: contract.name,
                hold_payload: Box::new(payload),
                granted_indices: decision.granted_indices,
                state_members,
                method_names: decision.method_names,
                event_bindings,
                snapshot_sent: true,
                dirty: false,
                force_resnapshot: false,
            },
        );
        self.sync_hold_count();
        self.shared.stats.snapshots_sent.fetch_add(1, Ordering::Relaxed);
        self.send_windowed_frame(bound_frame, true).await
    }

    fn resolve_member_snapshot(&self, contract: &ContractDeclaration, member_name: &str) -> (String, u64, Value) {
        let views = self.shared.lock_views();
        let scoped_id = view_id_for(&contract.name, member_name);
        if let Some((rev, val)) = views.snapshot(&scoped_id) {
            return (scoped_id, rev, val);
        }
        if let Some((rev, val)) = views.snapshot(member_name) {
            return (member_name.to_owned(), rev, val);
        }
        (scoped_id, 0, contract.default_state_value(member_name))
    }

    fn build_snapshot_members(
        &self,
        contract: &ContractDeclaration,
        member_names: &[String],
    ) -> Result<(Vec<MemberSub>, Vec<BoundMember>), LinkError> {
        let mut subs = Vec::with_capacity(member_names.len());
        let mut bound = Vec::with_capacity(member_names.len());
        for (idx, name) in member_names.iter().enumerate() {
            let (view_id, cursor_rev, value) = self.resolve_member_snapshot(contract, name);
            bound.push(BoundMember {
                member: idx as u64,
                value: self.encode_part(&value)?,
            });
            subs.push(MemberSub {
                member_index: idx as u64,
                member_name: name.clone(),
                view_id,
                cursor_rev,
                encoder: Encoder::default(),
            });
        }
        Ok((subs, bound))
    }

    fn encode_part(&self, value: &Value) -> Result<WirePart, LinkError> {
        let comp: Option<&dyn Compression> = self
            .shared
            .config
            .compression
            .then_some(&self.compressor as &dyn Compression);
        let part = origin_part_value(value, comp).map_err(LinkError::Codec)?;
        if part.is_deflated() {
            self.shared.stats.compressed_parts_sent.fetch_add(1, Ordering::Relaxed);
        }
        Ok(part)
    }

    fn bind_hold_events(&self, contract_name: &str, event_names: &[String]) -> Vec<EventMemberBinding> {
        if event_names.is_empty() {
            return Vec::new();
        }
        let mut bus = self.shared.lock_events();
        let mut bindings = Vec::with_capacity(event_names.len());
        for (idx, name) in event_names.iter().enumerate() {
            let channel = event_channel_for(contract_name, name);
            if let Ok(handle) = bus.subscribe(channel, self.session_id) {
                bindings.push(EventMemberBinding {
                    member_index: idx as u64,
                    subscriber_id: handle.subscriber_id,
                });
            }
        }
        bindings
    }

    async fn flush_pending_events(&mut self) -> Result<(), LinkError> {
        let drained = self.shared.lock_events().drain_link(self.session_id, 256);
        if drained.is_empty() {
            return Ok(());
        }
        let mut sub_route: HashMap<u64, (Option<u64>, u64, u64)> = HashMap::new();
        for hold in self.holds.values() {
            for binding in &hold.event_bindings {
                sub_route.insert(binding.subscriber_id, (hold.origin, hold.hold_id, binding.member_index));
            }
        }

        let mut by_origin: HashMap<Option<u64>, Vec<EventEntry>> = HashMap::new();
        for (sub_id, frame) in drained {
            let Some(&(origin, hold_id, member_index)) = sub_route.get(&sub_id) else {
                continue;
            };
            let encoded = self.encode_part(&frame.payload)?;
            by_origin.entry(origin).or_default().push(EventEntry {
                hold: hold_id,
                member: member_index,
                at: frame.emitted_at_ms,
                value: encoded,
            });
        }

        for (origin, events) in by_origin {
            if events.is_empty() {
                continue;
            }
            let count = events.len() as u64;
            let frame = ChordFrame {
                origin,
                trace: None,
                message: ChordMessage::Event { events },
            };
            self.sender.send_frame(&frame).await?;
            self.shared.stats.events_sent.fetch_add(count, Ordering::Relaxed);
        }
        Ok(())
    }

    fn mark_view_dirty(&mut self, view_id: &str) {
        for hold in self.holds.values_mut() {
            if hold.state_members.iter().any(|m| m.view_id == view_id) {
                hold.dirty = true;
            }
        }
    }

    async fn reevaluate_admission(&mut self) -> Result<usize, LinkError> {
        let keys: Vec<(u64, u64)> = self.holds.keys().copied().collect();
        let mut revoked = 0usize;
        for key in keys {
            let Some(hold) = self.holds.get(&key) else {
                continue;
            };
            let Some(contract) = self.shared.get_contract(&hold.contract_name) else {
                continue;
            };
            if let Err(cause) = contract.admit(&hold.hold_payload) {
                let Some(removed) = self.holds.remove(&key) else {
                    continue;
                };
                self.sync_hold_count();
                {
                    let mut bus = self.shared.lock_events();
                    for binding in removed.event_bindings {
                        bus.unsubscribe(binding.subscriber_id);
                    }
                }
                self.outbound_queue.retain(|frame| match &frame.message {
                    ChordMessage::State { holds } => !holds.iter().any(|entry| entry.hold == removed.hold_id),
                    ChordMessage::Bound { holds } => !holds.iter().any(|entry| entry.hold == removed.hold_id),
                    _ => true,
                });
                self.sender
                    .send_frame(&ChordFrame {
                        origin: removed.origin,
                        trace: None,
                        message: ChordMessage::Gone {
                            hold: removed.hold_id,
                            error: cause.error,
                        },
                    })
                    .await?;
                revoked += 1;
            }
        }
        Ok(revoked)
    }

    async fn flush_dirty_holds(&mut self) -> Result<(), LinkError> {
        if self.overflow_flag.swap(false, Ordering::AcqRel) {
            for hold in self.holds.values_mut() {
                hold.dirty = true;
                hold.force_resnapshot = true;
            }
        }
        let max_in_flight = self.shared.config.in_flight_window.max(1);
        let keys: Vec<(u64, u64)> = self
            .holds
            .iter()
            .filter_map(|(&k, h)| (h.snapshot_sent && (h.dirty || h.force_resnapshot)).then_some(k))
            .collect();

        for key in keys {
            if self.in_flight >= max_in_flight {
                break;
            }
            if let Some(frame) = self.prepare_hold_update(key)? {
                self.send_windowed_frame(frame, false).await?;
            }
        }
        Ok(())
    }

    fn prepare_hold_update(&mut self, key: (u64, u64)) -> Result<Option<ChordFrame>, LinkError> {
        let Some(hold) = self.holds.get(&key) else {
            return Ok(None);
        };
        if !hold.snapshot_sent {
            return Ok(None);
        }
        let need_reset = hold.force_resnapshot || self.has_retention_gap(hold);
        if need_reset {
            if self.shared.config.evict_on_overflow {
                let Some(removed) = self.holds.remove(&key) else {
                    return Ok(None);
                };
                self.sync_hold_count();
                self.shared.stats.evictions.fetch_add(1, Ordering::Relaxed);
                return Ok(Some(ChordFrame {
                    origin: removed.origin,
                    trace: None,
                    message: ChordMessage::Gone {
                        hold: removed.hold_id,
                        error: chord_wire_error(
                            ChordErrorCode::Unavailable,
                            None,
                            "slow subscriber evicted past retention bound",
                        ),
                    },
                }));
            }
            return self.build_resnapshot_frame(key).map(Some);
        }
        self.build_delta_frame(key)
    }

    fn has_retention_gap(&self, hold: &ActiveHold) -> bool {
        let views = self.shared.lock_views();
        hold.state_members.iter().any(|m| {
            matches!(
                views.delta_since(&m.view_id, m.cursor_rev),
                Some(DeltaLookup::RetentionGap { .. })
            )
        })
    }

    fn build_resnapshot_frame(&mut self, key: (u64, u64)) -> Result<ChordFrame, LinkError> {
        let Some(mut hold) = self.holds.remove(&key) else {
            return Err(LinkError::Protocol("missing hold during resnapshot".to_owned()));
        };
        let contract = self.shared.get_contract(&hold.contract_name);
        let snapshots: Vec<(u64, Value)> = {
            let views = self.shared.lock_views();
            hold.state_members
                .iter()
                .map(|m| {
                    views.snapshot(&m.view_id).unwrap_or_else(|| {
                        let default_v = contract
                            .as_ref()
                            .map_or(Value::Null, |c| c.default_state_value(&m.member_name));
                        (0, default_v)
                    })
                })
                .collect()
        };
        let mut bound_members = Vec::with_capacity(hold.state_members.len());
        for (member, (rev, val)) in hold.state_members.iter_mut().zip(snapshots) {
            member.cursor_rev = rev;
            member.encoder = Encoder::default();
            bound_members.push(BoundMember {
                member: member.member_index,
                value: self.encode_part(&val)?,
            });
        }
        hold.dirty = false;
        hold.force_resnapshot = false;
        let frame = ChordFrame {
            origin: hold.origin,
            trace: None,
            message: ChordMessage::Bound {
                holds: vec![BoundEntry {
                    hold: hold.hold_id,
                    granted: hold.granted_indices.clone(),
                    members: bound_members,
                    failed: Vec::new(),
                    follows: None,
                }],
            },
        };
        self.holds.insert(key, hold);
        self.shared.stats.resnapshots_sent.fetch_add(1, Ordering::Relaxed);
        Ok(frame)
    }

    fn collect_member_delta(&self, member: &mut MemberSub) -> Result<Option<StateMember>, LinkError> {
        let ops_to_encode = {
            let views = self.shared.lock_views();
            let Some(DeltaLookup::Contiguous { to_rev, batches, .. }) =
                views.delta_since(&member.view_id, member.cursor_rev)
            else {
                return Ok(None);
            };
            let ops = fold_batches(&batches, || views.snapshot(&member.view_id).map(|(_, v)| v));
            member.cursor_rev = to_rev;
            ops
        };
        let Some(ops) = ops_to_encode else {
            return Ok(None);
        };
        let wire_ops = Value::Array(member.encoder.encode(&ops));
        Ok(Some(StateMember {
            member: member.member_index,
            ops: self.encode_part(&wire_ops)?,
        }))
    }

    fn build_delta_frame(&mut self, key: (u64, u64)) -> Result<Option<ChordFrame>, LinkError> {
        let mut hold = match self.holds.remove(&key) {
            Some(h) => h,
            None => return Ok(None),
        };
        let mut state_members = Vec::new();
        let mut encode_err = None;
        for member in &mut hold.state_members {
            match self.collect_member_delta(member) {
                Ok(Some(sm)) => state_members.push(sm),
                Ok(None) => {}
                Err(err) => {
                    encode_err = Some(err);
                    break;
                }
            }
        }
        hold.dirty = false;
        let origin = hold.origin;
        let hold_id = hold.hold_id;
        self.holds.insert(key, hold);
        if let Some(err) = encode_err {
            return Err(err);
        }
        if state_members.is_empty() {
            return Ok(None);
        }
        self.shared.stats.deltas_sent.fetch_add(1, Ordering::Relaxed);
        Ok(Some(ChordFrame {
            origin,
            trace: None,
            message: ChordMessage::State {
                holds: vec![StateEntry {
                    hold: hold_id,
                    members: state_members,
                    failed: Vec::new(),
                    retired: Vec::new(),
                    fresh: Vec::new(),
                }],
            },
        }))
    }

    async fn send_windowed_frame(&mut self, frame: ChordFrame, bypass_window: bool) -> Result<(), LinkError> {
        let max_in_flight = self.shared.config.in_flight_window.max(1);
        let counts_in_flight = matches!(frame.message, ChordMessage::Bound { .. } | ChordMessage::State { .. });
        if !bypass_window && self.in_flight >= max_in_flight {
            if self.outbound_queue.len() >= self.shared.config.max_queue_frames.max(1) {
                self.outbound_queue.clear();
                self.overflow_flag.store(true, Ordering::Release);
                return Ok(());
            }
            self.outbound_queue.push_back(frame);
            return Ok(());
        }
        if counts_in_flight {
            self.in_flight += 1;
        }
        self.sender.send_frame(&frame).await
    }

    async fn drain_outbound_queue(&mut self) -> Result<(), LinkError> {
        let max_in_flight = self.shared.config.in_flight_window.max(1);
        while self.in_flight < max_in_flight {
            let Some(frame) = self.outbound_queue.pop_front() else {
                break;
            };
            if matches!(frame.message, ChordMessage::Bound { .. } | ChordMessage::State { .. }) {
                self.in_flight += 1;
            }
            self.sender.send_frame(&frame).await?;
        }
        Ok(())
    }

    async fn handle_call(&mut self, origin: Option<u64>, payload: CallPayload) -> Result<(), LinkError> {
        match self.calls.admit(origin, payload.call) {
            CallAdmission::DuplicateInFlight => {
                self.shared.stats.calls_deduped.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            CallAdmission::DuplicateSettled(outcome) => {
                self.shared.stats.calls_deduped.fetch_add(1, Ordering::Relaxed);
                self.send_call_outcome(origin, payload.call, outcome).await
            }
            CallAdmission::WindowExceeded => {
                let err = chord_wire_error(ChordErrorCode::Unavailable, None, "call window exceeded");
                self.send_call_outcome(origin, payload.call, SettledCallOutcome::Error(err))
                    .await
            }
            CallAdmission::Accepted(cancel) => self.dispatch_accepted_call(origin, payload, cancel).await,
        }
    }

    fn resolve_call_target(
        &self,
        origin: Option<u64>,
        payload: &CallPayload,
    ) -> Result<(String, String, CallHandler), SettledCallOutcome> {
        let key = (origin.unwrap_or(0), payload.hold);
        let Some((contract_name, method_name)) = self.holds.get(&key).and_then(|h| {
            h.method_names
                .get(payload.method as usize)
                .map(|m| (h.contract_name.clone(), m.clone()))
        }) else {
            return Err(SettledCallOutcome::Error(chord_wire_error(
                ChordErrorCode::Invalid,
                Some(ChordErrorReason::Member),
                "unknown hold or ungranted method",
            )));
        };
        let Some(handler) = self.shared.get_method(&contract_name, &method_name) else {
            return Err(SettledCallOutcome::Error(chord_wire_error(
                ChordErrorCode::Unavailable,
                None,
                format!("no handler for {contract_name}.{method_name}"),
            )));
        };
        Ok((contract_name, method_name, handler))
    }

    async fn dispatch_accepted_call(
        &mut self,
        origin: Option<u64>,
        payload: CallPayload,
        cancel: CallCancelToken,
    ) -> Result<(), LinkError> {
        let (contract_name, method_name, handler) = match self.resolve_call_target(origin, &payload) {
            Ok(target) => target,
            Err(outcome) => {
                self.calls.settle(origin, payload.call, outcome.clone());
                return self.send_call_outcome(origin, payload.call, outcome).await;
            }
        };
        let decoded_args = match payload.args {
            Some(part) => match open_part_json(&part, self.shared.config.part_limits, &self.compressor) {
                Ok(val) => Some(val),
                Err(err) => {
                    let outcome = SettledCallOutcome::Error(chord_wire_error(err.code, err.reason, err.message));
                    self.calls.settle(origin, payload.call, outcome.clone());
                    return self.send_call_outcome(origin, payload.call, outcome).await;
                }
            },
            None => None,
        };

        self.shared.stats.calls_executed.fetch_add(1, Ordering::Relaxed);
        let invocation = CallInvocation {
            link_id: self.session_id,
            origin,
            call_id: payload.call,
            hold_id: payload.hold,
            contract: contract_name,
            method: method_name,
            args: decoded_args,
            segments: payload.segments,
            cancel: cancel.clone(),
        };
        let done_tx = self.call_done_tx.clone();
        tokio::spawn(async move {
            let reply = handler(invocation).await;
            let outcome = resolve_reply(reply, &cancel).await;
            drop(
                done_tx
                    .send(CallDone {
                        origin,
                        call_id: payload.call,
                        outcome,
                    })
                    .await,
            );
        });
        Ok(())
    }

    async fn handle_call_done(&mut self, done: CallDone) -> Result<(), LinkError> {
        let Some(outcome) = done.outcome else {
            return Ok(());
        };
        if !self.calls.settle(done.origin, done.call_id, outcome.clone()) {
            return Ok(());
        }
        self.send_call_outcome(done.origin, done.call_id, outcome).await
    }

    async fn send_call_outcome(
        &self,
        origin: Option<u64>,
        call_id: u64,
        outcome: SettledCallOutcome,
    ) -> Result<(), LinkError> {
        let message = match outcome {
            SettledCallOutcome::Result(val) => ChordMessage::Result(ResultPayload {
                call: call_id,
                value: val.as_ref().map(|v| self.encode_part(v)).transpose()?,
                segments: None,
            }),
            SettledCallOutcome::ResultWithSegments { value, segments } => ChordMessage::Result(ResultPayload {
                call: call_id,
                value: value.as_ref().map(|v| self.encode_part(v)).transpose()?,
                segments: Some(segments),
            }),
            SettledCallOutcome::Error(error) => ChordMessage::Error { call: call_id, error },
        };
        self.sender
            .send_frame(&ChordFrame {
                origin,
                trace: None,
                message,
            })
            .await
    }

    async fn send_failed(
        &self,
        origin: Option<u64>,
        hold: u64,
        kind: CauseKind,
        code: ChordErrorCode,
        reason: Option<ChordErrorReason>,
        message: String,
    ) -> Result<(), LinkError> {
        let frame = ChordFrame {
            origin,
            trace: None,
            message: ChordMessage::Failed {
                hold,
                cause: FailureCause {
                    kind,
                    error: chord_wire_error(code, reason, message),
                },
                retry_in: None,
            },
        };
        self.sender.send_frame(&frame).await
    }
}

fn fold_batches(batches: &[(u64, Vec<Op>)], snapshot: impl FnOnce() -> Option<Value>) -> Option<Vec<Op>> {
    let mut folded = PendingOps::new();
    for (_, ops) in batches {
        folded.push(ops);
    }
    match folded.take() {
        PendingTake::Ops(ops) if !ops.is_empty() => Some(ops),
        PendingTake::Ops(_) => None,
        PendingTake::Replace => snapshot().map(|snap| vec![Op::Replace(snap)]),
    }
}

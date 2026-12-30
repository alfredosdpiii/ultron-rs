//! Chord v6 sync client over any [`Link`] (in-memory or loopback `/chord` WebSocket).

use crate::link::compression::{Compression, RawDeflateCompression, open_part_json, origin_part_value};
use crate::link::{Link, LinkError, WsConfig, connect_ws};
use chord_delta::{Decoder, apply_immutable};
use roam_core::wire::{
    BoundEntry, CallPayload, ChordFrame, ChordMessage, FailureCause, HelloPayload, HoldPayload, PROTOCOL_VERSION,
    PartLimits, StateEntry, WireAddress, WireError,
};
use serde_json::Value;
use std::collections::HashMap;
use std::net::SocketAddr;

/// One decoded transient event delivered via `ChordMessage::Event` (`0x12`).
#[derive(Clone, Debug, PartialEq)]
pub struct DeliveredEvent {
    pub hold: u64,
    pub member: u64,
    pub at: u64,
    pub value: Value,
}

/// High-level event decoded by [`ChordSyncClient`].
#[derive(Clone, Debug, PartialEq)]
pub enum ClientEvent {
    Bound {
        hold: u64,
        members: HashMap<u64, Value>,
        is_resnapshot: bool,
    },
    State {
        hold: u64,
        members: HashMap<u64, Value>,
    },
    Events(Vec<DeliveredEvent>),
    Failed {
        hold: u64,
        cause: FailureCause,
    },
    Gone {
        hold: u64,
        error: WireError,
    },
    Result {
        call: u64,
        value: Option<Value>,
    },
    ResultSegments {
        call: u64,
        value: Option<Value>,
        segments: Vec<Vec<u8>>,
    },
    Error {
        call: u64,
        error: WireError,
    },
    Pong,
}

#[derive(Default)]
struct ReplicaMember {
    value: Value,
    decoder: Decoder,
    bound_once: bool,
}

/// Parameters for issuing a Chord v6 `hold` frame, optionally carrying a caller principal.
pub struct HoldRequest<'a> {
    pub hold_id: u64,
    pub type_name: String,
    pub version: u64,
    pub fingerprint: String,
    pub params: &'a Value,
    pub address: WireAddress,
    pub principal: Option<serde_json::Map<String, Value>>,
}

/// Client-side Chord v6 session managing replicas, per-member delta decoders, calls, and ack flow control.
pub struct ChordSyncClient {
    link: Link,
    server_incarnation: String,
    server_call_window: Option<u64>,
    compression: bool,
    part_limits: PartLimits,
    auto_ack: bool,
    compressor: RawDeflateCompression,
    replicas: HashMap<(u64, u64), ReplicaMember>,
    bound_holds: HashMap<u64, bool>,
    resnapshot_count: u64,
    delta_count: u64,
    deflated_parts_received: u64,
}

impl ChordSyncClient {
    /// Complete the Chord v6 `hello` handshake over `link`.
    pub async fn connect(
        mut link: Link,
        incarnation: impl Into<String>,
        compression: bool,
        part_limits: PartLimits,
    ) -> Result<Self, LinkError> {
        let client_hello = ChordFrame::new(ChordMessage::Hello(HelloPayload {
            protocol: u64::from(PROTOCOL_VERSION),
            incarnation: incarnation.into(),
            calls: Some(64),
        }));
        link.send_frame(&client_hello).await?;

        let Some(peer_frame) = link.recv_frame().await? else {
            return Err(LinkError::Closed);
        };
        let (server_incarnation, server_call_window) = match peer_frame.message {
            ChordMessage::Hello(hello) => {
                hello.validate().map_err(LinkError::Codec)?;
                (hello.incarnation, hello.calls)
            }
            other => {
                return Err(LinkError::Protocol(format!(
                    "expected server hello, got {}",
                    other.kind_name()
                )));
            }
        };

        Ok(Self {
            link,
            server_incarnation,
            server_call_window,
            compression,
            part_limits,
            auto_ack: true,
            compressor: RawDeflateCompression,
            replicas: HashMap::new(),
            bound_holds: HashMap::new(),
            resnapshot_count: 0,
            delta_count: 0,
            deflated_parts_received: 0,
        })
    }

    /// Connect over loopback `/chord` WebSocket and complete the `hello` handshake.
    pub async fn connect_ws(
        addr: SocketAddr,
        ws_config: &WsConfig,
        incarnation: impl Into<String>,
        compression: bool,
        part_limits: PartLimits,
    ) -> Result<Self, LinkError> {
        let link = connect_ws(addr, ws_config).await?;
        Self::connect(link, incarnation, compression, part_limits).await
    }

    pub fn set_auto_ack(&mut self, auto_ack: bool) {
        self.auto_ack = auto_ack;
    }

    pub fn server_incarnation(&self) -> &str {
        &self.server_incarnation
    }

    pub fn server_call_window(&self) -> Option<u64> {
        self.server_call_window
    }

    pub fn resnapshot_count(&self) -> u64 {
        self.resnapshot_count
    }

    pub fn delta_count(&self) -> u64 {
        self.delta_count
    }

    pub fn deflated_parts_received(&self) -> u64 {
        self.deflated_parts_received
    }

    pub fn replica_value(&self, hold_id: u64, member_idx: u64) -> Option<&Value> {
        self.replicas.get(&(hold_id, member_idx)).map(|r| &r.value)
    }

    pub async fn send_hold(
        &self,
        hold_id: u64,
        type_name: impl Into<String>,
        version: u64,
        fingerprint: impl Into<String>,
        params: &Value,
        address: WireAddress,
    ) -> Result<(), LinkError> {
        self.send_hold_request(HoldRequest {
            hold_id,
            type_name: type_name.into(),
            version,
            fingerprint: fingerprint.into(),
            params,
            address,
            principal: None,
        })
        .await
    }

    pub async fn send_hold_request(&self, req: HoldRequest<'_>) -> Result<(), LinkError> {
        let comp: Option<&dyn Compression> = self.compression.then_some(&self.compressor as &dyn Compression);
        let part = origin_part_value(req.params, comp).map_err(LinkError::Codec)?;
        let frame = ChordFrame::new(ChordMessage::Hold(Box::new(HoldPayload {
            hold: req.hold_id,
            type_name: req.type_name,
            version: req.version,
            fingerprint: req.fingerprint,
            params: part,
            address: req.address,
            principal: req.principal,
            incarnation: None,
            chain: None,
            limit: None,
            follows: None,
            rebind: false,
        })));
        self.link.send_frame(&frame).await
    }

    pub async fn send_release(&mut self, hold_id: u64) -> Result<(), LinkError> {
        self.bound_holds.remove(&hold_id);
        self.replicas.retain(|&(h, _), _| h != hold_id);
        self.link
            .send_frame(&ChordFrame::new(ChordMessage::Release { hold: hold_id }))
            .await
    }

    pub async fn send_call(
        &self,
        call_id: u64,
        hold_id: u64,
        method: u64,
        args: Option<&Value>,
    ) -> Result<(), LinkError> {
        self.send_call_raw(call_id, hold_id, method, args, None).await
    }

    pub async fn send_call_with_segments(
        &self,
        call_id: u64,
        hold_id: u64,
        method: u64,
        args: Option<&Value>,
        segments: Vec<Vec<u8>>,
    ) -> Result<(), LinkError> {
        self.send_call_raw(call_id, hold_id, method, args, Some(segments)).await
    }

    async fn send_call_raw(
        &self,
        call_id: u64,
        hold_id: u64,
        method: u64,
        args: Option<&Value>,
        segments: Option<Vec<Vec<u8>>>,
    ) -> Result<(), LinkError> {
        let comp: Option<&dyn Compression> = self.compression.then_some(&self.compressor as &dyn Compression);
        let encoded_args = match args {
            Some(v) => Some(origin_part_value(v, comp).map_err(LinkError::Codec)?),
            None => None,
        };
        let frame = ChordFrame::new(ChordMessage::Call(CallPayload {
            call: call_id,
            hold: hold_id,
            method,
            args: encoded_args,
            segments,
            old: false,
        }));
        self.link.send_frame(&frame).await
    }

    pub async fn send_abort(&self, call_id: u64) -> Result<(), LinkError> {
        self.link
            .send_frame(&ChordFrame::new(ChordMessage::Abort { call: call_id }))
            .await
    }

    pub async fn send_ack(&self) -> Result<(), LinkError> {
        self.link
            .send_frame(&ChordFrame::new(ChordMessage::Ack { events: None }))
            .await
    }

    pub async fn send_event_ack(&self, count: u64) -> Result<(), LinkError> {
        self.link
            .send_frame(&ChordFrame::new(ChordMessage::Ack {
                events: Some(count.max(1)),
            }))
            .await
    }

    pub async fn send_ping(&self) -> Result<(), LinkError> {
        self.link.send_frame(&ChordFrame::new(ChordMessage::Ping)).await
    }

    pub fn close(&mut self) {
        self.link.close();
    }

    /// Receive the next server frame, updating replicas and sending `Ack` automatically when `auto_ack` is set.
    pub async fn next_event(&mut self) -> Result<Option<ClientEvent>, LinkError> {
        let Some(frame) = self.link.recv_frame().await? else {
            return Ok(None);
        };
        match frame.message {
            ChordMessage::Bound { holds } => {
                let event = self.apply_bound_entries(holds)?;
                if self.auto_ack {
                    self.send_ack().await?;
                }
                Ok(Some(event))
            }
            ChordMessage::State { holds } => {
                let event = self.apply_state_entries(holds)?;
                if self.auto_ack {
                    self.send_ack().await?;
                }
                Ok(Some(event))
            }
            ChordMessage::Event { events } => self.handle_events_message(events).await.map(Some),
            ChordMessage::Failed { hold, cause, .. } => Ok(Some(ClientEvent::Failed { hold, cause })),
            ChordMessage::Gone { hold, error } => Ok(Some(ClientEvent::Gone { hold, error })),
            ChordMessage::Result(res) => self.decode_result_payload(res).map(Some),
            ChordMessage::Error { call, error } => Ok(Some(ClientEvent::Error { call, error })),
            ChordMessage::Pong => Ok(Some(ClientEvent::Pong)),
            ChordMessage::Ping => {
                self.link.send_frame(&ChordFrame::new(ChordMessage::Pong)).await?;
                Ok(Some(ClientEvent::Pong))
            }
            other => Err(LinkError::Protocol(format!(
                "unexpected server message '{}'",
                other.kind_name()
            ))),
        }
    }

    async fn handle_events_message(
        &mut self,
        events: Vec<roam_core::wire::EventEntry>,
    ) -> Result<ClientEvent, LinkError> {
        let mut decoded = Vec::with_capacity(events.len());
        for ev in events {
            if ev.value.is_deflated() {
                self.deflated_parts_received += 1;
            }
            let value = open_part_json(&ev.value, self.part_limits, &self.compressor).map_err(LinkError::Codec)?;
            decoded.push(DeliveredEvent {
                hold: ev.hold,
                member: ev.member,
                at: ev.at,
                value,
            });
        }
        if self.auto_ack && !decoded.is_empty() {
            self.send_event_ack(decoded.len() as u64).await?;
        }
        Ok(ClientEvent::Events(decoded))
    }

    fn decode_result_payload(&mut self, res: roam_core::wire::ResultPayload) -> Result<ClientEvent, LinkError> {
        let value = match res.value {
            Some(part) => {
                if part.is_deflated() {
                    self.deflated_parts_received += 1;
                }
                Some(open_part_json(&part, self.part_limits, &self.compressor).map_err(LinkError::Codec)?)
            }
            None => None,
        };
        Ok(match res.segments {
            Some(segments) => ClientEvent::ResultSegments {
                call: res.call,
                value,
                segments,
            },
            None => ClientEvent::Result { call: res.call, value },
        })
    }

    fn apply_bound_entries(&mut self, holds: Vec<BoundEntry>) -> Result<ClientEvent, LinkError> {
        let Some(entry) = holds.into_iter().next() else {
            return Err(LinkError::Protocol("empty bound message".to_owned()));
        };
        let is_resnapshot = self.bound_holds.insert(entry.hold, true).is_some();
        if is_resnapshot {
            self.resnapshot_count += 1;
        }
        let mut members = HashMap::new();
        for bm in entry.members {
            if bm.value.is_deflated() {
                self.deflated_parts_received += 1;
            }
            let val = open_part_json(&bm.value, self.part_limits, &self.compressor).map_err(LinkError::Codec)?;
            self.replicas.insert(
                (entry.hold, bm.member),
                ReplicaMember {
                    value: val.clone(),
                    decoder: Decoder::default(),
                    bound_once: true,
                },
            );
            members.insert(bm.member, val);
        }
        Ok(ClientEvent::Bound {
            hold: entry.hold,
            members,
            is_resnapshot,
        })
    }

    fn apply_state_entries(&mut self, holds: Vec<StateEntry>) -> Result<ClientEvent, LinkError> {
        let Some(entry) = holds.into_iter().next() else {
            return Err(LinkError::Protocol("empty state message".to_owned()));
        };
        let mut members = HashMap::new();
        for sm in entry.members {
            if sm.ops.is_deflated() {
                self.deflated_parts_received += 1;
            }
            let raw_ops = open_part_json(&sm.ops, self.part_limits, &self.compressor).map_err(LinkError::Codec)?;
            let wire_slice = raw_ops
                .as_array()
                .ok_or_else(|| LinkError::Protocol("state ops part is not a JSON array".to_owned()))?;
            let replica = self
                .replicas
                .get_mut(&(entry.hold, sm.member))
                .filter(|r| r.bound_once)
                .ok_or_else(|| {
                    LinkError::Protocol(format!(
                        "received delta for hold {} member {} before snapshot",
                        entry.hold, sm.member
                    ))
                })?;
            let decoded = replica
                .decoder
                .decode(wire_slice)
                .map_err(|err| LinkError::Protocol(format!("delta decode failed: {err}")))?;
            replica.value = apply_immutable(&replica.value, &decoded)
                .map_err(|err| LinkError::Protocol(format!("delta apply failed: {err}")))?;
            members.insert(sm.member, replica.value.clone());
        }
        self.delta_count += 1;
        Ok(ClientEvent::State {
            hold: entry.hold,
            members,
        })
    }
}

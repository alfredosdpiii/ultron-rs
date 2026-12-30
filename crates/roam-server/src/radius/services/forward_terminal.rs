//! Radius terminal reconnect adapter and `PortCarrier` forward adapter reusing
//! `crate::terminal_attach`, `crate::forward`, and `roam_core::ports::machine`.

use super::types::{
    RADIUS_CARRIER_ID, RADIUS_MACHINE_KIND, RadiusServiceError, RemoteAccessPolicy, SessionExecutionContext,
};
use crate::forward::carrier::{CarrierBinding, CarrierFuture, PortCarrier};
use crate::forward::types::{ForwardError, ForwardState, ForwardVisibility};
use crate::terminal_attach::types::{DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS, TerminalHandle, TerminalState};
use roam_core::id::{ForwardId, KindId, MachineId};
use roam_core::ports::machine::{ForwardOpen, ForwardPublic, ForwardRecord, PortCarrier as CorePortCarrier};
use roam_core::ports::plugins::BoxFuture;
use roam_core::wire::codec_error::ChordError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};
use tokio::net::TcpStream;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadiusTerminalSession {
    pub handle: TerminalHandle,
    pub session_id: String,
    pub reconnect_count: u32,
    pub auth_epoch: u64,
    pub gateway_channel: String,
}

#[derive(Default)]
pub struct RadiusTerminalPool {
    terminals: BTreeMap<String, RadiusTerminalSession>,
    seq: u64,
}

impl RadiusTerminalPool {
    pub fn active_count(&self) -> usize {
        self.terminals
            .values()
            .filter(|t| matches!(t.handle.state, TerminalState::Running))
            .count()
    }

    pub fn list(&self) -> Vec<RadiusTerminalSession> {
        self.terminals.values().cloned().collect()
    }

    pub fn get(&self, terminal_id: &str) -> Option<&RadiusTerminalSession> {
        self.terminals.get(terminal_id)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "explicit terminal attach parameters keep call sites clear"
    )]
    pub fn open_or_reconnect(
        &mut self,
        terminal_id: Option<&str>,
        machine_id: &str,
        command: Option<&str>,
        cwd: Option<&str>,
        ctx: &SessionExecutionContext,
        auth_epoch: u64,
        now_ms: u64,
    ) -> RadiusTerminalSession {
        if let Some(id) = terminal_id
            && let Some(existing) = self.terminals.get_mut(id)
            && matches!(existing.handle.state, TerminalState::Running)
            && existing.handle.machine_id == machine_id
        {
            existing.reconnect_count = existing.reconnect_count.saturating_add(1);
            existing.auth_epoch = auth_epoch;
            existing.handle.seq = existing.handle.seq.saturating_add(1);
            existing.handle.updated_at_ms = now_ms;
            return existing.clone();
        }

        self.seq = self.seq.saturating_add(1);
        let id = terminal_id
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| format!("rterm-{}", self.seq), str::to_owned);
        let mut write_grants = BTreeSet::new();
        write_grants.insert(ctx.principal_id.clone());
        let handle = TerminalHandle {
            id: id.clone(),
            machine_id: machine_id.to_owned(),
            pid: None,
            seq: 1,
            cols: DEFAULT_TERMINAL_COLS,
            rows: DEFAULT_TERMINAL_ROWS,
            owner_principal: ctx.principal_id.clone(),
            write_grants,
            state: TerminalState::Running,
            command: command.unwrap_or("sh").to_owned(),
            cwd: cwd.unwrap_or("/").to_owned(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        let session = RadiusTerminalSession {
            handle,
            session_id: ctx.session_id.clone(),
            reconnect_count: 0,
            auth_epoch,
            gateway_channel: format!("radius://terminal/{machine_id}/{id}"),
        };
        self.terminals.insert(id, session.clone());
        session
    }

    pub fn close_for_machine(&mut self, machine_id: &str, now_ms: u64) -> usize {
        let mut closed = 0;
        for term in self.terminals.values_mut() {
            if term.handle.machine_id == machine_id && matches!(term.handle.state, TerminalState::Running) {
                term.handle.state = TerminalState::Closed;
                term.handle.updated_at_ms = now_ms;
                closed += 1;
            }
        }
        closed
    }

    pub fn close_all(&mut self, now_ms: u64) -> usize {
        let mut closed = 0;
        for term in self.terminals.values_mut() {
            if matches!(term.handle.state, TerminalState::Running) {
                term.handle.state = TerminalState::Closed;
                term.handle.updated_at_ms = now_ms;
                closed += 1;
            }
        }
        closed
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadiusForwardRecord {
    pub forward_id: String,
    pub machine_id: String,
    pub session_id: String,
    pub owner_id: String,
    pub target_host: String,
    pub target_port: u16,
    pub public_addr: String,
    pub visibility: ForwardVisibility,
    pub state: ForwardState,
    pub carrier_id: String,
    pub public_exposure_confirmed: bool,
    pub auth_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Default)]
pub struct RadiusForwardPool {
    forwards: BTreeMap<String, RadiusForwardRecord>,
    seq: u64,
}

impl RadiusForwardPool {
    pub fn active_count(&self) -> usize {
        self.forwards
            .values()
            .filter(|f| f.state == ForwardState::Active)
            .count()
    }

    pub fn list(&self) -> Vec<RadiusForwardRecord> {
        self.forwards.values().cloned().collect()
    }

    pub fn get(&self, forward_id: &str) -> Option<&RadiusForwardRecord> {
        self.forwards.get(forward_id)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "explicit service parameters keep call sites clear"
    )]
    pub fn open_forward(
        &mut self,
        machine_id: &str,
        target_host: &str,
        target_port: u16,
        visibility: ForwardVisibility,
        public_exposure_confirmed: bool,
        name: Option<String>,
        ctx: &SessionExecutionContext,
        policy: &RemoteAccessPolicy,
        auth_epoch: u64,
    ) -> Result<RadiusForwardRecord, RadiusServiceError> {
        if target_port == 0 {
            return Err(RadiusServiceError::InvalidRequest("target_port must be > 0".to_owned()));
        }
        match visibility {
            ForwardVisibility::Private => {
                if !policy.allow_private_forwards {
                    return Err(RadiusServiceError::PublicExposureDenied(
                        "private forwards are disabled by remote access policy".to_owned(),
                    ));
                }
            }
            ForwardVisibility::Public => {
                if !policy.allow_public_forwards {
                    return Err(RadiusServiceError::PublicExposureDenied(
                        "public forwards are disabled by remote access policy".to_owned(),
                    ));
                }
                if policy.require_public_exposure_confirmation && !public_exposure_confirmed {
                    return Err(RadiusServiceError::PublicExposureDenied(
                        "public forward requires explicit public_exposure_confirmed=true".to_owned(),
                    ));
                }
            }
        }
        self.seq = self.seq.saturating_add(1);
        let forward_id = format!("rfwd-{}", self.seq);
        let scope = match visibility {
            ForwardVisibility::Private => "private",
            ForwardVisibility::Public => "public",
        };
        let public_addr = format!("{forward_id}.{machine_id}.{scope}.radius.local:{target_port}");
        let record = RadiusForwardRecord {
            forward_id: forward_id.clone(),
            machine_id: machine_id.to_owned(),
            session_id: ctx.session_id.clone(),
            owner_id: ctx.principal_id.clone(),
            target_host: if target_host.trim().is_empty() {
                "127.0.0.1".to_owned()
            } else {
                target_host.to_owned()
            },
            target_port,
            public_addr,
            visibility,
            state: ForwardState::Active,
            carrier_id: RADIUS_CARRIER_ID.to_owned(),
            public_exposure_confirmed,
            auth_epoch,
            name,
        };
        self.forwards.insert(forward_id, record.clone());
        Ok(record)
    }

    pub fn withdraw(&mut self, forward_id: &str) -> Result<RadiusForwardRecord, RadiusServiceError> {
        let rec = self
            .forwards
            .get_mut(forward_id)
            .ok_or_else(|| RadiusServiceError::NotFound(format!("radius forward `{forward_id}` not found")))?;
        rec.state = ForwardState::Withdrawn;
        Ok(rec.clone())
    }

    pub fn withdraw_for_machine(&mut self, machine_id: &str) -> usize {
        let mut withdrawn = 0;
        for rec in self.forwards.values_mut() {
            if rec.machine_id == machine_id && rec.state == ForwardState::Active {
                rec.state = ForwardState::Withdrawn;
                withdrawn += 1;
            }
        }
        withdrawn
    }

    pub fn withdraw_all(&mut self) -> usize {
        let mut withdrawn = 0;
        for rec in self.forwards.values_mut() {
            if rec.state == ForwardState::Active {
                rec.state = ForwardState::Withdrawn;
                withdrawn += 1;
            }
        }
        withdrawn
    }
}

/// Radius port forward carrier implementing both `crate::forward::carrier::PortCarrier`
/// and `roam_core::ports::machine::PortCarrier`.
pub struct RadiusForwardCarrier {
    kind: KindId,
    pool: Arc<RwLock<RadiusForwardPool>>,
    policy: Arc<RwLock<RemoteAccessPolicy>>,
    online: Arc<RwLock<bool>>,
}

impl RadiusForwardCarrier {
    pub fn new(
        pool: Arc<RwLock<RadiusForwardPool>>,
        policy: Arc<RwLock<RemoteAccessPolicy>>,
        online: Arc<RwLock<bool>>,
    ) -> Result<Self, RadiusServiceError> {
        let kind = KindId::try_from(RADIUS_MACHINE_KIND)
            .map_err(|e| RadiusServiceError::InvalidRequest(format!("invalid radius carrier kind: {e}")))?;
        Ok(Self {
            kind,
            pool,
            policy,
            online,
        })
    }

    fn is_online(&self) -> bool {
        self.online.read().is_ok_and(|v| *v)
    }
}

impl PortCarrier for RadiusForwardCarrier {
    fn id(&self) -> &str {
        RADIUS_CARRIER_ID
    }

    fn kind(&self) -> &str {
        RADIUS_MACHINE_KIND
    }

    fn supports_machine(&self, machine_id: &str) -> bool {
        !machine_id.trim().is_empty() && machine_id != "this-device"
    }

    fn check_available(&self, machine_id: &str) -> Result<(), ForwardError> {
        if !self.supports_machine(machine_id) {
            return Err(ForwardError::CarrierUnavailable {
                carrier_id: RADIUS_CARRIER_ID.to_owned(),
                reason: format!("machine `{machine_id}` is not a Radius machine"),
            });
        }
        if !self.is_online() {
            return Err(ForwardError::CarrierUnavailable {
                carrier_id: RADIUS_CARRIER_ID.to_owned(),
                reason: "radius gateway offline or unauthorized".to_owned(),
            });
        }
        Ok(())
    }

    fn allocate(
        &self,
        machine_id: &str,
        target_host: &str,
        target_port: u16,
        preferred_public_addr: Option<&str>,
    ) -> Result<CarrierBinding, ForwardError> {
        self.check_available(machine_id)?;
        let public_addr =
            preferred_public_addr.map_or_else(|| format!("{machine_id}.radius.local:{target_port}"), str::to_owned);
        let upstream_addr = format!("{target_host}:{target_port}");
        Ok(CarrierBinding {
            binding_id: format!("rbinding-{machine_id}-{target_port}"),
            carrier_id: RADIUS_CARRIER_ID.to_owned(),
            public_addr,
            upstream_addr,
            listener: None,
        })
    }

    fn connect_upstream(&self, upstream_addr: &str) -> CarrierFuture<'_, Result<TcpStream, ForwardError>> {
        let addr = upstream_addr.to_owned();
        let online = self.is_online();
        Box::pin(async move {
            if !online {
                return Err(ForwardError::CarrierUnavailable {
                    carrier_id: RADIUS_CARRIER_ID.to_owned(),
                    reason: "radius gateway disconnected; refusing upstream dial".to_owned(),
                });
            }
            TcpStream::connect(&addr)
                .await
                .map_err(|e| ForwardError::UpstreamUnavailable {
                    reason: format!("dial {addr}: {e}"),
                })
        })
    }
}

impl CorePortCarrier for RadiusForwardCarrier {
    fn kind(&self) -> &KindId {
        &self.kind
    }

    fn read(&self, machine: &MachineId) -> BoxFuture<'_, Result<Vec<ForwardRecord>, ChordError>> {
        let machine_id = machine.as_str().to_owned();
        let pool = Arc::clone(&self.pool);
        Box::pin(async move {
            let guard = pool
                .read()
                .map_err(|_| RadiusServiceError::LockPoisoned.to_chord_error())?;
            let mut records = Vec::new();
            for rec in guard.list() {
                if rec.machine_id == machine_id && rec.state == ForwardState::Active {
                    let id = ForwardId::try_from(rec.forward_id.as_str())
                        .map_err(|e| RadiusServiceError::InvalidRequest(e.to_string()).to_chord_error())?;
                    records.push(ForwardRecord {
                        id,
                        port: rec.target_port,
                        name: rec.name,
                        public: rec.visibility == ForwardVisibility::Public,
                        opened_by: rec.owner_id,
                    });
                }
            }
            Ok(records)
        })
    }

    fn open(&self, machine: &MachineId, request: ForwardOpen) -> BoxFuture<'_, Result<ForwardRecord, ChordError>> {
        let machine_id = machine.as_str().to_owned();
        let pool = Arc::clone(&self.pool);
        let policy = Arc::clone(&self.policy);
        let online = self.is_online();
        Box::pin(async move {
            if !online {
                return Err(
                    RadiusServiceError::GatewayDisconnected("radius gateway disconnected".to_owned()).to_chord_error(),
                );
            }
            let pol = policy
                .read()
                .map_err(|_| RadiusServiceError::LockPoisoned.to_chord_error())?
                .clone();
            let visibility = if request.public.unwrap_or(false) {
                ForwardVisibility::Public
            } else {
                ForwardVisibility::Private
            };
            let ctx = SessionExecutionContext::radius(
                format!("carrier-{}", request.opened_by),
                request.opened_by.clone(),
                ["forwards.open".to_owned()],
                Some(machine_id.clone()),
            );
            let mut guard = pool
                .write()
                .map_err(|_| RadiusServiceError::LockPoisoned.to_chord_error())?;
            let rec = guard
                .open_forward(
                    &machine_id,
                    "127.0.0.1",
                    request.port,
                    visibility,
                    request.public.unwrap_or(false),
                    request.name,
                    &ctx,
                    &pol,
                    1,
                )
                .map_err(|e| e.to_chord_error())?;
            let id = ForwardId::try_from(rec.forward_id.as_str())
                .map_err(|e| RadiusServiceError::InvalidRequest(e.to_string()).to_chord_error())?;
            Ok(ForwardRecord {
                id,
                port: rec.target_port,
                name: rec.name,
                public: rec.visibility == ForwardVisibility::Public,
                opened_by: rec.owner_id,
            })
        })
    }

    fn set_public(
        &self,
        _machine: &MachineId,
        request: ForwardPublic,
    ) -> BoxFuture<'_, Result<ForwardRecord, ChordError>> {
        let pool = Arc::clone(&self.pool);
        let policy = Arc::clone(&self.policy);
        let online = self.is_online();
        Box::pin(async move {
            if !online {
                return Err(
                    RadiusServiceError::GatewayDisconnected("radius gateway disconnected".to_owned()).to_chord_error(),
                );
            }
            let pol = policy
                .read()
                .map_err(|_| RadiusServiceError::LockPoisoned.to_chord_error())?
                .clone();
            if request.public && !pol.allow_public_forwards {
                return Err(
                    RadiusServiceError::PublicExposureDenied("public forwards disabled by policy".to_owned())
                        .to_chord_error(),
                );
            }
            let mut guard = pool
                .write()
                .map_err(|_| RadiusServiceError::LockPoisoned.to_chord_error())?;
            let rec = guard
                .forwards
                .get_mut(request.forward.as_str())
                .ok_or_else(|| RadiusServiceError::NotFound(request.forward.as_str().to_owned()).to_chord_error())?;
            rec.visibility = if request.public {
                ForwardVisibility::Public
            } else {
                ForwardVisibility::Private
            };
            rec.public_exposure_confirmed = request.public;
            let id = ForwardId::try_from(rec.forward_id.as_str())
                .map_err(|e| RadiusServiceError::InvalidRequest(e.to_string()).to_chord_error())?;
            Ok(ForwardRecord {
                id,
                port: rec.target_port,
                name: rec.name.clone(),
                public: rec.visibility == ForwardVisibility::Public,
                opened_by: rec.owner_id.clone(),
            })
        })
    }

    fn close(&self, _machine: &MachineId, forward: &ForwardId) -> BoxFuture<'_, Result<(), ChordError>> {
        let forward_id = forward.as_str().to_owned();
        let pool = Arc::clone(&self.pool);
        Box::pin(async move {
            let mut guard = pool
                .write()
                .map_err(|_| RadiusServiceError::LockPoisoned.to_chord_error())?;
            guard.withdraw(&forward_id).map_err(|e| e.to_chord_error())?;
            Ok(())
        })
    }
}

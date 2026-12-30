//! `PortForwardManager`: lifecycle, address-collision prevention, grant/revoke
//! epoch enforcement, owner removal, carrier failover, and graceful shutdown.

use super::carrier::{LocalLoopbackCarrier, PortCarrier, PortCarrierRegistry, SshTunnelCarrier};
use super::proxy::{ActiveConnectionRegistry, spawn_forward_listener};
use super::types::{
    ForwardError, ForwardState, ForwardVisibility, OpenForwardRequest, PortForward, normalize_public_addr,
    validate_forward_name, validate_target,
};
use crate::http::parser::ParsedHttpRequest;
use crate::identity::http::{extract_bearer_header, extract_url_token_query};
use crate::identity::{IdentityStore, extract_ws_subprotocol_token, wall_now_ms};
use crate::machine::ssh::SshMachineManager;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use tokio::sync::watch;

pub const FORWARD_GRANT_HEADER: &str = "x-roam-forward-grant";

struct ManagedForward {
    record: PortForward,
    binding_id: String,
    upstream_addr: String,
    grants: HashSet<String>,
    listener_stop: Option<watch::Sender<bool>>,
}

pub struct AdmittedProxyRequest {
    pub forward: PortForward,
    pub carrier: Arc<dyn PortCarrier>,
    pub upstream_addr: String,
    pub subject_id: Option<String>,
}

struct ManagerState {
    forwards: BTreeMap<String, ManagedForward>,
    active_addrs: BTreeMap<String, String>,
    removed_owners: HashSet<String>,
}

impl ManagerState {
    fn check_owner_and_addr(&self, owner_id: &str, addr: Option<&str>) -> Result<(), ForwardError> {
        if self.removed_owners.contains(owner_id) {
            return Err(ForwardError::OwnerRemoved {
                owner_id: owner_id.to_owned(),
            });
        }
        if let Some(a) = addr
            && let Some(existing_id) = self.active_addrs.get(a)
        {
            return Err(ForwardError::AddressCollision {
                public_addr: a.to_owned(),
                existing_id: existing_id.clone(),
            });
        }
        Ok(())
    }
}

pub struct PortForwardManager {
    carriers: Arc<PortCarrierRegistry>,
    identity: Option<Arc<IdentityStore>>,
    connections: Arc<ActiveConnectionRegistry>,
    state: RwLock<ManagerState>,
    next_seq: AtomicU64,
    shutting_down: AtomicBool,
}

impl PortForwardManager {
    pub fn new(carriers: Arc<PortCarrierRegistry>, identity: Option<Arc<IdentityStore>>) -> Self {
        Self {
            carriers,
            identity,
            connections: Arc::new(ActiveConnectionRegistry::new()),
            state: RwLock::new(ManagerState {
                forwards: BTreeMap::new(),
                active_addrs: BTreeMap::new(),
                removed_owners: HashSet::new(),
            }),
            next_seq: AtomicU64::new(1),
            shutting_down: AtomicBool::new(false),
        }
    }

    pub fn with_default_carriers(identity: Arc<IdentityStore>, ssh_machines: Arc<SshMachineManager>) -> Arc<Self> {
        let carriers = Arc::new(PortCarrierRegistry::new());
        carriers.register(Arc::new(LocalLoopbackCarrier::new()));
        carriers.register(Arc::new(SshTunnelCarrier::new(ssh_machines)));
        Arc::new(Self::new(carriers, Some(identity)))
    }

    pub fn carriers(&self) -> &Arc<PortCarrierRegistry> {
        &self.carriers
    }

    pub fn connections(&self) -> &Arc<ActiveConnectionRegistry> {
        &self.connections
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    fn validate_open_request(
        &self,
        req: &OpenForwardRequest,
    ) -> Result<(String, Option<String>, Option<String>), ForwardError> {
        if self.is_shutting_down() {
            return Err(ForwardError::ShuttingDown);
        }
        if req.owner_id.trim().is_empty() {
            return Err(ForwardError::InvalidTarget {
                reason: "owner_id must not be empty".to_owned(),
            });
        }
        if req.visibility == ForwardVisibility::Public && !req.public_exposure_confirmed {
            return Err(ForwardError::PublicConfirmationRequired);
        }
        let target_host = validate_target(&req.target_host, req.target_port)?;
        let name = validate_forward_name(req.name.as_deref())?;
        let preferred_addr = req
            .preferred_public_addr
            .as_deref()
            .map(normalize_public_addr)
            .transpose()?;
        let guard = self.state.read().map_err(|_| ForwardError::ProxyFailed {
            reason: "manager state lock poisoned".to_owned(),
        })?;
        guard.check_owner_and_addr(&req.owner_id, preferred_addr.as_deref())?;
        Ok((target_host, name, preferred_addr))
    }

    pub fn open_forward(self: &Arc<Self>, req: OpenForwardRequest) -> Result<PortForward, ForwardError> {
        let (target_host, name, preferred_addr) = self.validate_open_request(&req)?;
        let carrier = self.carriers.resolve(&req.machine_id, req.carrier_id.as_deref())?;
        let binding = carrier.allocate(
            &req.machine_id,
            &target_host,
            req.target_port,
            preferred_addr.as_deref(),
        )?;
        let normalized_addr = normalize_public_addr(&binding.public_addr)?;
        let forward_id = format!("fwd-{}", self.next_seq.fetch_add(1, Ordering::Relaxed));

        let record = PortForward {
            id: forward_id.clone(),
            owner_id: req.owner_id.clone(),
            machine_id: req.machine_id,
            target_host,
            target_port: req.target_port,
            public_addr: normalized_addr.clone(),
            visibility: req.visibility,
            carrier_id: binding.carrier_id,
            state: ForwardState::Active,
            grant_epoch: 1,
            name,
            public_exposure_confirmed: req.public_exposure_confirmed,
        };

        let (stop_tx, stop_rx) = watch::channel(false);
        let listener = binding.listener;
        {
            let mut guard = self.state.write().map_err(|_| ForwardError::ProxyFailed {
                reason: "manager state lock poisoned".to_owned(),
            })?;
            if let Err(err) = guard.check_owner_and_addr(&req.owner_id, Some(&normalized_addr)) {
                carrier.release(&binding.binding_id);
                return Err(err);
            }
            let mut grants = HashSet::new();
            grants.insert(req.owner_id);
            guard.active_addrs.insert(normalized_addr, forward_id.clone());
            guard.forwards.insert(
                forward_id.clone(),
                ManagedForward {
                    record: record.clone(),
                    binding_id: binding.binding_id,
                    upstream_addr: binding.upstream_addr,
                    grants,
                    listener_stop: listener.as_ref().map(|_| stop_tx),
                },
            );
        }

        if let Some(std_listener) = listener
            && let Err(err) = spawn_forward_listener(std_listener, forward_id.clone(), Arc::clone(self), stop_rx)
        {
            drop(self.withdraw_forward(&forward_id));
            return Err(err);
        }

        Ok(record)
    }

    pub fn get_forward(&self, forward_id: &str) -> Result<PortForward, ForwardError> {
        let guard = self.state.read().map_err(|_| ForwardError::ProxyFailed {
            reason: "manager state lock poisoned".to_owned(),
        })?;
        guard
            .forwards
            .get(forward_id)
            .map(|m| m.record.clone())
            .ok_or_else(|| ForwardError::ForwardNotFound {
                forward_id: forward_id.to_owned(),
            })
    }

    pub fn list_forwards(&self, machine_filter: Option<&str>, include_withdrawn: bool) -> Vec<PortForward> {
        let Ok(guard) = self.state.read() else {
            return Vec::new();
        };
        guard
            .forwards
            .values()
            .filter(|m| include_withdrawn || m.record.state == ForwardState::Active)
            .filter(|m| machine_filter.is_none_or(|mid| m.record.machine_id == mid))
            .map(|m| m.record.clone())
            .collect()
    }

    pub fn set_visibility(
        &self,
        forward_id: &str,
        visibility: ForwardVisibility,
        public_exposure_confirmed: bool,
    ) -> Result<PortForward, ForwardError> {
        if visibility == ForwardVisibility::Public && !public_exposure_confirmed {
            return Err(ForwardError::PublicConfirmationRequired);
        }
        let (updated, narrowed) = {
            let mut guard = self.state.write().map_err(|_| ForwardError::ProxyFailed {
                reason: "manager state lock poisoned".to_owned(),
            })?;
            let entry = guard
                .forwards
                .get_mut(forward_id)
                .ok_or_else(|| ForwardError::ForwardNotFound {
                    forward_id: forward_id.to_owned(),
                })?;
            if entry.record.state != ForwardState::Active {
                return Err(ForwardError::ForwardWithdrawn {
                    forward_id: forward_id.to_owned(),
                });
            }
            let narrowed =
                entry.record.visibility == ForwardVisibility::Public && visibility == ForwardVisibility::Private;
            entry.record.visibility = visibility;
            entry.record.public_exposure_confirmed = public_exposure_confirmed;
            if narrowed {
                entry.record.grant_epoch = entry.record.grant_epoch.saturating_add(1);
            }
            (entry.record.clone(), narrowed)
        };
        if narrowed {
            self.connections
                .abort_forward_stale_epoch(forward_id, updated.grant_epoch);
        }
        Ok(updated)
    }

    pub fn grant_access(&self, forward_id: &str, subject_id: &str) -> Result<PortForward, ForwardError> {
        let mut guard = self.state.write().map_err(|_| ForwardError::ProxyFailed {
            reason: "manager state lock poisoned".to_owned(),
        })?;
        let entry = guard
            .forwards
            .get_mut(forward_id)
            .ok_or_else(|| ForwardError::ForwardNotFound {
                forward_id: forward_id.to_owned(),
            })?;
        if entry.record.state != ForwardState::Active {
            return Err(ForwardError::ForwardWithdrawn {
                forward_id: forward_id.to_owned(),
            });
        }
        entry.grants.insert(subject_id.to_owned());
        Ok(entry.record.clone())
    }

    pub fn revoke_grant(&self, forward_id: &str, subject_id: Option<&str>) -> Result<PortForward, ForwardError> {
        let updated = {
            let mut guard = self.state.write().map_err(|_| ForwardError::ProxyFailed {
                reason: "manager state lock poisoned".to_owned(),
            })?;
            let entry = guard
                .forwards
                .get_mut(forward_id)
                .ok_or_else(|| ForwardError::ForwardNotFound {
                    forward_id: forward_id.to_owned(),
                })?;
            if entry.record.state != ForwardState::Active {
                return Err(ForwardError::ForwardWithdrawn {
                    forward_id: forward_id.to_owned(),
                });
            }
            entry.record.grant_epoch = entry.record.grant_epoch.saturating_add(1);
            if let Some(sub) = subject_id {
                entry.grants.remove(sub);
            } else {
                entry.grants.clear();
            }
            entry.record.clone()
        };

        if let Some(sub) = subject_id {
            self.connections.abort_forward_subject(forward_id, sub);
        }
        self.connections
            .abort_forward_stale_epoch(forward_id, updated.grant_epoch);
        Ok(updated)
    }

    pub fn withdraw_forward(&self, forward_id: &str) -> Result<PortForward, ForwardError> {
        let (record, carrier_id, binding_id, stop_tx) = {
            let mut guard = self.state.write().map_err(|_| ForwardError::ProxyFailed {
                reason: "manager state lock poisoned".to_owned(),
            })?;
            let (addr_to_remove, carrier_id, binding_id, stop_tx, record) = {
                let entry = guard
                    .forwards
                    .get_mut(forward_id)
                    .ok_or_else(|| ForwardError::ForwardNotFound {
                        forward_id: forward_id.to_owned(),
                    })?;
                if entry.record.state == ForwardState::Withdrawn {
                    return Ok(entry.record.clone());
                }
                entry.record.state = ForwardState::Withdrawn;
                entry.record.grant_epoch = entry.record.grant_epoch.saturating_add(1);
                entry.grants.clear();
                (
                    entry.record.public_addr.clone(),
                    entry.record.carrier_id.clone(),
                    entry.binding_id.clone(),
                    entry.listener_stop.take(),
                    entry.record.clone(),
                )
            };
            if guard.active_addrs.get(&addr_to_remove).map(String::as_str) == Some(forward_id) {
                guard.active_addrs.remove(&addr_to_remove);
            }
            (record, carrier_id, binding_id, stop_tx)
        };

        if let Some(tx) = stop_tx {
            tx.send_replace(true);
        }
        self.connections.abort_forward(forward_id);
        if let Some(carrier) = self.carriers.get(&carrier_id) {
            carrier.release(&binding_id);
        }
        Ok(record)
    }

    pub fn remove_owner(&self, owner_id: &str) -> usize {
        let to_withdraw: Vec<String> = {
            let Ok(mut guard) = self.state.write() else {
                return 0;
            };
            guard.removed_owners.insert(owner_id.to_owned());
            guard
                .forwards
                .values()
                .filter(|m| m.record.owner_id == owner_id && m.record.state == ForwardState::Active)
                .map(|m| m.record.id.clone())
                .collect()
        };

        let mut withdrawn = 0usize;
        for fid in to_withdraw {
            if self.withdraw_forward(&fid).is_ok() {
                withdrawn += 1;
            }
        }
        self.connections.abort_owner(owner_id);
        withdrawn
    }

    pub fn notify_carrier_lost(&self, carrier_id: &str) -> usize {
        let affected: Vec<String> = {
            let Ok(guard) = self.state.read() else {
                return 0;
            };
            guard
                .forwards
                .values()
                .filter(|m| m.record.carrier_id == carrier_id && m.record.state == ForwardState::Active)
                .map(|m| m.record.id.clone())
                .collect()
        };
        let mut closed = 0usize;
        for fid in affected {
            if self.withdraw_forward(&fid).is_ok() {
                closed += 1;
            }
        }
        closed
    }

    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        let active_ids: Vec<String> = {
            let Ok(guard) = self.state.read() else {
                return;
            };
            guard
                .forwards
                .values()
                .filter(|m| m.record.state == ForwardState::Active)
                .map(|m| m.record.id.clone())
                .collect()
        };
        for fid in active_ids {
            drop(self.withdraw_forward(&fid));
        }
        self.connections.abort_all();
    }

    pub fn active_addr_count(&self) -> usize {
        self.state.read().map_or(0, |g| g.active_addrs.len())
    }

    fn resolve_caller_subject(&self, req: &ParsedHttpRequest) -> Result<Option<String>, ForwardError> {
        if let Some(bearer) = extract_bearer_header(&req.headers) {
            return match &self.identity {
                None => Ok(Some(bearer)),
                Some(id) => id
                    .authenticate_bearer(&bearer, None, wall_now_ms())
                    .map(|s| Some(s.person_id))
                    .map_err(|_| ForwardError::Unauthorized {
                        reason: "invalid or expired Roam bearer token".to_owned(),
                    }),
            };
        }
        if let Some(tok) = extract_url_token_query(req.query.as_deref())
            .or_else(|| extract_ws_subprotocol_token(&req.header_values("sec-websocket-protocol")))
        {
            return match &self.identity {
                None => Ok(Some(tok)),
                Some(id) => id
                    .authenticate_url_token(&tok, wall_now_ms())
                    .or_else(|_| id.authenticate_bearer(&tok, None, wall_now_ms()))
                    .map(|s| Some(s.person_id))
                    .map_err(|_| ForwardError::Unauthorized {
                        reason: "invalid or expired Roam token".to_owned(),
                    }),
            };
        }

        if let Some(grant) = req.first_header(FORWARD_GRANT_HEADER) {
            let trimmed = grant.trim();
            if !trimmed.is_empty() {
                return Ok(Some(trimmed.to_owned()));
            }
        }

        Ok(None)
    }

    pub fn admit_proxy_request(
        &self,
        forward_id: &str,
        req: &ParsedHttpRequest,
    ) -> Result<AdmittedProxyRequest, ForwardError> {
        if self.is_shutting_down() {
            return Err(ForwardError::ShuttingDown);
        }
        let subject = self.resolve_caller_subject(req)?;

        let (record, upstream_addr) = {
            let guard = self.state.read().map_err(|_| ForwardError::ProxyFailed {
                reason: "manager state lock poisoned".to_owned(),
            })?;
            let entry = guard
                .forwards
                .get(forward_id)
                .ok_or_else(|| ForwardError::ForwardNotFound {
                    forward_id: forward_id.to_owned(),
                })?;
            if entry.record.state != ForwardState::Active {
                return Err(ForwardError::ForwardWithdrawn {
                    forward_id: forward_id.to_owned(),
                });
            }
            if guard.removed_owners.contains(&entry.record.owner_id) {
                return Err(ForwardError::OwnerRemoved {
                    owner_id: entry.record.owner_id.clone(),
                });
            }
            if entry.record.visibility == ForwardVisibility::Private {
                let Some(ref caller) = subject else {
                    return Err(ForwardError::Unauthorized {
                        reason: "private port forward requires authentication".to_owned(),
                    });
                };
                if !entry.grants.contains(caller) {
                    return Err(ForwardError::Forbidden {
                        reason: format!("subject `{caller}` has no active grant for forward `{forward_id}`"),
                    });
                }
            }
            (entry.record.clone(), entry.upstream_addr.clone())
        };

        let carrier = self
            .carriers
            .get(&record.carrier_id)
            .ok_or_else(|| ForwardError::CarrierUnavailable {
                carrier_id: record.carrier_id.clone(),
                reason: "carrier was unregistered".to_owned(),
            })?;
        carrier.check_available(&record.machine_id)?;

        Ok(AdmittedProxyRequest {
            forward: record,
            carrier,
            upstream_addr,
            subject_id: subject,
        })
    }

    pub fn is_still_admitted(&self, forward_id: &str, grant_epoch: u64, subject_id: Option<&str>) -> bool {
        if self.is_shutting_down() {
            return false;
        }
        let Ok(guard) = self.state.read() else {
            return false;
        };
        let Some(entry) = guard.forwards.get(forward_id) else {
            return false;
        };
        if entry.record.state != ForwardState::Active
            || entry.record.grant_epoch != grant_epoch
            || guard.removed_owners.contains(&entry.record.owner_id)
        {
            return false;
        }
        if entry.record.visibility == ForwardVisibility::Private {
            return subject_id.is_some_and(|sub| entry.grants.contains(sub));
        }
        true
    }
}

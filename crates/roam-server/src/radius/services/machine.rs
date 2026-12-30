//! `RadiusMachine` and `RadiusMachineConnector` adapters implementing `roam_core::ports::machine`,
//! plus bounded machine lease pool, remote file operations, and orphan lease cleanup.

use super::types::{
    MachineLease, RADIUS_MACHINE_KIND, RadiusMachineLifecycleState, RadiusMachineRecord, RadiusServiceError,
    RemoteAccessPolicy, SessionExecutionContext,
};
use roam_core::id::{KindId, MachineId};
use roam_core::ports::machine::{
    Machine, MachineAccess, MachineConnector, MachineDenial, MachineHost, MachinePlatform, MachineStatus,
};
use roam_core::ports::plugins::BoxFuture;
use roam_core::wire::codec_error::ChordError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RemoteFileOp {
    Read { path: String },
    Write { path: String, content: String },
    Stat { path: String },
    List { path: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFileOpResult {
    pub machine_id: String,
    pub session_id: String,
    pub path: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<String>,
}

#[derive(Default)]
pub struct RadiusMachinePool {
    selected_machine_id: Option<String>,
    machines: BTreeMap<String, RadiusMachineRecord>,
    files: BTreeMap<String, BTreeMap<String, String>>,
    lease_seq: u64,
}

impl RadiusMachinePool {
    pub fn selected_machine_id(&self) -> Option<&str> {
        self.selected_machine_id.as_deref()
    }

    pub fn clear_selection(&mut self) {
        self.selected_machine_id = None;
    }

    pub fn list_machines(&self) -> Vec<RadiusMachineRecord> {
        self.machines.values().cloned().collect()
    }

    pub fn get_machine(&self, machine_id: &str) -> Option<&RadiusMachineRecord> {
        self.machines.get(machine_id)
    }

    pub fn active_lease_count(&self) -> usize {
        self.machines
            .values()
            .filter(|m| m.lease.as_ref().is_some_and(|l| l.active))
            .count()
    }

    pub fn select_machine(&mut self, machine_id: &str) -> Result<RadiusMachineRecord, RadiusServiceError> {
        let rec = self
            .machines
            .get(machine_id)
            .ok_or_else(|| RadiusServiceError::NotFound(format!("radius machine `{machine_id}` not found")))?;
        if rec.state == RadiusMachineLifecycleState::Deleted {
            return Err(RadiusServiceError::NotFound(format!(
                "radius machine `{machine_id}` has been deleted"
            )));
        }
        self.selected_machine_id = Some(machine_id.to_owned());
        Ok(rec.clone())
    }

    pub fn allocate(
        &mut self,
        machine_id: &str,
        name: Option<&str>,
        ctx: &SessionExecutionContext,
        policy: &RemoteAccessPolicy,
        now_ms: u64,
    ) -> Result<RadiusMachineRecord, RadiusServiceError> {
        if !policy.allow_machines || policy.allocation_denied {
            return Err(RadiusServiceError::AllocationDenied(
                "machine allocation disabled by remote access policy".to_owned(),
            ));
        }
        if machine_id.trim().is_empty() {
            return Err(RadiusServiceError::InvalidRequest(
                "machine_id must not be empty".to_owned(),
            ));
        }
        let already_active = self
            .machines
            .get(machine_id)
            .and_then(|m| m.lease.as_ref())
            .is_some_and(|l| l.active);
        if !already_active && self.active_lease_count() >= policy.max_active_leases {
            return Err(RadiusServiceError::AllocationDenied(format!(
                "active lease limit reached ({}/{})",
                self.active_lease_count(),
                policy.max_active_leases
            )));
        }

        self.lease_seq = self.lease_seq.saturating_add(1);
        let lease = MachineLease {
            lease_id: format!("lease-{}-{}", machine_id, self.lease_seq),
            machine_id: machine_id.to_owned(),
            session_id: ctx.session_id.clone(),
            principal_id: ctx.principal_id.clone(),
            allocated_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(policy.lease_ttl_ms),
            last_heartbeat_ms: now_ms,
            active: true,
        };
        let record = RadiusMachineRecord {
            machine_id: machine_id.to_owned(),
            name: name.unwrap_or(machine_id).to_owned(),
            state: RadiusMachineLifecycleState::Allocated,
            home_dir: format!("/radius/machines/{machine_id}"),
            lease: Some(lease),
            updated_at_ms: now_ms,
        };
        self.machines.insert(machine_id.to_owned(), record.clone());
        self.files.entry(machine_id.to_owned()).or_default();
        self.selected_machine_id = Some(machine_id.to_owned());
        Ok(record)
    }

    pub fn attach(&mut self, machine_id: &str, now_ms: u64) -> Result<RadiusMachineRecord, RadiusServiceError> {
        let rec = self
            .machines
            .get_mut(machine_id)
            .ok_or_else(|| RadiusServiceError::NotFound(format!("radius machine `{machine_id}` not found")))?;
        if rec.state == RadiusMachineLifecycleState::Deleted {
            return Err(RadiusServiceError::NotFound(format!(
                "radius machine `{machine_id}` is deleted"
            )));
        }
        let lease = rec
            .lease
            .as_mut()
            .filter(|l| l.active && now_ms < l.expires_at_ms)
            .ok_or_else(|| {
                RadiusServiceError::AllocationDenied(format!("machine `{machine_id}` has no active lease"))
            })?;
        lease.last_heartbeat_ms = now_ms;
        rec.state = RadiusMachineLifecycleState::Attached;
        rec.updated_at_ms = now_ms;
        self.selected_machine_id = Some(machine_id.to_owned());
        Ok(rec.clone())
    }

    pub fn suspend(&mut self, machine_id: &str, now_ms: u64) -> Result<RadiusMachineRecord, RadiusServiceError> {
        let rec = self
            .machines
            .get_mut(machine_id)
            .ok_or_else(|| RadiusServiceError::NotFound(format!("radius machine `{machine_id}` not found")))?;
        if rec.state == RadiusMachineLifecycleState::Deleted {
            return Err(RadiusServiceError::NotFound(format!(
                "radius machine `{machine_id}` is deleted"
            )));
        }
        rec.state = RadiusMachineLifecycleState::Suspended;
        rec.updated_at_ms = now_ms;
        Ok(rec.clone())
    }

    pub fn delete(&mut self, machine_id: &str, now_ms: u64) -> Result<RadiusMachineRecord, RadiusServiceError> {
        let rec = self
            .machines
            .get_mut(machine_id)
            .ok_or_else(|| RadiusServiceError::NotFound(format!("radius machine `{machine_id}` not found")))?;
        rec.state = RadiusMachineLifecycleState::Deleted;
        if let Some(lease) = rec.lease.as_mut() {
            lease.active = false;
        }
        rec.updated_at_ms = now_ms;
        if self.selected_machine_id.as_deref() == Some(machine_id) {
            self.selected_machine_id = None;
        }
        self.files.remove(machine_id);
        Ok(rec.clone())
    }

    pub fn resolve_selected_machine(
        &self,
        explicit_machine_id: Option<&str>,
        now_ms: u64,
    ) -> Result<&RadiusMachineRecord, RadiusServiceError> {
        let id = explicit_machine_id
            .or(self.selected_machine_id.as_deref())
            .ok_or(RadiusServiceError::NoSelectedMachine)?;
        let rec = self.machines.get(id).ok_or(RadiusServiceError::NoSelectedMachine)?;
        if rec.state == RadiusMachineLifecycleState::Deleted || rec.state == RadiusMachineLifecycleState::Suspended {
            return Err(RadiusServiceError::AllocationDenied(format!(
                "radius machine `{id}` is not runnable ({:?})",
                rec.state
            )));
        }
        let lease = rec
            .lease
            .as_ref()
            .filter(|l| l.active && now_ms < l.expires_at_ms)
            .ok_or_else(|| {
                RadiusServiceError::AllocationDenied(format!("radius machine `{id}` lease expired or inactive"))
            })?;
        let _ = lease;
        Ok(rec)
    }

    pub fn apply_file_op(
        &mut self,
        machine_id: &str,
        session_id: &str,
        op: &RemoteFileOp,
        now_ms: u64,
    ) -> Result<RemoteFileOpResult, RadiusServiceError> {
        let _ = self.resolve_selected_machine(Some(machine_id), now_ms)?;
        let store = self.files.entry(machine_id.to_owned()).or_default();
        match op {
            RemoteFileOp::Write { path, content } => {
                if path.trim().is_empty() {
                    return Err(RadiusServiceError::InvalidRequest(
                        "file path must not be empty".to_owned(),
                    ));
                }
                store.insert(path.clone(), content.clone());
                Ok(RemoteFileOpResult {
                    machine_id: machine_id.to_owned(),
                    session_id: session_id.to_owned(),
                    path: path.clone(),
                    ok: true,
                    content: None,
                    size_bytes: Some(content.len()),
                    entries: Vec::new(),
                })
            }
            RemoteFileOp::Read { path } => {
                let content = store
                    .get(path)
                    .cloned()
                    .ok_or_else(|| RadiusServiceError::NotFound(format!("remote file `{path}` not found")))?;
                Ok(RemoteFileOpResult {
                    machine_id: machine_id.to_owned(),
                    session_id: session_id.to_owned(),
                    path: path.clone(),
                    ok: true,
                    size_bytes: Some(content.len()),
                    content: Some(content),
                    entries: Vec::new(),
                })
            }
            RemoteFileOp::Stat { path } => {
                let content = store
                    .get(path)
                    .ok_or_else(|| RadiusServiceError::NotFound(format!("remote file `{path}` not found")))?;
                Ok(RemoteFileOpResult {
                    machine_id: machine_id.to_owned(),
                    session_id: session_id.to_owned(),
                    path: path.clone(),
                    ok: true,
                    content: None,
                    size_bytes: Some(content.len()),
                    entries: Vec::new(),
                })
            }
            RemoteFileOp::List { path } => {
                let prefix = path.trim_end_matches('/');
                let entries: Vec<String> = store
                    .keys()
                    .filter(|k| prefix.is_empty() || k.starts_with(prefix))
                    .cloned()
                    .collect();
                Ok(RemoteFileOpResult {
                    machine_id: machine_id.to_owned(),
                    session_id: session_id.to_owned(),
                    path: path.clone(),
                    ok: true,
                    content: None,
                    size_bytes: None,
                    entries,
                })
            }
        }
    }

    pub fn reap_orphan_leases(&mut self, now_ms: u64) -> usize {
        let mut reaped = 0;
        for rec in self.machines.values_mut() {
            if let Some(lease) = rec.lease.as_mut()
                && lease.active
                && now_ms >= lease.expires_at_ms
            {
                lease.active = false;
                if rec.state != RadiusMachineLifecycleState::Deleted {
                    rec.state = RadiusMachineLifecycleState::Suspended;
                }
                rec.updated_at_ms = now_ms;
                reaped += 1;
            }
        }
        if let Some(sel) = self.selected_machine_id.clone()
            && self
                .machines
                .get(&sel)
                .and_then(|m| m.lease.as_ref())
                .is_none_or(|l| !l.active)
        {
            self.selected_machine_id = None;
        }
        reaped
    }

    pub fn release_all_leases(&mut self, now_ms: u64) -> usize {
        let mut released = 0;
        for rec in self.machines.values_mut() {
            if let Some(lease) = rec.lease.as_mut()
                && lease.active
            {
                lease.active = false;
                if rec.state != RadiusMachineLifecycleState::Deleted {
                    rec.state = RadiusMachineLifecycleState::Suspended;
                }
                rec.updated_at_ms = now_ms;
                released += 1;
            }
        }
        self.selected_machine_id = None;
        released
    }
}

/// `Machine` port adapter backed by a Radius machine record and live gateway gate.
pub struct RadiusMachine {
    id: MachineId,
    home: PathBuf,
    online: Arc<RwLock<bool>>,
    access_allowed: Arc<RwLock<bool>>,
}

impl RadiusMachine {
    pub fn new(
        machine_id: MachineId,
        home: PathBuf,
        online: Arc<RwLock<bool>>,
        access_allowed: Arc<RwLock<bool>>,
    ) -> Self {
        Self {
            id: machine_id,
            home,
            online,
            access_allowed,
        }
    }
}

impl Machine for RadiusMachine {
    fn id(&self) -> &MachineId {
        &self.id
    }

    fn platform(&self) -> MachinePlatform {
        MachinePlatform::Posix
    }

    fn status(&self) -> MachineStatus {
        if self.online.read().is_ok_and(|v| *v) {
            MachineStatus::Online
        } else {
            MachineStatus::Offline
        }
    }

    fn check_access(&self, access: MachineAccess) -> Result<(), MachineDenial> {
        if access == MachineAccess::None {
            return Ok(());
        }
        let online = self.online.read().is_ok_and(|v| *v);
        let allowed = self.access_allowed.read().is_ok_and(|v| *v);
        if !online || !allowed {
            return Err(MachineDenial {
                text: "Radius machine is unavailable or unauthorized; fallback to This device is forbidden".to_owned(),
                message_key: "radius.machine.denied".to_owned(),
            });
        }
        Ok(())
    }

    fn host(&self) -> BoxFuture<'_, Result<MachineHost, ChordError>> {
        let id = self.id.clone();
        let home = self.home.clone();
        let online = self.online.read().is_ok_and(|v| *v);
        Box::pin(async move {
            if !online {
                return Err(
                    RadiusServiceError::GatewayDisconnected("radius machine offline".to_owned()).to_chord_error(),
                );
            }
            Ok(MachineHost {
                id,
                home: home.clone(),
                hidden: Vec::new(),
                platform: MachinePlatform::Posix,
                uploads: home.join("uploads"),
                supports_kept_terminals: true,
            })
        })
    }
}

/// `MachineConnector` port adapter for `pi.radius.machine` targets.
pub struct RadiusMachineConnector {
    kind: KindId,
    pool: Arc<RwLock<RadiusMachinePool>>,
    online: Arc<RwLock<bool>>,
}

impl RadiusMachineConnector {
    pub fn new(pool: Arc<RwLock<RadiusMachinePool>>, online: Arc<RwLock<bool>>) -> Result<Self, RadiusServiceError> {
        let kind = KindId::try_from(RADIUS_MACHINE_KIND)
            .map_err(|e| RadiusServiceError::InvalidRequest(format!("invalid radius machine kind: {e}")))?;
        Ok(Self { kind, pool, online })
    }
}

impl MachineConnector for RadiusMachineConnector {
    fn kind(&self) -> &KindId {
        &self.kind
    }

    fn connect(&self, machine: &MachineId) -> BoxFuture<'_, Result<MachineHost, ChordError>> {
        let machine = machine.clone();
        let pool = Arc::clone(&self.pool);
        let online = Arc::clone(&self.online);
        Box::pin(async move {
            if !online.read().is_ok_and(|v| *v) {
                return Err(
                    RadiusServiceError::GatewayDisconnected("radius gateway disconnected".to_owned()).to_chord_error(),
                );
            }
            let guard = pool
                .read()
                .map_err(|_| RadiusServiceError::LockPoisoned.to_chord_error())?;
            let rec = guard
                .get_machine(machine.as_str())
                .ok_or_else(|| RadiusServiceError::NoSelectedMachine.to_chord_error())?;
            if rec.state == RadiusMachineLifecycleState::Deleted {
                return Err(
                    RadiusServiceError::NotFound(format!("radius machine `{}` deleted", machine.as_str()))
                        .to_chord_error(),
                );
            }
            let home = PathBuf::from(&rec.home_dir);
            Ok(MachineHost {
                id: machine,
                home: home.clone(),
                hidden: Vec::new(),
                platform: MachinePlatform::Posix,
                uploads: home.join("uploads"),
                supports_kept_terminals: true,
            })
        })
    }

    fn status(&self, machine: &MachineId) -> BoxFuture<'_, Result<MachineStatus, ChordError>> {
        let machine = machine.clone();
        let pool = Arc::clone(&self.pool);
        let online = Arc::clone(&self.online);
        Box::pin(async move {
            if !online.read().is_ok_and(|v| *v) {
                return Ok(MachineStatus::Offline);
            }
            let guard = pool
                .read()
                .map_err(|_| RadiusServiceError::LockPoisoned.to_chord_error())?;
            let status = match guard.get_machine(machine.as_str()).map(|r| r.state) {
                Some(RadiusMachineLifecycleState::Allocated | RadiusMachineLifecycleState::Attached) => {
                    MachineStatus::Online
                }
                Some(RadiusMachineLifecycleState::Suspended) => MachineStatus::Degraded,
                Some(RadiusMachineLifecycleState::Deleted) | None => MachineStatus::Offline,
            };
            Ok(status)
        })
    }
}

use super::config::{build_ssh_command_args, parse_ssh_config_aliases};
use super::transport::SshTransport;
use super::types::{
    PinnedHostKey, SSH_HOST_KIND, SshBootstrapResult, SshConfigAlias, SshDiscoveryResult, SshError, SshHost,
    SshHostState, SshProbeResult,
};
use crate::machine::fs_ops::resolve_safe_path;
use crate::machine::protocol::{LeaseGrant, MachineError, MachineRequest, MachineResponse};
use crate::prompt_sources::discovery::discover_agents_files;
use crate::prompt_sources::types::{DEFAULT_MAX_SOURCE_BYTES, MachineTarget, PromptSwitches};
use roam_core::id::{KindId, MachineId};
use roam_core::machine::{MachineAccessError, MachineRule};
use roam_core::ports::machine::{
    Machine, MachineAccess, MachineConnector, MachineDenial, MachineHost, MachinePlatform, MachineStatus,
};
use roam_core::ports::plugins::BoxFuture;
use roam_core::wire::codec_error::{ChordError, ChordErrorCode};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

struct HostEntry {
    host: SshHost,
    transport: Arc<dyn SshTransport>,
}

impl HostEntry {
    fn trip_key_mismatch(&mut self, pinned: &str, presented: String) -> SshError {
        self.host.state = SshHostState::KeyMismatch;
        self.host.observed_host_key = Some(presented.clone());
        self.host.last_error = Some(format!("host key changed from {pinned} to {presented}"));
        self.transport.drop_link();
        SshError::HostKeyMismatch {
            host_id: self.host.id.as_str().to_owned(),
            pinned_fingerprint: pinned.to_owned(),
            presented_fingerprint: presented,
        }
    }

    fn verify_live_state(&mut self, expected_epoch: Option<u64>) -> Result<Arc<dyn SshTransport>, SshError> {
        let presented = self.transport.present_host_key()?;
        if let Some(pinned) = self.host.pinned_host_key.as_ref().map(|p| p.fingerprint.clone())
            && pinned != presented.fingerprint
        {
            return Err(self.trip_key_mismatch(&pinned, presented.fingerprint));
        }
        let host_id = self.host.id.as_str().to_owned();
        match self.host.state {
            SshHostState::Unapproved => {
                return Err(SshError::UnapprovedHostKey {
                    host_id,
                    presented_fingerprint: presented.fingerprint,
                });
            }
            SshHostState::KeyMismatch => {
                let pinned = self
                    .host
                    .pinned_host_key
                    .as_ref()
                    .map_or_default(|p| p.fingerprint.clone());
                return Err(SshError::HostKeyMismatch {
                    host_id,
                    pinned_fingerprint: pinned,
                    presented_fingerprint: presented.fingerprint,
                });
            }
            SshHostState::Disconnected | SshHostState::Bootstrapping => {
                return Err(SshError::Disconnected {
                    host_id,
                    reason: self
                        .host
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "host is not connected".to_owned()),
                });
            }
            SshHostState::Connected => {}
        }
        if let Some(req_epoch) = expected_epoch
            && req_epoch != self.host.reconnect_epoch
        {
            return Err(SshError::StaleReconnectEpoch {
                host_id,
                request_epoch: req_epoch,
                current_epoch: self.host.reconnect_epoch,
            });
        }
        if !self.transport.is_link_up() {
            self.host.state = SshHostState::Disconnected;
            self.host.last_error = Some("transport link dropped".to_owned());
            return Err(SshError::Disconnected {
                host_id,
                reason: "transport link dropped".to_owned(),
            });
        }
        Ok(Arc::clone(&self.transport))
    }
}

/// Manages attached SSH machines, host-key pinning, remote daemon bootstrap/handshake,
/// monotonic reconnect epochs, and fail-closed `Machine` operations with `Work` rules.
pub struct SshMachineManager {
    kind_id: KindId,
    hosts: Arc<RwLock<BTreeMap<MachineId, HostEntry>>>,
}

impl Default for SshMachineManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SshMachineManager {
    pub fn new() -> Self {
        let kind_id = match KindId::try_from(SSH_HOST_KIND) {
            Ok(id) => id,
            Err(_) => std::process::abort(),
        };
        Self {
            kind_id,
            hosts: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn parse_owner_aliases(&self, config_text: &str) -> Vec<SshConfigAlias> {
        parse_ssh_config_aliases(config_text)
    }

    pub fn register_host(&self, mut host: SshHost, transport: Arc<dyn SshTransport>) -> Result<SshHost, SshError> {
        let _ = build_ssh_command_args(&host)?;
        host.state = if host.pinned_host_key.is_some() {
            SshHostState::Disconnected
        } else {
            SshHostState::Unapproved
        };
        let mut guard = self.write_hosts()?;
        let snapshot = host.clone();
        guard.insert(host.id.clone(), HostEntry { host, transport });
        Ok(snapshot)
    }

    pub fn get_host(&self, id: &MachineId) -> Result<SshHost, SshError> {
        let guard = self.read_hosts()?;
        guard
            .get(id)
            .map(|e| e.host.clone())
            .ok_or_else(|| SshError::HostNotFound {
                host_id: id.as_str().to_owned(),
            })
    }

    pub fn list_hosts(&self) -> Vec<SshHost> {
        self.hosts
            .read()
            .map_or_default(|g| g.values().map(|e| e.host.clone()).collect())
    }

    pub fn probe_host(&self, id: &MachineId) -> Result<SshProbeResult, SshError> {
        let mut guard = self.write_hosts()?;
        let entry = guard.get_mut(id).ok_or_else(|| SshError::HostNotFound {
            host_id: id.as_str().to_owned(),
        })?;
        let presented = entry.transport.present_host_key()?;
        entry.host.observed_host_key = Some(presented.fingerprint.clone());
        let pinned_fp = entry.host.pinned_host_key.as_ref().map(|p| p.fingerprint.clone());
        let (key_trusted, key_mismatch) = match pinned_fp.as_deref() {
            None => (false, false),
            Some(fp) if fp == presented.fingerprint => (true, false),
            Some(fp) => {
                let _ = entry.trip_key_mismatch(fp, presented.fingerprint.clone());
                (false, true)
            }
        };
        Ok(SshProbeResult {
            host_id: id.clone(),
            state: entry.host.state,
            presented_fingerprint: presented.fingerprint,
            key_algorithm: presented.algorithm,
            key_trusted,
            key_mismatch,
            pinned_fingerprint: pinned_fp,
            remote_home: entry.host.remote_home.clone(),
            daemon_version: entry.host.daemon_version.clone(),
        })
    }

    pub fn approve_host_key(
        &self,
        id: &MachineId,
        fingerprint: &str,
        approved_by: &str,
        now_ms: u64,
    ) -> Result<SshHost, SshError> {
        let (fp, approver) = (fingerprint.trim(), approved_by.trim());
        if fp.is_empty() || approver.is_empty() {
            return Err(SshError::InvalidConfig {
                message: "fingerprint and approved_by must be non-empty".to_owned(),
            });
        }
        let mut guard = self.write_hosts()?;
        let entry = guard.get_mut(id).ok_or_else(|| SshError::HostNotFound {
            host_id: id.as_str().to_owned(),
        })?;
        let presented = entry.transport.present_host_key()?;
        if presented.fingerprint != fp {
            return Err(SshError::HostKeyMismatch {
                host_id: id.as_str().to_owned(),
                pinned_fingerprint: fp.to_owned(),
                presented_fingerprint: presented.fingerprint,
            });
        }
        entry.host.pinned_host_key = Some(PinnedHostKey {
            algorithm: presented.algorithm,
            fingerprint: fp.to_owned(),
            approved_by: approver.to_owned(),
            approved_at_ms: now_ms,
        });
        entry.host.observed_host_key = Some(fp.to_owned());
        entry.host.state = SshHostState::Disconnected;
        entry.host.last_error = None;
        Ok(entry.host.clone())
    }

    pub async fn connect(&self, id: &MachineId) -> Result<SshBootstrapResult, SshError> {
        let (host_snapshot, transport, pinned_fp) = self.begin_bootstrap(id)?;
        let handshake = match transport.bootstrap_daemon(&host_snapshot).await {
            Ok(hs) => hs,
            Err(err) => return Err(self.handle_bootstrap_failure(id, &transport, err)),
        };
        self.finish_bootstrap(id, &transport, &pinned_fp, handshake)
    }

    pub fn disconnect(&self, id: &MachineId, reason: &str) -> Result<SshHost, SshError> {
        let mut guard = self.write_hosts()?;
        let entry = guard.get_mut(id).ok_or_else(|| SshError::HostNotFound {
            host_id: id.as_str().to_owned(),
        })?;
        entry.transport.drop_link();
        if matches!(entry.host.state, SshHostState::Connected | SshHostState::Bootstrapping) {
            entry.host.state = SshHostState::Disconnected;
        }
        entry.host.last_error = Some(reason.to_owned());
        Ok(entry.host.clone())
    }

    pub async fn reconnect(&self, id: &MachineId) -> Result<SshBootstrapResult, SshError> {
        self.connect(id).await
    }

    pub async fn execute_machine_op(
        &self,
        id: &MachineId,
        expected_epoch: Option<u64>,
        grant: &LeaseGrant,
        req: MachineRequest,
    ) -> Result<MachineResponse, SshError> {
        let transport = self.check_ready_for_op(id, expected_epoch)?;
        authorize_request_for_grant(grant, &req)?;
        self.dispatch_checked(id, &transport, req).await
    }

    pub async fn edit_remote_file(
        &self,
        id: &MachineId,
        expected_epoch: Option<u64>,
        grant: &LeaseGrant,
        path: &str,
        old_text: &str,
        new_text: &str,
    ) -> Result<usize, SshError> {
        let transport = self.check_ready_for_op(id, expected_epoch)?;
        authorize_exec_grant(grant)?;
        let content = self.read_remote_text(id, &transport, grant, path).await?;
        if !content.contains(old_text) {
            return Err(SshError::Machine {
                error: MachineError::InvalidRequest {
                    message: format!("edit target text not found in {path}"),
                },
            });
        }
        let write_req = MachineRequest::WriteFile {
            lease_id: grant.lease_id.clone(),
            path: path.to_owned(),
            content: content.replacen(old_text, new_text, 1),
        };
        match self.dispatch_checked(id, &transport, write_req).await? {
            MachineResponse::WriteFile { bytes_written } => Ok(bytes_written),
            other => Err(SshError::Machine {
                error: MachineError::Protocol {
                    message: format!("unexpected response for edit write: {other:?}"),
                },
            }),
        }
    }

    pub fn discover_remote_prompt_sources(
        &self,
        id: &MachineId,
        expected_epoch: Option<u64>,
        grant: &LeaseGrant,
        server_home: &std::path::Path,
        working_dir: &str,
        switches: &PromptSwitches,
    ) -> Result<SshDiscoveryResult, SshError> {
        let transport = self.check_ready_for_op(id, expected_epoch)?;
        authorize_read_grant(grant)?;
        let resolved_dir = resolve_safe_path(&transport.remote_root(), &transport.protected_paths(), working_dir)
            .map_err(|err| match err {
                MachineError::ProtectedPath { path } => SshError::ProtectedPath { path },
                other => SshError::Machine { error: other },
            })?;
        let remote_home = transport.remote_home();
        let target = MachineTarget {
            machine_id: id.as_str().to_owned(),
            server_home: server_home.to_path_buf(),
            machine_home: remote_home.clone(),
            working_dir: resolved_dir.clone(),
            git_root: None,
            is_remote: true,
            project_trusted: true,
        };
        let (agents_files, diagnostics) = discover_agents_files(&target, switches, DEFAULT_MAX_SOURCE_BYTES);
        Ok(SshDiscoveryResult {
            host_id: id.clone(),
            remote_home,
            working_dir: resolved_dir,
            agents_files,
            diagnostics,
        })
    }

    pub fn machine_handle(&self, id: &MachineId, grant: LeaseGrant) -> Result<SshMachineHandle, SshError> {
        let host = self.get_host(id)?;
        Ok(SshMachineHandle {
            id: host.id,
            platform: host.platform,
            grant,
            hosts: Arc::clone(&self.hosts),
        })
    }

    async fn read_remote_text(
        &self,
        id: &MachineId,
        transport: &Arc<dyn SshTransport>,
        grant: &LeaseGrant,
        path: &str,
    ) -> Result<String, SshError> {
        let read_req = MachineRequest::ReadFile {
            lease_id: grant.lease_id.clone(),
            path: path.to_owned(),
            max_bytes: None,
        };
        match self.dispatch_checked(id, transport, read_req).await? {
            MachineResponse::ReadFile { content, .. } => Ok(content),
            other => Err(SshError::Machine {
                error: MachineError::Protocol {
                    message: format!("unexpected response for edit read: {other:?}"),
                },
            }),
        }
    }

    fn begin_bootstrap(&self, id: &MachineId) -> Result<(SshHost, Arc<dyn SshTransport>, String), SshError> {
        let mut guard = self.write_hosts()?;
        let entry = guard.get_mut(id).ok_or_else(|| SshError::HostNotFound {
            host_id: id.as_str().to_owned(),
        })?;
        let presented = entry.transport.present_host_key()?;
        entry.host.observed_host_key = Some(presented.fingerprint.clone());
        let pinned_fp = match &entry.host.pinned_host_key {
            Some(p) if entry.host.state != SshHostState::Unapproved => p.fingerprint.clone(),
            _ => {
                return Err(SshError::UnapprovedHostKey {
                    host_id: id.as_str().to_owned(),
                    presented_fingerprint: presented.fingerprint,
                });
            }
        };
        if pinned_fp != presented.fingerprint {
            return Err(entry.trip_key_mismatch(&pinned_fp, presented.fingerprint));
        }
        if let Some(key_ref) = &entry.host.key_ref
            && key_ref.encrypted
            && key_ref.passphrase_secret_id.is_none()
        {
            return Err(SshError::EncryptedKeyNeedsPassphrase {
                host_id: id.as_str().to_owned(),
                secret_id: key_ref.secret_id.as_str().to_owned(),
            });
        }
        let _ = build_ssh_command_args(&entry.host)?;
        entry.host.state = SshHostState::Bootstrapping;
        Ok((entry.host.clone(), Arc::clone(&entry.transport), pinned_fp))
    }

    fn handle_bootstrap_failure(&self, id: &MachineId, transport: &Arc<dyn SshTransport>, err: SshError) -> SshError {
        let final_err = match err {
            SshError::BootstrapInterrupted { host_id, stage, .. } => {
                let cleaned = transport.cleanup_staging().is_ok();
                SshError::BootstrapInterrupted {
                    host_id,
                    stage,
                    cleaned_up: cleaned,
                }
            }
            other => other,
        };
        if let Ok(mut guard) = self.hosts.write()
            && let Some(entry) = guard.get_mut(id)
        {
            if entry.host.state == SshHostState::Bootstrapping {
                entry.host.state = SshHostState::Disconnected;
            }
            entry.host.last_error = Some(final_err.to_string());
        }
        final_err
    }

    fn finish_bootstrap(
        &self,
        id: &MachineId,
        transport: &Arc<dyn SshTransport>,
        pinned_fp: &str,
        handshake: super::transport::DaemonHandshake,
    ) -> Result<SshBootstrapResult, SshError> {
        let presented = transport.present_host_key()?;
        let mut guard = self.write_hosts()?;
        let entry = guard.get_mut(id).ok_or_else(|| SshError::HostNotFound {
            host_id: id.as_str().to_owned(),
        })?;
        if presented.fingerprint != pinned_fp {
            return Err(entry.trip_key_mismatch(pinned_fp, presented.fingerprint));
        }
        entry.host.reconnect_epoch = entry.host.reconnect_epoch.saturating_add(1);
        entry.host.daemon_version = Some(handshake.daemon_version.clone());
        entry.host.remote_home = Some(handshake.remote_home.clone());
        entry.host.platform = handshake.platform;
        entry.host.state = SshHostState::Connected;
        entry.host.last_error = None;
        Ok(SshBootstrapResult {
            host_id: id.clone(),
            state: SshHostState::Connected,
            daemon_version: handshake.daemon_version,
            protocol_version: handshake.protocol_version,
            reconnect_epoch: entry.host.reconnect_epoch,
            remote_home: handshake.remote_home,
            platform: handshake.platform,
        })
    }

    fn check_ready_for_op(
        &self,
        id: &MachineId,
        expected_epoch: Option<u64>,
    ) -> Result<Arc<dyn SshTransport>, SshError> {
        let mut guard = self.write_hosts()?;
        let entry = guard.get_mut(id).ok_or_else(|| SshError::HostNotFound {
            host_id: id.as_str().to_owned(),
        })?;
        entry.verify_live_state(expected_epoch)
    }

    fn mark_disconnected(&self, id: &MachineId, reason: &str) {
        if let Ok(mut guard) = self.hosts.write()
            && let Some(entry) = guard.get_mut(id)
        {
            if entry.host.state == SshHostState::Connected {
                entry.host.state = SshHostState::Disconnected;
            }
            entry.host.last_error = Some(reason.to_owned());
        }
    }

    async fn dispatch_checked(
        &self,
        id: &MachineId,
        transport: &Arc<dyn SshTransport>,
        req: MachineRequest,
    ) -> Result<MachineResponse, SshError> {
        transport
            .dispatch(req)
            .await
            .map_err(|err| self.map_dispatch_error(id, err))
    }

    fn map_dispatch_error(&self, id: &MachineId, err: SshError) -> SshError {
        match err {
            SshError::Transport { message } => {
                self.mark_disconnected(id, &message);
                SshError::Disconnected {
                    host_id: id.as_str().to_owned(),
                    reason: message,
                }
            }
            other => other,
        }
    }

    fn read_hosts(&self) -> Result<std::sync::RwLockReadGuard<'_, BTreeMap<MachineId, HostEntry>>, SshError> {
        self.hosts.read().map_err(|_| SshError::Transport {
            message: "ssh host registry poisoned".to_owned(),
        })
    }

    fn write_hosts(&self) -> Result<std::sync::RwLockWriteGuard<'_, BTreeMap<MachineId, HostEntry>>, SshError> {
        self.hosts.write().map_err(|_| SshError::Transport {
            message: "ssh host registry poisoned".to_owned(),
        })
    }
}

impl MachineConnector for SshMachineManager {
    fn kind(&self) -> &KindId {
        &self.kind_id
    }

    fn connect(&self, machine: &MachineId) -> BoxFuture<'_, Result<MachineHost, ChordError>> {
        let id = machine.clone();
        Box::pin(async move {
            let boot = self.connect(&id).await.map_err(ssh_to_chord_error)?;
            let hidden = self
                .hosts
                .read()
                .ok()
                .and_then(|g| g.get(&id).map(|e| e.transport.protected_paths().all_roots()))
                .unwrap_or_default();
            Ok(MachineHost {
                id: boot.host_id,
                home: boot.remote_home.clone(),
                hidden,
                platform: boot.platform,
                uploads: boot.remote_home.join(".roam-uploads"),
                supports_kept_terminals: true,
            })
        })
    }

    fn status(&self, machine: &MachineId) -> BoxFuture<'_, Result<MachineStatus, ChordError>> {
        let id = machine.clone();
        Box::pin(async move {
            let host = self.get_host(&id).map_err(ssh_to_chord_error)?;
            Ok(host.state.to_machine_status())
        })
    }
}

pub struct SshMachineHandle {
    id: MachineId,
    platform: MachinePlatform,
    grant: LeaseGrant,
    hosts: Arc<RwLock<BTreeMap<MachineId, HostEntry>>>,
}

impl Machine for SshMachineHandle {
    fn id(&self) -> &MachineId {
        &self.id
    }

    fn platform(&self) -> MachinePlatform {
        self.platform
    }

    fn status(&self) -> MachineStatus {
        self.hosts
            .read()
            .ok()
            .and_then(|g| g.get(&self.id).map(|e| e.host.state.to_machine_status()))
            .unwrap_or(MachineStatus::Offline)
    }

    fn check_access(&self, access: MachineAccess) -> Result<(), MachineDenial> {
        let ticks: Vec<&str> = self.grant.ticks.iter().map(String::as_str).collect();
        let res = match access {
            MachineAccess::None => Ok(MachineAccess::None),
            MachineAccess::Read => MachineRule::authorize_read(self.grant.audience, Some(&ticks)),
            MachineAccess::Use => MachineRule::authorize_exec(self.grant.audience, Some(&ticks)),
        };
        res.map(|_| ()).map_err(|err| MachineDenial {
            text: err.to_string(),
            message_key: "ssh.work_rule_denied".to_owned(),
        })
    }

    fn host(&self) -> BoxFuture<'_, Result<MachineHost, ChordError>> {
        let id = self.id.clone();
        let hosts = Arc::clone(&self.hosts);
        Box::pin(async move {
            let guard = hosts.read().map_err(|_| ChordError {
                code: ChordErrorCode::Unavailable,
                reason: None,
                message: "ssh host registry poisoned".to_owned(),
                details: None,
            })?;
            let entry = guard.get(&id).ok_or_else(|| ChordError {
                code: ChordErrorCode::Gone,
                reason: None,
                message: format!("ssh host not found: {}", id.as_str()),
                details: None,
            })?;
            if entry.host.state != SshHostState::Connected {
                return Err(ChordError {
                    code: ChordErrorCode::Unavailable,
                    reason: None,
                    message: format!("ssh host {} is {:?}", id.as_str(), entry.host.state),
                    details: None,
                });
            }
            let home: PathBuf = entry
                .host
                .remote_home
                .clone()
                .unwrap_or_else(|| entry.transport.remote_home());
            Ok(MachineHost {
                id,
                home: home.clone(),
                hidden: entry.transport.protected_paths().all_roots(),
                platform: entry.host.platform,
                uploads: home.join(".roam-uploads"),
                supports_kept_terminals: true,
            })
        })
    }
}

fn authorize_request_for_grant(grant: &LeaseGrant, req: &MachineRequest) -> Result<(), SshError> {
    match req {
        MachineRequest::Stat { .. }
        | MachineRequest::ListFiles { .. }
        | MachineRequest::ReadFile { .. }
        | MachineRequest::Search { .. }
        | MachineRequest::ShellEnvSnapshot { .. } => authorize_read_grant(grant),
        _ => authorize_exec_grant(grant),
    }
}

fn authorize_read_grant(grant: &LeaseGrant) -> Result<(), SshError> {
    let ticks: Vec<&str> = grant.ticks.iter().map(String::as_str).collect();
    MachineRule::authorize_read(grant.audience, Some(&ticks))
        .map(|_| ())
        .map_err(|err| SshError::WorkRuleDenied {
            error: map_access_error(err),
        })
}

fn authorize_exec_grant(grant: &LeaseGrant) -> Result<(), SshError> {
    let ticks: Vec<&str> = grant.ticks.iter().map(String::as_str).collect();
    MachineRule::authorize_exec(grant.audience, Some(&ticks))
        .map(|_| ())
        .map_err(|err| SshError::WorkRuleDenied {
            error: map_access_error(err),
        })
}

fn map_access_error(err: MachineAccessError) -> MachineError {
    match err {
        MachineAccessError::AccessDenied {
            required,
            actual,
            denial,
        } => MachineError::AccessDenied {
            required,
            actual,
            message: denial.text,
        },
    }
}

fn ssh_to_chord_error(err: SshError) -> ChordError {
    let code = match &err {
        SshError::HostNotFound { .. } => ChordErrorCode::Gone,
        SshError::InvalidConfig { .. } | SshError::JumpHostInvalid { .. } => ChordErrorCode::Invalid,
        SshError::AuthDenied { .. } | SshError::WorkRuleDenied { .. } | SshError::ProtectedPath { .. } => {
            ChordErrorCode::Forbidden
        }
        _ => ChordErrorCode::Unavailable,
    };
    ChordError {
        code,
        reason: None,
        message: err.to_string(),
        details: None,
    }
}

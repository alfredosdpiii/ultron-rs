//! Pluggable `PortCarrier` trait, carrier registry, local loopback carrier,
//! and SSH tunnel carrier adapter.

use super::types::{ForwardError, normalize_public_addr};
use crate::machine::ssh::{SshHostState, SshMachineManager};
use roam_core::id::MachineId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use tokio::net::TcpStream;

pub type CarrierFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const LOCAL_CARRIER_ID: &str = "local-loopback";
pub const SSH_CARRIER_ID: &str = "ssh-tunnel";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CarrierDescriptor {
    pub id: String,
    pub kind: String,
    pub available: bool,
}

#[derive(Debug)]
pub struct CarrierBinding {
    pub binding_id: String,
    pub carrier_id: String,
    pub public_addr: String,
    pub upstream_addr: String,
    /// Optional real per-forward listener bound by the carrier for isolated-origin serving.
    pub listener: Option<StdTcpListener>,
}

/// Pluggable transport carrier that allocates a per-forward address and dials the target app.
pub trait PortCarrier: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> &str;
    fn supports_machine(&self, machine_id: &str) -> bool;
    fn check_available(&self, machine_id: &str) -> Result<(), ForwardError>;
    fn allocate(
        &self,
        machine_id: &str,
        target_host: &str,
        target_port: u16,
        preferred_public_addr: Option<&str>,
    ) -> Result<CarrierBinding, ForwardError>;
    fn release(&self, _binding_id: &str) {}
    fn connect_upstream(&self, upstream_addr: &str) -> CarrierFuture<'_, Result<TcpStream, ForwardError>>;
}

/// Registry of named `PortCarrier` implementations.
#[derive(Default)]
pub struct PortCarrierRegistry {
    carriers: RwLock<BTreeMap<String, Arc<dyn PortCarrier>>>,
}

impl PortCarrierRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, carrier: Arc<dyn PortCarrier>) {
        if let Ok(mut guard) = self.carriers.write() {
            guard.insert(carrier.id().to_owned(), carrier);
        }
    }

    pub fn unregister(&self, carrier_id: &str) -> bool {
        self.carriers
            .write()
            .ok()
            .and_then(|mut guard| guard.remove(carrier_id))
            .is_some()
    }

    pub fn get(&self, carrier_id: &str) -> Option<Arc<dyn PortCarrier>> {
        self.carriers
            .read()
            .ok()
            .and_then(|guard| guard.get(carrier_id).cloned())
    }

    pub fn resolve(
        &self,
        machine_id: &str,
        preferred_carrier: Option<&str>,
    ) -> Result<Arc<dyn PortCarrier>, ForwardError> {
        let guard = self.carriers.read().map_err(|_| ForwardError::CarrierUnavailable {
            carrier_id: preferred_carrier.unwrap_or("unknown").to_owned(),
            reason: "carrier registry lock poisoned".to_owned(),
        })?;

        if let Some(cid) = preferred_carrier {
            let carrier = guard
                .get(cid)
                .cloned()
                .ok_or_else(|| ForwardError::CarrierUnavailable {
                    carrier_id: cid.to_owned(),
                    reason: "carrier is not registered".to_owned(),
                })?;
            carrier.check_available(machine_id)?;
            return Ok(carrier);
        }

        let mut last_err: Option<ForwardError> = None;
        for carrier in guard.values() {
            if carrier.supports_machine(machine_id) {
                match carrier.check_available(machine_id) {
                    Ok(()) => return Ok(Arc::clone(carrier)),
                    Err(err) => last_err = Some(err),
                }
            }
        }

        Err(last_err.unwrap_or_else(|| ForwardError::CarrierUnavailable {
            carrier_id: "none".to_owned(),
            reason: format!("no port carrier available for machine `{machine_id}`"),
        }))
    }

    pub fn list(&self) -> Vec<CarrierDescriptor> {
        let Ok(guard) = self.carriers.read() else {
            return Vec::new();
        };
        guard
            .values()
            .map(|c| CarrierDescriptor {
                id: c.id().to_owned(),
                kind: c.kind().to_owned(),
                available: c.check_available("local").is_ok(),
            })
            .collect()
    }
}

/// Local loopback carrier that binds a real per-forward `TcpListener` on `127.0.0.1`
/// and dials the local target application directly.
pub struct LocalLoopbackCarrier {
    available: RwLock<bool>,
    bind_real_listener: bool,
    seq: std::sync::atomic::AtomicU64,
}

impl LocalLoopbackCarrier {
    pub fn new() -> Self {
        Self {
            available: RwLock::new(true),
            bind_real_listener: true,
            seq: std::sync::atomic::AtomicU64::new(1),
        }
    }

    /// Creates a logical-only loopback carrier (no OS socket bind) useful for high-speed fuzzing.
    pub fn logical_only() -> Self {
        Self {
            available: RwLock::new(true),
            bind_real_listener: false,
            seq: std::sync::atomic::AtomicU64::new(1),
        }
    }

    pub fn set_available(&self, available: bool) {
        if let Ok(mut guard) = self.available.write() {
            *guard = available;
        }
    }
}

impl Default for LocalLoopbackCarrier {
    fn default() -> Self {
        Self::new()
    }
}

impl PortCarrier for LocalLoopbackCarrier {
    fn id(&self) -> &str {
        LOCAL_CARRIER_ID
    }

    fn kind(&self) -> &str {
        "local"
    }

    fn supports_machine(&self, machine_id: &str) -> bool {
        machine_id == "local" || machine_id == "this-device" || machine_id.starts_with("local:")
    }

    fn check_available(&self, _machine_id: &str) -> Result<(), ForwardError> {
        let ok = self.available.read().is_ok_and(|g| *g);
        if ok {
            Ok(())
        } else {
            Err(ForwardError::CarrierUnavailable {
                carrier_id: self.id().to_owned(),
                reason: "local loopback carrier is currently unavailable".to_owned(),
            })
        }
    }

    fn allocate(
        &self,
        machine_id: &str,
        target_host: &str,
        target_port: u16,
        preferred_public_addr: Option<&str>,
    ) -> Result<CarrierBinding, ForwardError> {
        self.check_available(machine_id)?;
        let n = self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let upstream_addr = if target_host.contains(':') {
            format!("[{target_host}]:{target_port}")
        } else {
            format!("{target_host}:{target_port}")
        };

        if !self.bind_real_listener {
            let public_addr = match preferred_public_addr {
                Some(raw) => normalize_public_addr(raw)?,
                None => format!("127.0.0.1:{}", 40_000u32 + (n as u32 % 20_000)),
            };
            return Ok(CarrierBinding {
                binding_id: format!("local-b{n}"),
                carrier_id: self.id().to_owned(),
                public_addr,
                upstream_addr,
                listener: None,
            });
        }

        let bind_spec = match preferred_public_addr {
            Some(raw) => {
                let norm = normalize_public_addr(raw)?;
                if norm.parse::<SocketAddr>().is_ok() {
                    norm
                } else {
                    // Non-socket logical preferred address: still bind an ephemeral local port
                    // so the forward can serve traffic if dialed, while preserving the logical address.
                    return Ok(CarrierBinding {
                        binding_id: format!("local-b{n}"),
                        carrier_id: self.id().to_owned(),
                        public_addr: norm,
                        upstream_addr,
                        listener: None,
                    });
                }
            }
            None => "127.0.0.1:0".to_owned(),
        };

        let listener = StdTcpListener::bind(&bind_spec).map_err(|err| ForwardError::CarrierUnavailable {
            carrier_id: self.id().to_owned(),
            reason: format!("bind `{bind_spec}` failed: {err}"),
        })?;
        listener
            .set_nonblocking(true)
            .map_err(|err| ForwardError::CarrierUnavailable {
                carrier_id: self.id().to_owned(),
                reason: format!("set_nonblocking failed: {err}"),
            })?;
        let bound_addr = listener.local_addr().map_err(|err| ForwardError::CarrierUnavailable {
            carrier_id: self.id().to_owned(),
            reason: format!("local_addr failed: {err}"),
        })?;

        Ok(CarrierBinding {
            binding_id: format!("local-b{n}"),
            carrier_id: self.id().to_owned(),
            public_addr: bound_addr.to_string(),
            upstream_addr,
            listener: Some(listener),
        })
    }

    fn connect_upstream(&self, upstream_addr: &str) -> CarrierFuture<'_, Result<TcpStream, ForwardError>> {
        let addr = upstream_addr.to_owned();
        Box::pin(async move {
            let stream = TcpStream::connect(&addr)
                .await
                .map_err(|err| ForwardError::UpstreamUnavailable {
                    reason: format!("connect `{addr}` failed: {err}"),
                })?;
            drop(stream.set_nodelay(true));
            Ok(stream)
        })
    }
}

/// SSH tunnel carrier adapter backed by `SshMachineManager`.
/// Verifies the target SSH machine is registered and `Connected` before allocating a forward.
pub struct SshTunnelCarrier {
    ssh_machines: Arc<SshMachineManager>,
    tunnel_overrides: RwLock<BTreeMap<String, String>>,
    seq: std::sync::atomic::AtomicU64,
}

impl SshTunnelCarrier {
    pub fn new(ssh_machines: Arc<SshMachineManager>) -> Self {
        Self {
            ssh_machines,
            tunnel_overrides: RwLock::new(BTreeMap::new()),
            seq: std::sync::atomic::AtomicU64::new(1),
        }
    }

    /// Maps an SSH machine ID to a local tunnel endpoint (used in tests and SSH `-L` adapters).
    pub fn set_tunnel_endpoint(&self, machine_id: impl Into<String>, endpoint: impl Into<String>) {
        if let Ok(mut guard) = self.tunnel_overrides.write() {
            guard.insert(machine_id.into(), endpoint.into());
        }
    }
}

impl PortCarrier for SshTunnelCarrier {
    fn id(&self) -> &str {
        SSH_CARRIER_ID
    }

    fn kind(&self) -> &str {
        "ssh"
    }

    fn supports_machine(&self, machine_id: &str) -> bool {
        let Ok(parsed) = MachineId::try_from(machine_id) else {
            return false;
        };
        self.ssh_machines.get_host(&parsed).is_ok()
    }

    fn check_available(&self, machine_id: &str) -> Result<(), ForwardError> {
        let parsed = MachineId::try_from(machine_id).map_err(|_| ForwardError::CarrierUnavailable {
            carrier_id: self.id().to_owned(),
            reason: format!("invalid SSH machine id `{machine_id}`"),
        })?;
        let host = self
            .ssh_machines
            .get_host(&parsed)
            .map_err(|err| ForwardError::CarrierUnavailable {
                carrier_id: self.id().to_owned(),
                reason: err.to_string(),
            })?;
        if host.state != SshHostState::Connected {
            return Err(ForwardError::CarrierUnavailable {
                carrier_id: self.id().to_owned(),
                reason: format!("SSH machine `{machine_id}` is not connected"),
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
        let n = self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let upstream_addr = self
            .tunnel_overrides
            .read()
            .ok()
            .and_then(|g| g.get(machine_id).cloned())
            .unwrap_or_else(|| format!("{target_host}:{target_port}"));

        let listener = StdTcpListener::bind("127.0.0.1:0").map_err(|err| ForwardError::CarrierUnavailable {
            carrier_id: self.id().to_owned(),
            reason: format!("bind SSH tunnel forward listener failed: {err}"),
        })?;
        listener
            .set_nonblocking(true)
            .map_err(|err| ForwardError::CarrierUnavailable {
                carrier_id: self.id().to_owned(),
                reason: format!("set_nonblocking failed: {err}"),
            })?;
        let bound_addr = listener.local_addr().map_err(|err| ForwardError::CarrierUnavailable {
            carrier_id: self.id().to_owned(),
            reason: format!("local_addr failed: {err}"),
        })?;
        let public_addr = match preferred_public_addr {
            Some(raw) => normalize_public_addr(raw)?,
            None => bound_addr.to_string(),
        };
        Ok(CarrierBinding {
            binding_id: format!("ssh-b{n}"),
            carrier_id: self.id().to_owned(),
            public_addr,
            upstream_addr,
            listener: Some(listener),
        })
    }

    fn connect_upstream(&self, upstream_addr: &str) -> CarrierFuture<'_, Result<TcpStream, ForwardError>> {
        let addr = upstream_addr.to_owned();
        Box::pin(async move {
            let stream = TcpStream::connect(&addr)
                .await
                .map_err(|err| ForwardError::UpstreamUnavailable {
                    reason: format!("SSH tunnel upstream `{addr}` failed: {err}"),
                })?;
            drop(stream.set_nodelay(true));
            Ok(stream)
        })
    }
}

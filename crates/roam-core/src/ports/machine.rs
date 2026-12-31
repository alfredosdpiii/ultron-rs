use crate::id::{ForwardId, KindId, MachineId};
use crate::ports::plugins::BoxFuture;
use crate::wire::codec_error::ChordError;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachinePlatform {
    Posix,
    Windows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineStatus {
    Online,
    Offline,
    Connecting,
    Degraded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineAccess {
    None,
    Read,
    Use,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineDenial {
    pub text: String,
    pub message_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineHost {
    pub id: MachineId,
    pub home: PathBuf,
    pub hidden: Vec<PathBuf>,
    pub platform: MachinePlatform,
    pub uploads: PathBuf,
    pub supports_kept_terminals: bool,
}

/// Object-safe connector for opening and inspecting a [`MachineHost`].
pub trait MachineConnector: Send + Sync {
    fn kind(&self) -> &KindId;
    fn connect(&self, machine: &MachineId) -> BoxFuture<'_, Result<MachineHost, ChordError>>;
    fn status(&self, machine: &MachineId) -> BoxFuture<'_, Result<MachineStatus, ChordError>>;
}

/// Object-safe machine interface exposed to server plugins.
pub trait Machine: Send + Sync {
    fn id(&self) -> &MachineId;
    fn platform(&self) -> MachinePlatform;
    fn status(&self) -> MachineStatus;
    fn check_access(&self, access: MachineAccess) -> Result<(), MachineDenial>;
    fn host(&self) -> BoxFuture<'_, Result<MachineHost, ChordError>>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardOpen {
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
    pub opened_by: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardPublic {
    pub forward: ForwardId,
    pub public: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardRecord {
    pub id: ForwardId,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub public: bool,
    pub opened_by: String,
}

/// Port forwarding carrier per machine kind (`ForwardCarrier` in upstream `@earendil-works/ultron-roam/v1/server/ports`).
pub trait PortCarrier: Send + Sync {
    fn kind(&self) -> &KindId;
    fn read(&self, machine: &MachineId) -> BoxFuture<'_, Result<Vec<ForwardRecord>, ChordError>>;
    fn open(&self, machine: &MachineId, request: ForwardOpen) -> BoxFuture<'_, Result<ForwardRecord, ChordError>>;
    fn set_public(
        &self,
        machine: &MachineId,
        request: ForwardPublic,
    ) -> BoxFuture<'_, Result<ForwardRecord, ChordError>>;
    fn close(&self, machine: &MachineId, forward: &ForwardId) -> BoxFuture<'_, Result<(), ChordError>>;
}

pub type ForwardCarrier = dyn PortCarrier;

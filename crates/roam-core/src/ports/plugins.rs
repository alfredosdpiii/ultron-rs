use crate::id::{PluginId, Sequence};
use crate::wire::codec_error::ChordError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::future::Future;
use std::pin::Pin;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const MANIFEST_FILE_MAX_BYTES: usize = 16_384;
pub const MANIFEST_NAME_MAX_LEN: usize = 128;
pub const MANIFEST_TITLE_MAX_LEN: usize = 200;
pub const MANIFEST_DESCRIPTION_MAX_LEN: usize = 600;
pub const MANIFEST_VERSION_MAX_LEN: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginOrigin {
    Earendil,
    Installed,
    Yours,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginDefault {
    On,
    Off,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub name: PluginId,
    pub version: String,
    pub title: String,
    pub description: String,
    pub icon: Option<String>,
    pub requires: Vec<PluginId>,
    pub default: PluginDefault,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<PluginOrigin>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    State,
    Method,
    Event,
    Keyed,
    Query,
    Ordered,
    Cached,
    Tick,
    Route,
    Registry,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapabilityDescriptor {
    pub plugin: PluginId,
    pub contract: String,
    pub version: u32,
    pub fingerprint: String,
    pub kind: CapabilityKind,
    pub member: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_tick: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilitySide {
    State,
    Args,
    Result,
    Keyed,
    Event,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilityChange {
    pub member: String,
    pub side: CompatibilitySide,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompatibilityVersion {
    pub version: u32,
    pub fingerprint: String,
    #[serde(default)]
    pub changes: Vec<CompatibilityChange>,
    #[serde(default)]
    pub grants: Vec<String>,
    #[serde(default)]
    pub members: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompatibilityHistory {
    pub contract: String,
    pub current_version: u32,
    pub min_supported_version: u32,
    pub versions: Vec<CompatibilityVersion>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Generation(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CallId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permit {
    pub generation: Generation,
    pub caller_kind: String,
    pub caller_id: Option<String>,
    pub granted_ticks: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Offers {
    pub contracts: Vec<CapabilityDescriptor>,
    pub routes: Vec<String>,
    pub registries: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct GuestOffers {
    pub contracts: Vec<CapabilityDescriptor>,
    pub routes: Vec<String>,
    pub registries: Vec<String>,
    pub scope_adapter_version: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuestCall {
    pub call_id: CallId,
    pub contract: String,
    pub member: String,
    pub args: Value,
    #[serde(default)]
    pub trace: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GuestReply {
    pub call_id: CallId,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MigrateChunkReq {
    pub table: String,
    pub from_version: u32,
    pub to_version: u32,
    pub rows: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MigrateChunkReply {
    pub patched_rows: Vec<Value>,
    pub next_version: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum StagedWrite {
    Put { table: String, key: Value, row: Value },
    Update { table: String, key: Value, patch: Value },
    Delete { table: String, key: Value },
    UpdateWhere { table: String, filter: Value, patch: Value },
    DeleteWhere { table: String, filter: Value },
}

/// Host callbacks invoked by the Node guest over NDJSON JSON-RPC.
/// SQLite `BEGIN IMMEDIATE` is never held across any IPC callback.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum GuestStoreCallback {
    SnapshotGet {
        table: String,
        key: Value,
    },
    SnapshotPage {
        table: String,
        query_ast: Value,
        limit: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    TxCommit {
        base_seq: Sequence,
        ops: Vec<StagedWrite>,
    },
}

/// Synchronous handle to the active Chord store transaction for in-process built-in server facets.
pub trait ChordTxHandle: Send {
    fn get_row(&self, table: &str, key: &Value) -> Result<Option<Value>, ChordError>;
    fn put_row(&mut self, table: &str, key: &Value, row: &Value) -> Result<(), ChordError>;
    fn delete_row(&mut self, table: &str, key: &Value) -> Result<(), ChordError>;
}

/// Registrar passed to in-process built-in server facets during host boot.
pub trait ServerRegistrar: Send {
    fn register_capability(&mut self, capability: CapabilityDescriptor) -> Result<(), ChordError>;
    fn register_route(&mut self, route_path: &str) -> Result<(), ChordError>;
    fn register_registry(&mut self, registry_name: &str) -> Result<(), ChordError>;
}

/// Registrar passed to in-process built-in worker facets during worker boot.
pub trait WorkerRegistrar: Send {
    fn register_capability(&mut self, capability: CapabilityDescriptor) -> Result<(), ChordError>;
    fn register_registry(&mut self, registry_name: &str) -> Result<(), ChordError>;
}

/// In-process built-in Rust server facet (all 44 built-ins; zero-unsafe build.rs registry).
pub trait BuiltInServerFacet: Send + Sync {
    fn manifest(&self) -> PluginManifest;
    fn register(&self, tx: &mut dyn ChordTxHandle, reg: &mut dyn ServerRegistrar) -> Result<Offers, ChordError>;
}

/// In-process built-in Rust worker facet.
pub trait BuiltInWorkerFacet: Send + Sync {
    fn manifest(&self) -> PluginManifest;
    fn register(&self, reg: &mut dyn WorkerRegistrar) -> Result<Offers, ChordError>;
}

/// Out-of-process pinned Node v1 host exclusively for third-party JS/TS plugins.
/// SQLite `BEGIN IMMEDIATE` is never held across any method of this trait.
pub trait ThirdPartyNodeHost: Send + Sync {
    fn prepare(
        &self,
        generation: Generation,
        manifest: PluginManifest,
    ) -> BoxFuture<'_, Result<GuestOffers, ChordError>>;
    fn invoke(
        &self,
        generation: Generation,
        permit: Permit,
        call: GuestCall,
    ) -> BoxFuture<'_, Result<GuestReply, ChordError>>;
    fn abort(&self, generation: Generation, call_id: CallId) -> BoxFuture<'_, ()>;
    fn migrate_chunk(
        &self,
        generation: Generation,
        req: MigrateChunkReq,
    ) -> BoxFuture<'_, Result<MigrateChunkReply, ChordError>>;
    fn dispose(&self, generation: Generation) -> BoxFuture<'_, Result<(), ChordError>>;
}

use crate::BuiltinPluginDescriptor;
use crate::runtime::dispatch::{BuiltInCallable, BuiltInWorkerCallable, OfferRef};
use roam_core::PluginId;
use roam_core::plugin::{ContractRequirement, FacetError};
use roam_core::ports::plugins::{
    BuiltInServerFacet, BuiltInWorkerFacet, CapabilityDescriptor, ChordTxHandle, CompatibilityHistory, Generation,
    Offers, PluginManifest, ServerRegistrar, WorkerRegistrar,
};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisposeReason {
    Rollback,
    GenerationReplaced,
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisposeCtx {
    pub generation: Generation,
    pub plugin_id: PluginId,
    pub reason: DisposeReason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindRegistration {
    pub kind_name: String,
    pub title: String,
}

pub trait ServerRegistrationSink: Send {
    fn register_callable(&mut self, callable: Arc<dyn BuiltInCallable>) -> Result<(), FacetError>;
    fn register_compatibility(&mut self, history: CompatibilityHistory) -> Result<(), FacetError>;
    fn register_kind(&mut self, kind: KindRegistration) -> Result<(), FacetError>;
}

pub trait WorkerRegistrationSink: Send {
    fn register_worker_callable(&mut self, callable: Arc<dyn BuiltInWorkerCallable>) -> Result<(), FacetError>;
    fn register_compatibility(&mut self, history: CompatibilityHistory) -> Result<(), FacetError>;
}

pub trait OfferLookup: Send + Sync {
    fn lookup(&self, contract: &str, member: &str) -> Option<OfferRef>;
}

pub struct RegisterServerCtx<'a> {
    generation: Generation,
    plugin_id: PluginId,
    tx: &'a mut dyn ChordTxHandle,
    registrar: &'a mut dyn ServerRegistrar,
    sink: &'a mut dyn ServerRegistrationSink,
}

impl<'a> RegisterServerCtx<'a> {
    pub fn new(
        generation: Generation,
        plugin_id: PluginId,
        tx: &'a mut dyn ChordTxHandle,
        registrar: &'a mut dyn ServerRegistrar,
        sink: &'a mut dyn ServerRegistrationSink,
    ) -> Self {
        Self {
            generation,
            plugin_id,
            tx,
            registrar,
            sink,
        }
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    pub fn plugin_id(&self) -> &PluginId {
        &self.plugin_id
    }

    pub fn tx(&mut self) -> &mut dyn ChordTxHandle {
        self.tx
    }

    pub fn registrar(&mut self) -> &mut dyn ServerRegistrar {
        self.registrar
    }

    pub fn register_capability(&mut self, descriptor: CapabilityDescriptor) -> Result<(), FacetError> {
        self.registrar.register_capability(descriptor).map_err(FacetError::from)
    }

    pub fn register_route(&mut self, route_path: &str) -> Result<(), FacetError> {
        self.registrar.register_route(route_path).map_err(FacetError::from)
    }

    pub fn register_registry(&mut self, registry_name: &str) -> Result<(), FacetError> {
        self.registrar
            .register_registry(registry_name)
            .map_err(FacetError::from)
    }

    pub fn register_callable(&mut self, callable: Arc<dyn BuiltInCallable>) -> Result<(), FacetError> {
        self.sink.register_callable(callable)
    }

    pub fn register_compatibility(&mut self, history: CompatibilityHistory) -> Result<(), FacetError> {
        self.sink.register_compatibility(history)
    }

    pub fn register_kind(&mut self, kind: KindRegistration) -> Result<(), FacetError> {
        self.sink.register_kind(kind)
    }

    pub fn delegate_legacy(&mut self, facet: &dyn BuiltInServerFacet) -> Result<Offers, FacetError> {
        facet.register(self.tx, self.registrar).map_err(FacetError::from)
    }
}

pub struct RegisterWorkerCtx<'a> {
    generation: Generation,
    plugin_id: PluginId,
    registrar: &'a mut dyn WorkerRegistrar,
    sink: &'a mut dyn WorkerRegistrationSink,
}

impl<'a> RegisterWorkerCtx<'a> {
    pub fn new(
        generation: Generation,
        plugin_id: PluginId,
        registrar: &'a mut dyn WorkerRegistrar,
        sink: &'a mut dyn WorkerRegistrationSink,
    ) -> Self {
        Self {
            generation,
            plugin_id,
            registrar,
            sink,
        }
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    pub fn plugin_id(&self) -> &PluginId {
        &self.plugin_id
    }

    pub fn registrar(&mut self) -> &mut dyn WorkerRegistrar {
        self.registrar
    }

    pub fn register_capability(&mut self, descriptor: CapabilityDescriptor) -> Result<(), FacetError> {
        self.registrar.register_capability(descriptor).map_err(FacetError::from)
    }

    pub fn register_registry(&mut self, registry_name: &str) -> Result<(), FacetError> {
        self.registrar
            .register_registry(registry_name)
            .map_err(FacetError::from)
    }

    pub fn register_callable(&mut self, callable: Arc<dyn BuiltInWorkerCallable>) -> Result<(), FacetError> {
        self.sink.register_worker_callable(callable)
    }

    pub fn register_compatibility(&mut self, history: CompatibilityHistory) -> Result<(), FacetError> {
        self.sink.register_compatibility(history)
    }

    pub fn try_register_route(&mut self, route_path: &str) -> Result<(), FacetError> {
        Err(FacetError::WorkerIsolationViolation {
            plugin: self.plugin_id.clone(),
            action: format!("worker facet cannot register HTTP route {route_path:?}"),
        })
    }

    pub fn try_access_chord_tx(&self) -> Result<(), FacetError> {
        Err(FacetError::WorkerIsolationViolation {
            plugin: self.plugin_id.clone(),
            action: "worker facet cannot access server ChordTxHandle".to_owned(),
        })
    }

    pub fn delegate_legacy(&mut self, facet: &dyn BuiltInWorkerFacet) -> Result<Offers, FacetError> {
        facet.register(self.registrar).map_err(FacetError::from)
    }
}

pub struct StartCtx<'a> {
    generation: Generation,
    plugin_id: PluginId,
    optional_peers: &'a BTreeMap<PluginId, Option<PluginId>>,
    lookup: &'a dyn OfferLookup,
}

impl<'a> StartCtx<'a> {
    pub fn new(
        generation: Generation,
        plugin_id: PluginId,
        optional_peers: &'a BTreeMap<PluginId, Option<PluginId>>,
        lookup: &'a dyn OfferLookup,
    ) -> Self {
        Self {
            generation,
            plugin_id,
            optional_peers,
            lookup,
        }
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    pub fn plugin_id(&self) -> &PluginId {
        &self.plugin_id
    }

    pub fn resolve_offer(&self, contract: &str, member: &str) -> Option<OfferRef> {
        self.lookup.lookup(contract, member)
    }

    pub fn optional_peer(&self, peer: &PluginId) -> Option<&PluginId> {
        self.optional_peers.get(peer).and_then(Option::as_ref)
    }

    pub fn optional_peers(&self) -> &BTreeMap<PluginId, Option<PluginId>> {
        self.optional_peers
    }
}

pub trait BuiltInServerRuntimeFacet: Send + Sync {
    fn manifest(&self) -> PluginManifest;

    fn optional_requires(&self) -> Vec<PluginId> {
        Vec::new()
    }

    fn can_preregister(&self) -> bool {
        true
    }

    fn compatibility(&self) -> Vec<CompatibilityHistory> {
        Vec::new()
    }

    fn contract_requirements(&self) -> Vec<ContractRequirement> {
        Vec::new()
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError>;

    fn start(&self, _ctx: &mut StartCtx<'_>) -> Result<(), FacetError> {
        Ok(())
    }

    fn dispose(&self, _ctx: &DisposeCtx) -> Result<(), FacetError> {
        Ok(())
    }
}

pub trait BuiltInWorkerRuntimeFacet: Send + Sync {
    fn manifest(&self) -> PluginManifest;

    fn optional_requires(&self) -> Vec<PluginId> {
        Vec::new()
    }

    fn can_preregister(&self) -> bool {
        true
    }

    fn compatibility(&self) -> Vec<CompatibilityHistory> {
        Vec::new()
    }

    fn contract_requirements(&self) -> Vec<ContractRequirement> {
        Vec::new()
    }

    fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError>;

    fn start(&self, _ctx: &mut StartCtx<'_>) -> Result<(), FacetError> {
        Ok(())
    }

    fn dispose(&self, _ctx: &DisposeCtx) -> Result<(), FacetError> {
        Ok(())
    }
}

pub struct LegacyServerFacetAdapter<F> {
    inner: F,
}

impl<F: BuiltInServerFacet> LegacyServerFacetAdapter<F> {
    pub fn new(inner: F) -> Self {
        Self { inner }
    }
}

impl<F: BuiltInServerFacet> BuiltInServerRuntimeFacet for LegacyServerFacetAdapter<F> {
    fn manifest(&self) -> PluginManifest {
        self.inner.manifest()
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.delegate_legacy(&self.inner)
    }
}

pub struct LegacyWorkerFacetAdapter<F> {
    inner: F,
}

impl<F: BuiltInWorkerFacet> LegacyWorkerFacetAdapter<F> {
    pub fn new(inner: F) -> Self {
        Self { inner }
    }
}

impl<F: BuiltInWorkerFacet> BuiltInWorkerRuntimeFacet for LegacyWorkerFacetAdapter<F> {
    fn manifest(&self) -> PluginManifest {
        self.inner.manifest()
    }

    fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.delegate_legacy(&self.inner)
    }
}

#[derive(Clone, Copy)]
pub struct BuiltinPluginEntry {
    pub descriptor: BuiltinPluginDescriptor,
    pub server_facet: fn() -> Option<Box<dyn BuiltInServerRuntimeFacet>>,
    pub worker_facet: fn() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>>,
}

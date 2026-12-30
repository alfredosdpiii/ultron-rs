use crate::runtime::dispatch::{BuiltInCallable, OfferRef};
use crate::runtime::lifecycle::{
    BuiltInServerRuntimeFacet, DisposeCtx, DisposeReason, KindRegistration, OfferLookup, RegisterServerCtx,
    ServerRegistrationSink, StartCtx,
};
use roam_core::PluginId;
use roam_core::plugin::{
    ActivationStage, CallContext, CallerIdentity, FacetError, PluginNode, check_schema_compatibility, plan_activation,
};
use roam_core::ports::plugins::{
    CapabilityDescriptor, ChordTxHandle, CompatibilityHistory, Generation, Offers, ServerRegistrar,
};
use roam_core::wire::codec_error::{ChordError, ChordErrorCode, ChordErrorReason};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct InMemoryChordTx {
    rows: BTreeMap<(String, String), Value>,
}

impl InMemoryChordTx {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> &BTreeMap<(String, String), Value> {
        &self.rows
    }

    fn encode_key(key: &Value) -> Result<String, ChordError> {
        serde_json::to_string(key).map_err(|err| ChordError {
            code: ChordErrorCode::Invalid,
            reason: Some(ChordErrorReason::Args),
            message: format!("invalid key json: {err}"),
            details: None,
        })
    }
}

impl ChordTxHandle for InMemoryChordTx {
    fn get_row(&self, table: &str, key: &Value) -> Result<Option<Value>, ChordError> {
        let encoded = Self::encode_key(key)?;
        Ok(self.rows.get(&(table.to_owned(), encoded)).cloned())
    }

    fn put_row(&mut self, table: &str, key: &Value, row: &Value) -> Result<(), ChordError> {
        let encoded = Self::encode_key(key)?;
        self.rows.insert((table.to_owned(), encoded), row.clone());
        Ok(())
    }

    fn delete_row(&mut self, table: &str, key: &Value) -> Result<(), ChordError> {
        let encoded = Self::encode_key(key)?;
        self.rows.remove(&(table.to_owned(), encoded));
        Ok(())
    }
}

struct ServerStageBuffer {
    generation: Generation,
    offers: BTreeMap<(String, String), (OfferRef, CapabilityDescriptor)>,
    callables: BTreeMap<(String, String), Arc<dyn BuiltInCallable>>,
    routes: BTreeMap<String, PluginId>,
    registries: BTreeMap<String, PluginId>,
    kinds: BTreeMap<String, (PluginId, KindRegistration)>,
    compatibility: BTreeMap<String, CompatibilityHistory>,
}

impl ServerStageBuffer {
    fn new(generation: Generation) -> Self {
        Self {
            generation,
            offers: BTreeMap::new(),
            callables: BTreeMap::new(),
            routes: BTreeMap::new(),
            registries: BTreeMap::new(),
            kinds: BTreeMap::new(),
            compatibility: BTreeMap::new(),
        }
    }

    fn stage_offers(&mut self, plugin_id: &PluginId, offers: &Offers) -> Result<(), FacetError> {
        for cap in &offers.contracts {
            self.insert_capability(plugin_id, cap.clone())?;
        }
        for route in &offers.routes {
            self.insert_route(plugin_id, route)?;
        }
        for reg in &offers.registries {
            self.insert_registry(plugin_id, reg)?;
        }
        Ok(())
    }

    fn insert_capability(&mut self, plugin_id: &PluginId, cap: CapabilityDescriptor) -> Result<(), FacetError> {
        let key = (cap.contract.clone(), cap.member.clone());
        if let Some((existing, _)) = self.offers.get(&key) {
            if &existing.plugin_id == plugin_id {
                return Ok(());
            }
            return Err(FacetError::Collision {
                resource_kind: "capability".to_owned(),
                key: format!("{}.{}", key.0, key.1),
                existing_plugin: existing.plugin_id.clone(),
                incoming_plugin: plugin_id.clone(),
            });
        }
        let requires_trusted = self
            .callables
            .get(&key)
            .is_some_and(|callable| callable.requires_trusted());
        let offer_ref = OfferRef {
            generation: self.generation,
            plugin_id: plugin_id.clone(),
            contract: cap.contract.clone(),
            member: cap.member.clone(),
            version: cap.version,
            kind: cap.kind,
            requires_trusted,
        };
        self.offers.insert(key, (offer_ref, cap));
        Ok(())
    }

    fn insert_route(&mut self, plugin_id: &PluginId, route: &str) -> Result<(), FacetError> {
        if let Some(existing) = self.routes.get(route) {
            if existing == plugin_id {
                return Ok(());
            }
            return Err(FacetError::Collision {
                resource_kind: "route".to_owned(),
                key: route.to_owned(),
                existing_plugin: existing.clone(),
                incoming_plugin: plugin_id.clone(),
            });
        }
        self.routes.insert(route.to_owned(), plugin_id.clone());
        Ok(())
    }

    fn insert_registry(&mut self, plugin_id: &PluginId, registry_name: &str) -> Result<(), FacetError> {
        if let Some(existing) = self.registries.get(registry_name) {
            if existing == plugin_id {
                return Ok(());
            }
            return Err(FacetError::Collision {
                resource_kind: "registry".to_owned(),
                key: registry_name.to_owned(),
                existing_plugin: existing.clone(),
                incoming_plugin: plugin_id.clone(),
            });
        }
        self.registries.insert(registry_name.to_owned(), plugin_id.clone());
        Ok(())
    }
}

impl OfferLookup for ServerStageBuffer {
    fn lookup(&self, contract: &str, member: &str) -> Option<OfferRef> {
        self.offers
            .get(&(contract.to_owned(), member.to_owned()))
            .map(|(offer, _)| offer.clone())
    }
}

struct StageRegistrar<'a> {
    plugin_id: PluginId,
    offers: &'a mut BTreeMap<(String, String), (OfferRef, CapabilityDescriptor)>,
    routes: &'a mut BTreeMap<String, PluginId>,
    registries: &'a mut BTreeMap<String, PluginId>,
    generation: Generation,
    last_error: Option<FacetError>,
}

impl ServerRegistrar for StageRegistrar<'_> {
    fn register_capability(&mut self, capability: CapabilityDescriptor) -> Result<(), ChordError> {
        let key = (capability.contract.clone(), capability.member.clone());
        if let Some((existing, _)) = self.offers.get(&key) {
            if existing.plugin_id == self.plugin_id {
                return Ok(());
            }
            let err = FacetError::Collision {
                resource_kind: "capability".to_owned(),
                key: format!("{}.{}", key.0, key.1),
                existing_plugin: existing.plugin_id.clone(),
                incoming_plugin: self.plugin_id.clone(),
            };
            let chord = err.to_chord_error();
            self.last_error = Some(err);
            return Err(chord);
        }
        let requires_trusted = false;
        let offer_ref = OfferRef {
            generation: self.generation,
            plugin_id: self.plugin_id.clone(),
            contract: capability.contract.clone(),
            member: capability.member.clone(),
            version: capability.version,
            kind: capability.kind,
            requires_trusted,
        };
        self.offers.insert(key, (offer_ref, capability));
        Ok(())
    }

    fn register_route(&mut self, route_path: &str) -> Result<(), ChordError> {
        if let Some(existing) = self.routes.get(route_path) {
            if existing == &self.plugin_id {
                return Ok(());
            }
            let err = FacetError::Collision {
                resource_kind: "route".to_owned(),
                key: route_path.to_owned(),
                existing_plugin: existing.clone(),
                incoming_plugin: self.plugin_id.clone(),
            };
            let chord = err.to_chord_error();
            self.last_error = Some(err);
            return Err(chord);
        }
        self.routes.insert(route_path.to_owned(), self.plugin_id.clone());
        Ok(())
    }

    fn register_registry(&mut self, registry_name: &str) -> Result<(), ChordError> {
        if let Some(existing) = self.registries.get(registry_name) {
            if existing == &self.plugin_id {
                return Ok(());
            }
            let err = FacetError::Collision {
                resource_kind: "registry".to_owned(),
                key: registry_name.to_owned(),
                existing_plugin: existing.clone(),
                incoming_plugin: self.plugin_id.clone(),
            };
            let chord = err.to_chord_error();
            self.last_error = Some(err);
            return Err(chord);
        }
        self.registries.insert(registry_name.to_owned(), self.plugin_id.clone());
        Ok(())
    }
}

struct StageSink<'a> {
    plugin_id: PluginId,
    callables: &'a mut BTreeMap<(String, String), Arc<dyn BuiltInCallable>>,
    offers: &'a mut BTreeMap<(String, String), (OfferRef, CapabilityDescriptor)>,
    compatibility: &'a mut BTreeMap<String, CompatibilityHistory>,
    kinds: &'a mut BTreeMap<String, (PluginId, KindRegistration)>,
}

impl ServerRegistrationSink for StageSink<'_> {
    fn register_callable(&mut self, callable: Arc<dyn BuiltInCallable>) -> Result<(), FacetError> {
        let key = (callable.contract().to_owned(), callable.member().to_owned());
        if self.callables.contains_key(&key) {
            let existing_plugin = self
                .offers
                .get(&key)
                .map_or_else(|| self.plugin_id.clone(), |(offer, _)| offer.plugin_id.clone());
            return Err(FacetError::Collision {
                resource_kind: "callable".to_owned(),
                key: format!("{}.{}", key.0, key.1),
                existing_plugin,
                incoming_plugin: self.plugin_id.clone(),
            });
        }
        if let Some((offer, _)) = self.offers.get_mut(&key) {
            offer.requires_trusted = callable.requires_trusted();
        }
        self.callables.insert(key, callable);
        Ok(())
    }

    fn register_compatibility(&mut self, history: CompatibilityHistory) -> Result<(), FacetError> {
        if self.compatibility.contains_key(&history.contract) {
            return Err(FacetError::Collision {
                resource_kind: "compatibility".to_owned(),
                key: history.contract,
                existing_plugin: self.plugin_id.clone(),
                incoming_plugin: self.plugin_id.clone(),
            });
        }
        self.compatibility.insert(history.contract.clone(), history);
        Ok(())
    }

    fn register_kind(&mut self, kind: KindRegistration) -> Result<(), FacetError> {
        if let Some((existing, _)) = self.kinds.get(&kind.kind_name) {
            return Err(FacetError::Collision {
                resource_kind: "kind".to_owned(),
                key: kind.kind_name,
                existing_plugin: existing.clone(),
                incoming_plugin: self.plugin_id.clone(),
            });
        }
        self.kinds
            .insert(kind.kind_name.clone(), (self.plugin_id.clone(), kind));
        Ok(())
    }
}

pub struct ServerRuntimeHost {
    next_generation: u64,
    active_generation: Option<Generation>,
    disposed_generations: BTreeSet<u64>,
    offers: BTreeMap<(String, String), (OfferRef, CapabilityDescriptor)>,
    callables: BTreeMap<(String, String), Arc<dyn BuiltInCallable>>,
    routes: BTreeMap<String, PluginId>,
    registries: BTreeMap<String, PluginId>,
    kinds: BTreeMap<String, (PluginId, KindRegistration)>,
    compatibility: BTreeMap<String, CompatibilityHistory>,
    active_facets: Vec<Arc<dyn BuiltInServerRuntimeFacet>>,
}

impl Default for ServerRuntimeHost {
    fn default() -> Self {
        Self::new()
    }
}

impl ServerRuntimeHost {
    pub fn new() -> Self {
        Self {
            next_generation: 1,
            active_generation: None,
            disposed_generations: BTreeSet::new(),
            offers: BTreeMap::new(),
            callables: BTreeMap::new(),
            routes: BTreeMap::new(),
            registries: BTreeMap::new(),
            kinds: BTreeMap::new(),
            compatibility: BTreeMap::new(),
            active_facets: Vec::new(),
        }
    }

    pub fn active_generation(&self) -> Option<Generation> {
        self.active_generation
    }

    pub fn activate(
        &mut self,
        facets: Vec<Arc<dyn BuiltInServerRuntimeFacet>>,
        tx: &mut dyn ChordTxHandle,
    ) -> Result<Generation, FacetError> {
        let generation = Generation(self.next_generation);
        self.next_generation = self.next_generation.saturating_add(1);

        let mut by_id: BTreeMap<PluginId, Arc<dyn BuiltInServerRuntimeFacet>> = BTreeMap::new();
        let mut nodes = Vec::with_capacity(facets.len());
        for facet in facets {
            let manifest = facet.manifest();
            let id = manifest.name.clone();
            if let Some(existing) = by_id.insert(id.clone(), Arc::clone(&facet)) {
                return Err(FacetError::Collision {
                    resource_kind: "plugin".to_owned(),
                    key: id.as_str().to_owned(),
                    existing_plugin: existing.manifest().name,
                    incoming_plugin: id,
                });
            }
            nodes.push(PluginNode {
                manifest,
                optional_requires: facet.optional_requires(),
                can_preregister: facet.can_preregister(),
                offers: Offers::default(),
                compatibility: facet.compatibility(),
                contract_requirements: facet.contract_requirements(),
            });
        }

        let plan = plan_activation(&nodes)?;
        if plan.ordered_plugins.is_empty() {
            self.replace_active_state(generation, ServerStageBuffer::new(generation), Vec::new());
            return Ok(generation);
        }

        let mut stage = ServerStageBuffer::new(generation);
        for facet in by_id.values() {
            for hist in facet.compatibility() {
                stage.compatibility.insert(hist.contract.clone(), hist);
            }
        }

        let mut registered: Vec<Arc<dyn BuiltInServerRuntimeFacet>> = Vec::new();
        let empty_opt = BTreeMap::new();

        for stage_step in &plan.stages {
            let group: Vec<PluginId> = match stage_step {
                ActivationStage::Single(id) => vec![id.clone()],
                ActivationStage::CyclicGroup(ids) => ids.clone(),
            };

            // Phase 1: preregister every facet in this stage before any starts.
            for id in &group {
                let Some(facet) = by_id.get(id) else {
                    continue;
                };
                if let Err(err) = register_one_server_facet(&mut stage, id, facet.as_ref(), tx) {
                    rollback_server_facets(&registered, generation);
                    return Err(err);
                }
                registered.push(Arc::clone(facet));
            }

            // Phase 2: validate schema compatibility of offers against recorded histories, then start.
            if let Err(err) = validate_stage_compatibility(&stage, &by_id) {
                rollback_server_facets(&registered, generation);
                return Err(err);
            }

            for id in &group {
                let Some(facet) = by_id.get(id) else {
                    continue;
                };
                let opt_peers = plan.resolved_optional_peers.get(id).unwrap_or(&empty_opt);
                let mut start_ctx = StartCtx::new(generation, id.clone(), opt_peers, &stage);
                if let Err(err) = facet.start(&mut start_ctx) {
                    rollback_server_facets(&registered, generation);
                    return Err(err);
                }
            }
        }

        self.replace_active_state(generation, stage, registered);
        Ok(generation)
    }

    pub fn resolve(&self, contract: &str, member: &str) -> Result<OfferRef, FacetError> {
        self.offers
            .get(&(contract.to_owned(), member.to_owned()))
            .map(|(offer, _)| offer.clone())
            .ok_or_else(|| FacetError::OfferNotFound {
                contract: contract.to_owned(),
                member: member.to_owned(),
            })
    }

    pub fn invoke(
        &self,
        offer: &OfferRef,
        ctx: &CallContext,
        tx: &mut dyn ChordTxHandle,
        args: Value,
    ) -> Result<Value, FacetError> {
        ctx.check_cancelled()?;
        let active = self.active_generation.ok_or(FacetError::StaleGeneration {
            expected: Generation(0),
            got: offer.generation,
        })?;
        if offer.generation != active || self.disposed_generations.contains(&offer.generation.0) {
            return Err(FacetError::StaleGeneration {
                expected: active,
                got: offer.generation,
            });
        }
        if ctx.generation != active {
            return Err(FacetError::StaleGeneration {
                expected: active,
                got: ctx.generation,
            });
        }
        if let Some(permit) = &ctx.permit {
            ctx.caller.verify_against_permit(permit, active)?;
        }
        if offer.requires_trusted
            && !matches!(ctx.caller, CallerIdentity::Trusted { generation, .. } if generation == active)
        {
            return Err(FacetError::ForgedCaller {
                reason: format!("offer {}.{} requires trusted caller", offer.contract, offer.member),
            });
        }
        let callable = self
            .callables
            .get(&(offer.contract.clone(), offer.member.clone()))
            .ok_or_else(|| FacetError::OfferNotFound {
                contract: offer.contract.clone(),
                member: offer.member.clone(),
            })?;
        let out = callable.call(ctx, tx, args)?;
        ctx.check_cancelled()?;
        Ok(out)
    }

    pub fn dispose(&mut self) -> Option<Generation> {
        let active = self.active_generation.take()?;
        self.disposed_generations.insert(active.0);
        for facet in self.active_facets.drain(..).rev() {
            let ctx = DisposeCtx {
                generation: active,
                plugin_id: facet.manifest().name,
                reason: DisposeReason::Shutdown,
            };
            let _ = facet.dispose(&ctx);
        }
        self.offers.clear();
        self.callables.clear();
        self.routes.clear();
        self.registries.clear();
        self.kinds.clear();
        self.compatibility.clear();
        Some(active)
    }

    pub fn list_offers(&self) -> Vec<OfferRef> {
        self.offers.values().map(|(offer, _)| offer.clone()).collect()
    }

    pub fn routes(&self) -> &BTreeMap<String, PluginId> {
        &self.routes
    }

    pub fn registries(&self) -> &BTreeMap<String, PluginId> {
        &self.registries
    }

    pub fn kinds(&self) -> &BTreeMap<String, (PluginId, KindRegistration)> {
        &self.kinds
    }

    fn replace_active_state(
        &mut self,
        generation: Generation,
        stage: ServerStageBuffer,
        new_facets: Vec<Arc<dyn BuiltInServerRuntimeFacet>>,
    ) {
        if let Some(prev) = self.active_generation.replace(generation) {
            self.disposed_generations.insert(prev.0);
            for facet in self.active_facets.drain(..).rev() {
                let ctx = DisposeCtx {
                    generation: prev,
                    plugin_id: facet.manifest().name,
                    reason: DisposeReason::GenerationReplaced,
                };
                let _ = facet.dispose(&ctx);
            }
        }
        self.offers = stage.offers;
        self.callables = stage.callables;
        self.routes = stage.routes;
        self.registries = stage.registries;
        self.kinds = stage.kinds;
        self.compatibility = stage.compatibility;
        self.active_facets = new_facets;
    }
}

fn register_one_server_facet(
    stage: &mut ServerStageBuffer,
    plugin_id: &PluginId,
    facet: &dyn BuiltInServerRuntimeFacet,
    tx: &mut dyn ChordTxHandle,
) -> Result<(), FacetError> {
    let generation = stage.generation;
    let mut offers_snapshot = stage.offers.clone();
    let mut routes_snapshot = stage.routes.clone();
    let mut registries_snapshot = stage.registries.clone();
    let mut reg = StageRegistrar {
        plugin_id: plugin_id.clone(),
        offers: &mut offers_snapshot,
        routes: &mut routes_snapshot,
        registries: &mut registries_snapshot,
        generation,
        last_error: None,
    };
    let mut sink_offers = BTreeMap::new();
    let mut sink = StageSink {
        plugin_id: plugin_id.clone(),
        callables: &mut stage.callables,
        offers: &mut sink_offers,
        compatibility: &mut stage.compatibility,
        kinds: &mut stage.kinds,
    };
    let mut ctx = RegisterServerCtx::new(generation, plugin_id.clone(), tx, &mut reg, &mut sink);
    let returned_offers = match facet.register(&mut ctx) {
        Ok(o) => o,
        Err(err) => {
            if let Some(specific) = reg.last_error.take() {
                return Err(specific);
            }
            return Err(err);
        }
    };
    stage.offers = offers_snapshot;
    stage.routes = routes_snapshot;
    stage.registries = registries_snapshot;
    for (key, (offer, _)) in stage.offers.iter_mut() {
        if let Some(callable) = stage.callables.get(key) {
            offer.requires_trusted = callable.requires_trusted();
        }
    }
    stage.stage_offers(plugin_id, &returned_offers)?;
    Ok(())
}

fn validate_stage_compatibility(
    stage: &ServerStageBuffer,
    by_id: &BTreeMap<PluginId, Arc<dyn BuiltInServerRuntimeFacet>>,
) -> Result<(), FacetError> {
    for facet in by_id.values() {
        for req in facet.contract_requirements() {
            if let Some(hist) = stage.compatibility.get(&req.contract) {
                check_schema_compatibility(hist, req.required_version)?;
            } else if !req.optional {
                return Err(FacetError::OfferNotFound {
                    contract: req.contract,
                    member: "*".to_owned(),
                });
            }
        }
    }
    Ok(())
}

fn rollback_server_facets(registered: &[Arc<dyn BuiltInServerRuntimeFacet>], generation: Generation) {
    for facet in registered.iter().rev() {
        let ctx = DisposeCtx {
            generation,
            plugin_id: facet.manifest().name,
            reason: DisposeReason::Rollback,
        };
        let _ = facet.dispose(&ctx);
    }
}

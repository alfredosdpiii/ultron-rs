use crate::runtime::dispatch::{BuiltInWorkerCallable, OfferRef};
use crate::runtime::lifecycle::{
    BuiltInWorkerRuntimeFacet, DisposeCtx, DisposeReason, OfferLookup, RegisterWorkerCtx, StartCtx,
    WorkerRegistrationSink,
};
use roam_core::PluginId;
use roam_core::plugin::{
    ActivationStage, CallContext, CallerIdentity, FacetError, PluginNode, check_schema_compatibility, plan_activation,
};
use roam_core::ports::plugins::{CapabilityDescriptor, CompatibilityHistory, Generation, Offers, WorkerRegistrar};
use roam_core::wire::codec_error::ChordError;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

struct WorkerStageBuffer {
    generation: Generation,
    offers: BTreeMap<(String, String), (OfferRef, CapabilityDescriptor)>,
    callables: BTreeMap<(String, String), Arc<dyn BuiltInWorkerCallable>>,
    registries: BTreeMap<String, PluginId>,
    compatibility: BTreeMap<String, CompatibilityHistory>,
}

impl WorkerStageBuffer {
    fn new(generation: Generation) -> Self {
        Self {
            generation,
            offers: BTreeMap::new(),
            callables: BTreeMap::new(),
            registries: BTreeMap::new(),
            compatibility: BTreeMap::new(),
        }
    }

    fn stage_offers(&mut self, plugin_id: &PluginId, offers: &Offers) -> Result<(), FacetError> {
        if !offers.routes.is_empty() {
            return Err(FacetError::WorkerIsolationViolation {
                plugin: plugin_id.clone(),
                action: format!(
                    "worker facet returned {} HTTP route(s); workers cannot own routes",
                    offers.routes.len()
                ),
            });
        }
        for cap in &offers.contracts {
            let key = (cap.contract.clone(), cap.member.clone());
            if let Some((existing, _)) = self.offers.get(&key) {
                if &existing.plugin_id == plugin_id {
                    continue;
                }
                return Err(FacetError::Collision {
                    resource_kind: "capability".to_owned(),
                    key: format!("{}.{}", key.0, key.1),
                    existing_plugin: existing.plugin_id.clone(),
                    incoming_plugin: plugin_id.clone(),
                });
            }
            let requires_trusted = false;
            let offer_ref = OfferRef {
                generation: self.generation,
                plugin_id: plugin_id.clone(),
                contract: cap.contract.clone(),
                member: cap.member.clone(),
                version: cap.version,
                kind: cap.kind,
                requires_trusted,
            };
            self.offers.insert(key, (offer_ref, cap.clone()));
        }
        for reg in &offers.registries {
            if let Some(existing) = self.registries.get(reg) {
                if existing == plugin_id {
                    continue;
                }
                return Err(FacetError::Collision {
                    resource_kind: "registry".to_owned(),
                    key: reg.clone(),
                    existing_plugin: existing.clone(),
                    incoming_plugin: plugin_id.clone(),
                });
            }
            self.registries.insert(reg.clone(), plugin_id.clone());
        }
        Ok(())
    }
}

impl OfferLookup for WorkerStageBuffer {
    fn lookup(&self, contract: &str, member: &str) -> Option<OfferRef> {
        self.offers
            .get(&(contract.to_owned(), member.to_owned()))
            .map(|(offer, _)| offer.clone())
    }
}

struct WorkerStageRegistrar<'a> {
    plugin_id: PluginId,
    generation: Generation,
    offers: &'a mut BTreeMap<(String, String), (OfferRef, CapabilityDescriptor)>,
    registries: &'a mut BTreeMap<String, PluginId>,
    last_error: Option<FacetError>,
}

impl WorkerRegistrar for WorkerStageRegistrar<'_> {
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

struct WorkerStageSink<'a> {
    plugin_id: PluginId,
    callables: &'a mut BTreeMap<(String, String), Arc<dyn BuiltInWorkerCallable>>,
    compatibility: &'a mut BTreeMap<String, CompatibilityHistory>,
}

impl WorkerRegistrationSink for WorkerStageSink<'_> {
    fn register_worker_callable(&mut self, callable: Arc<dyn BuiltInWorkerCallable>) -> Result<(), FacetError> {
        let key = (callable.contract().to_owned(), callable.member().to_owned());
        if self.callables.contains_key(&key) {
            return Err(FacetError::Collision {
                resource_kind: "worker_callable".to_owned(),
                key: format!("{}.{}", key.0, key.1),
                existing_plugin: self.plugin_id.clone(),
                incoming_plugin: self.plugin_id.clone(),
            });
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
}

pub struct WorkerRuntimeHost {
    next_generation: u64,
    active_generation: Option<Generation>,
    disposed_generations: BTreeSet<u64>,
    offers: BTreeMap<(String, String), (OfferRef, CapabilityDescriptor)>,
    callables: BTreeMap<(String, String), Arc<dyn BuiltInWorkerCallable>>,
    registries: BTreeMap<String, PluginId>,
    compatibility: BTreeMap<String, CompatibilityHistory>,
    active_facets: Vec<Arc<dyn BuiltInWorkerRuntimeFacet>>,
}

impl Default for WorkerRuntimeHost {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkerRuntimeHost {
    pub fn new() -> Self {
        Self {
            next_generation: 1,
            active_generation: None,
            disposed_generations: BTreeSet::new(),
            offers: BTreeMap::new(),
            callables: BTreeMap::new(),
            registries: BTreeMap::new(),
            compatibility: BTreeMap::new(),
            active_facets: Vec::new(),
        }
    }

    pub fn active_generation(&self) -> Option<Generation> {
        self.active_generation
    }

    pub fn activate(&mut self, facets: Vec<Arc<dyn BuiltInWorkerRuntimeFacet>>) -> Result<Generation, FacetError> {
        let generation = Generation(self.next_generation);
        self.next_generation = self.next_generation.saturating_add(1);

        let mut by_id: BTreeMap<PluginId, Arc<dyn BuiltInWorkerRuntimeFacet>> = BTreeMap::new();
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
        let mut stage = WorkerStageBuffer::new(generation);
        for facet in by_id.values() {
            for hist in facet.compatibility() {
                stage.compatibility.insert(hist.contract.clone(), hist);
            }
        }

        let mut registered: Vec<Arc<dyn BuiltInWorkerRuntimeFacet>> = Vec::new();
        let empty_opt = BTreeMap::new();

        for stage_step in &plan.stages {
            let group: Vec<PluginId> = match stage_step {
                ActivationStage::Single(id) => vec![id.clone()],
                ActivationStage::CyclicGroup(ids) => ids.clone(),
            };

            for id in &group {
                let Some(facet) = by_id.get(id) else {
                    continue;
                };
                if let Err(err) = register_one_worker_facet(&mut stage, id, facet.as_ref()) {
                    rollback_worker_facets(&registered, generation);
                    return Err(err);
                }
                registered.push(Arc::clone(facet));
            }

            for facet in by_id.values() {
                for req in facet.contract_requirements() {
                    if let Some(hist) = stage.compatibility.get(&req.contract)
                        && let Err(err) = check_schema_compatibility(hist, req.required_version)
                    {
                        rollback_worker_facets(&registered, generation);
                        return Err(err);
                    }
                }
            }

            for id in &group {
                let Some(facet) = by_id.get(id) else {
                    continue;
                };
                let opt_peers = plan.resolved_optional_peers.get(id).unwrap_or(&empty_opt);
                let mut start_ctx = StartCtx::new(generation, id.clone(), opt_peers, &stage);
                if let Err(err) = facet.start(&mut start_ctx) {
                    rollback_worker_facets(&registered, generation);
                    return Err(err);
                }
            }
        }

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
        self.registries = stage.registries;
        self.compatibility = stage.compatibility;
        self.active_facets = registered;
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

    pub fn invoke(&self, offer: &OfferRef, ctx: &CallContext, args: Value) -> Result<Value, FacetError> {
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
                reason: format!(
                    "worker offer {}.{} requires trusted caller",
                    offer.contract, offer.member
                ),
            });
        }
        let callable = self
            .callables
            .get(&(offer.contract.clone(), offer.member.clone()))
            .ok_or_else(|| FacetError::OfferNotFound {
                contract: offer.contract.clone(),
                member: offer.member.clone(),
            })?;
        let out = callable.call(ctx, args)?;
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
        self.registries.clear();
        self.compatibility.clear();
        Some(active)
    }

    pub fn list_offers(&self) -> Vec<OfferRef> {
        self.offers.values().map(|(offer, _)| offer.clone()).collect()
    }
}

fn register_one_worker_facet(
    stage: &mut WorkerStageBuffer,
    plugin_id: &PluginId,
    facet: &dyn BuiltInWorkerRuntimeFacet,
) -> Result<(), FacetError> {
    let generation = stage.generation;
    let mut offers_snapshot = stage.offers.clone();
    let mut registries_snapshot = stage.registries.clone();
    let mut reg = WorkerStageRegistrar {
        plugin_id: plugin_id.clone(),
        generation,
        offers: &mut offers_snapshot,
        registries: &mut registries_snapshot,
        last_error: None,
    };
    let mut sink = WorkerStageSink {
        plugin_id: plugin_id.clone(),
        callables: &mut stage.callables,
        compatibility: &mut stage.compatibility,
    };
    let mut ctx = RegisterWorkerCtx::new(generation, plugin_id.clone(), &mut reg, &mut sink);
    let returned = match facet.register(&mut ctx) {
        Ok(o) => o,
        Err(err) => {
            if let Some(specific) = reg.last_error.take() {
                return Err(specific);
            }
            return Err(err);
        }
    };
    stage.offers = offers_snapshot;
    stage.registries = registries_snapshot;
    for (key, (offer, _)) in stage.offers.iter_mut() {
        if let Some(callable) = stage.callables.get(key) {
            offer.requires_trusted = callable.requires_trusted();
        }
    }
    stage.stage_offers(plugin_id, &returned)?;
    Ok(())
}

fn rollback_worker_facets(registered: &[Arc<dyn BuiltInWorkerRuntimeFacet>], generation: Generation) {
    for facet in registered.iter().rev() {
        let ctx = DisposeCtx {
            generation,
            plugin_id: facet.manifest().name,
            reason: DisposeReason::Rollback,
        };
        let _ = facet.dispose(&ctx);
    }
}

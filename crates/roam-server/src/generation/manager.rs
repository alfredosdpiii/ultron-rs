use crate::generation::sqlite_tx::SqliteFacetStore;
use crate::offers::{OfferHandle, OfferRegistry, OfferSummary, StagedOffers};
use roam_core::PluginId;
use roam_core::plugin::{
    ActivationStage, ApplyDiff, BaseBuildFingerprint, CallContext, CallerIdentity, FacetError, PluginNode,
    PluginSnapshot, plan_activation, plan_apply_diff,
};
use roam_core::ports::plugins::{
    CallId, CapabilityDescriptor, ChordTxHandle, CompatibilityHistory, Generation, Offers, ServerRegistrar,
};
use roam_core::wire::codec_error::ChordError;
use roam_core::world::{KindDefinition, KindLevel};
use roam_data::things::ThingsWorld;
use roam_plugins::runtime::{
    BuiltInCallable, BuiltInServerRuntimeFacet, DisposeCtx, DisposeReason, KindRegistration, RegisterServerCtx,
    ServerRegistrationSink, StartCtx,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

struct StagedRegistrarAdapter<'a> {
    plugin_id: PluginId,
    staged: &'a mut StagedOffers,
    last_error: Option<FacetError>,
}

impl ServerRegistrar for StagedRegistrarAdapter<'_> {
    fn register_capability(&mut self, capability: CapabilityDescriptor) -> Result<(), ChordError> {
        match self.staged.stage_capability(&self.plugin_id, capability) {
            Ok(_) => Ok(()),
            Err(err) => {
                let chord = err.to_chord_error();
                self.last_error = Some(err);
                Err(chord)
            }
        }
    }

    fn register_route(&mut self, route_path: &str) -> Result<(), ChordError> {
        match self.staged.stage_route(&self.plugin_id, route_path) {
            Ok(()) => Ok(()),
            Err(err) => {
                let chord = err.to_chord_error();
                self.last_error = Some(err);
                Err(chord)
            }
        }
    }

    fn register_registry(&mut self, registry_name: &str) -> Result<(), ChordError> {
        match self.staged.stage_registry(&self.plugin_id, registry_name) {
            Ok(()) => Ok(()),
            Err(err) => {
                let chord = err.to_chord_error();
                self.last_error = Some(err);
                Err(chord)
            }
        }
    }
}

struct StagedSinkAdapter<'a> {
    callables: &'a mut Vec<Arc<dyn BuiltInCallable>>,
    compatibilities: &'a mut Vec<CompatibilityHistory>,
    kinds: &'a mut Vec<KindRegistration>,
}

impl ServerRegistrationSink for StagedSinkAdapter<'_> {
    fn register_callable(&mut self, callable: Arc<dyn BuiltInCallable>) -> Result<(), FacetError> {
        self.callables.push(callable);
        Ok(())
    }

    fn register_compatibility(&mut self, history: CompatibilityHistory) -> Result<(), FacetError> {
        self.compatibilities.push(history);
        Ok(())
    }

    fn register_kind(&mut self, kind: KindRegistration) -> Result<(), FacetError> {
        self.kinds.push(kind);
        Ok(())
    }
}

/// Manages active built-in plugin generations, atomic SQLite + offer commit/rollback,
/// synchronous in-process callable dispatch, and `ApplyDiff::RestartRequired` planning.
pub struct GenerationManager {
    store: Arc<SqliteFacetStore>,
    things_world: Option<Arc<ThingsWorld>>,
    registry: RwLock<OfferRegistry>,
    active_facets: RwLock<Vec<Arc<dyn BuiltInServerRuntimeFacet>>>,
    committed_world_kinds: RwLock<Vec<String>>,
    next_generation: AtomicU64,
    next_call_id: AtomicU64,
    current_build: RwLock<BaseBuildFingerprint>,
    current_plugins: RwLock<Vec<PluginSnapshot>>,
}

impl GenerationManager {
    pub fn new(store: Arc<SqliteFacetStore>, initial_build: BaseBuildFingerprint) -> Self {
        Self {
            store,
            things_world: None,
            registry: RwLock::new(OfferRegistry::new()),
            active_facets: RwLock::new(Vec::new()),
            committed_world_kinds: RwLock::new(Vec::new()),
            next_generation: AtomicU64::new(1),
            next_call_id: AtomicU64::new(1),
            current_build: RwLock::new(initial_build),
            current_plugins: RwLock::new(Vec::new()),
        }
    }

    pub fn with_things_world(mut self, world: Arc<ThingsWorld>) -> Self {
        self.things_world = Some(world);
        self
    }

    pub fn store(&self) -> &Arc<SqliteFacetStore> {
        &self.store
    }

    pub fn things_world(&self) -> Option<&Arc<ThingsWorld>> {
        self.things_world.as_ref()
    }

    pub fn current_build(&self) -> BaseBuildFingerprint {
        self.current_build
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_plugin_snapshots(&self, snapshots: Vec<PluginSnapshot>) {
        let mut guard = self.current_plugins.write().unwrap_or_else(PoisonError::into_inner);
        *guard = snapshots;
    }

    pub fn active_generation(&self) -> Option<Generation> {
        self.registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .active_generation()
    }

    pub fn is_generation_disposed(&self, generation: Generation) -> bool {
        self.registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_disposed(generation)
    }

    pub fn activate_generation(
        &self,
        facets: Vec<Arc<dyn BuiltInServerRuntimeFacet>>,
    ) -> Result<Generation, FacetError> {
        let generation = Generation(self.next_generation.fetch_add(1, Ordering::AcqRel));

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
        let initial_staged = {
            let reg = self.registry.read().unwrap_or_else(PoisonError::into_inner);
            reg.begin_staging(generation)
        };

        let tx_outcome = self.store.with_immediate_tx(|tx| {
            let mut staged = initial_staged;
            for (id, facet) in &by_id {
                for history in facet.compatibility() {
                    staged.stage_compatibility(id, history)?;
                }
            }

            let mut registered: Vec<Arc<dyn BuiltInServerRuntimeFacet>> = Vec::new();
            let mut staged_world_kinds: Vec<String> = Vec::new();
            let empty_opt = BTreeMap::new();

            for stage_step in &plan.stages {
                let group: Vec<PluginId> = match stage_step {
                    ActivationStage::Single(id) => vec![id.clone()],
                    ActivationStage::CyclicGroup(ids) => ids.clone(),
                };

                // Phase 1: preregister all facets in the stage atomically before any starts.
                for id in &group {
                    let Some(facet) = by_id.get(id) else {
                        continue;
                    };
                    if let Err(err) = register_one_into_staged(
                        &mut staged,
                        id,
                        facet.as_ref(),
                        tx,
                        self.things_world.as_deref(),
                        &mut staged_world_kinds,
                    ) {
                        rollback_staged_facets(
                            &registered,
                            generation,
                            self.things_world.as_deref(),
                            &staged_world_kinds,
                        );
                        return Err(err);
                    }
                    registered.push(Arc::clone(facet));
                }

                // Validate declared contract requirements against staged compatibility histories.
                for facet in by_id.values() {
                    for req in facet.contract_requirements() {
                        if staged.has_compatibility(&req.contract) {
                            if let Err(err) = staged.check_compatibility(&req.contract, req.required_version) {
                                rollback_staged_facets(
                                    &registered,
                                    generation,
                                    self.things_world.as_deref(),
                                    &staged_world_kinds,
                                );
                                return Err(err);
                            }
                        } else if !req.optional {
                            rollback_staged_facets(
                                &registered,
                                generation,
                                self.things_world.as_deref(),
                                &staged_world_kinds,
                            );
                            return Err(FacetError::OfferNotFound {
                                contract: req.contract,
                                member: "*".to_owned(),
                            });
                        }
                    }
                }

                // Phase 2: start every facet in the stage now that cyclic peers are preregistered.
                for id in &group {
                    let Some(facet) = by_id.get(id) else {
                        continue;
                    };
                    let opt_peers = plan.resolved_optional_peers.get(id).unwrap_or(&empty_opt);
                    let mut start_ctx = StartCtx::new(generation, id.clone(), opt_peers, &staged);
                    if let Err(err) = facet.start(&mut start_ctx) {
                        rollback_staged_facets(
                            &registered,
                            generation,
                            self.things_world.as_deref(),
                            &staged_world_kinds,
                        );
                        return Err(err);
                    }
                }
            }

            Ok((staged, registered, staged_world_kinds))
        });

        let (staged, registered, new_world_kinds) = tx_outcome?;

        let prev_generation = {
            let mut reg = self.registry.write().unwrap_or_else(PoisonError::into_inner);
            reg.commit_staged(staged)?
        };

        if let Some(prev_gen) = prev_generation {
            let old_facets: Vec<Arc<dyn BuiltInServerRuntimeFacet>> = {
                let mut guard = self.active_facets.write().unwrap_or_else(PoisonError::into_inner);
                std::mem::replace(&mut *guard, registered)
            };
            for facet in old_facets.into_iter().rev() {
                let ctx = DisposeCtx {
                    generation: prev_gen,
                    plugin_id: facet.manifest().name,
                    reason: DisposeReason::GenerationReplaced,
                };
                let _ = facet.dispose(&ctx);
            }
            let old_kinds: Vec<String> = {
                let mut guard = self
                    .committed_world_kinds
                    .write()
                    .unwrap_or_else(PoisonError::into_inner);
                std::mem::replace(&mut *guard, new_world_kinds.clone())
            };
            if let Some(world) = &self.things_world {
                for old_kind in old_kinds {
                    if !new_world_kinds.contains(&old_kind) {
                        let _ = world.unregister_kind(&old_kind);
                    }
                }
            }
        } else {
            *self.active_facets.write().unwrap_or_else(PoisonError::into_inner) = registered;
            *self
                .committed_world_kinds
                .write()
                .unwrap_or_else(PoisonError::into_inner) = new_world_kinds;
        }

        Ok(generation)
    }

    pub fn resolve(&self, contract: &str, member: &str) -> Result<OfferHandle, FacetError> {
        self.registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .resolve(contract, member)
    }

    pub fn resolve_with_schema(
        &self,
        contract: &str,
        member: &str,
        requested_version: u32,
    ) -> Result<OfferHandle, FacetError> {
        self.registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .resolve_with_schema(contract, member, requested_version)
    }

    pub fn invoke(&self, handle: &OfferHandle, ctx: &CallContext, args: Value) -> Result<Value, FacetError> {
        let callable = {
            let reg = self.registry.read().unwrap_or_else(PoisonError::into_inner);
            reg.authorize_and_get_callable(handle, ctx)?
        };
        self.store.with_immediate_tx(|tx| {
            ctx.check_cancelled()?;
            let result = callable.call(ctx, tx, args)?;
            ctx.check_cancelled()?;
            Ok(result)
        })
    }

    pub fn invoke_by_name(
        &self,
        contract: &str,
        member: &str,
        ctx: &CallContext,
        args: Value,
    ) -> Result<Value, FacetError> {
        let handle = self.resolve(contract, member)?;
        self.invoke(&handle, ctx, args)
    }

    pub fn dispose_active(&self) -> Option<Generation> {
        let active = self.active_generation()?;
        let facets: Vec<Arc<dyn BuiltInServerRuntimeFacet>> = {
            let mut guard = self.active_facets.write().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for facet in facets.into_iter().rev() {
            let ctx = DisposeCtx {
                generation: active,
                plugin_id: facet.manifest().name,
                reason: DisposeReason::Shutdown,
            };
            let _ = facet.dispose(&ctx);
        }
        let kinds = {
            let mut guard = self
                .committed_world_kinds
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        if let Some(world) = &self.things_world {
            for kind in kinds {
                let _ = world.unregister_kind(&kind);
            }
        }
        self.registry
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .dispose_generation(active);
        Some(active)
    }

    pub fn list_offers(&self) -> Vec<OfferSummary> {
        self.registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .list_offers()
    }

    pub fn list_routes(&self) -> Vec<(String, PluginId)> {
        self.registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .list_routes()
    }

    pub fn list_registries(&self) -> Vec<(String, PluginId)> {
        self.registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .list_registries()
    }

    pub fn list_kinds(&self) -> Vec<(String, PluginId)> {
        self.registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .list_kinds()
    }

    pub fn plan_apply(&self, next_build: &BaseBuildFingerprint, next_plugins: &[PluginSnapshot]) -> ApplyDiff {
        let cur_build = self.current_build.read().unwrap_or_else(PoisonError::into_inner);
        let cur_plugins = self.current_plugins.read().unwrap_or_else(PoisonError::into_inner);
        plan_apply_diff(&cur_build, next_build, &cur_plugins, next_plugins)
    }

    pub fn offers_list_payload(&self) -> Value {
        let reg = self.registry.read().unwrap_or_else(PoisonError::into_inner);
        json!({
            "generation": reg.active_generation().map(|g| g.0),
            "offers": reg.list_offers(),
            "routes": reg.list_routes().into_iter().map(|(r, p)| json!({ "route": r, "plugin": p.as_str() })).collect::<Vec<_>>(),
            "registries": reg.list_registries().into_iter().map(|(r, p)| json!({ "registry": r, "plugin": p.as_str() })).collect::<Vec<_>>(),
            "kinds": reg.list_kinds().into_iter().map(|(k, p)| json!({ "kind": k, "plugin": p.as_str() })).collect::<Vec<_>>(),
        })
    }

    pub fn handle_local_offer_call(&self, args: Option<&Value>) -> Result<Value, FacetError> {
        let Some(obj) = args.and_then(Value::as_object) else {
            return Err(FacetError::ManifestInvalid {
                plugin: None,
                reason: "offers.call requires a JSON object payload".to_owned(),
            });
        };
        let contract = obj
            .get("contract")
            .and_then(Value::as_str)
            .ok_or_else(|| FacetError::ManifestInvalid {
                plugin: None,
                reason: "offers.call requires string `contract`".to_owned(),
            })?;
        let member = obj
            .get("member")
            .and_then(Value::as_str)
            .ok_or_else(|| FacetError::ManifestInvalid {
                plugin: None,
                reason: "offers.call requires string `member`".to_owned(),
            })?;
        let call_args = obj.get("args").cloned().unwrap_or(Value::Null);
        let handle = self.resolve(contract, member)?;
        let active_gen = handle.generation;
        let requested_gen = obj
            .get("generation")
            .and_then(Value::as_u64)
            .map_or(active_gen, Generation);
        let call_id = CallId(self.next_call_id.fetch_add(1, Ordering::AcqRel));

        let ctx = match obj.get("caller") {
            Some(caller_val) => {
                let caller: CallerIdentity =
                    serde_json::from_value(caller_val.clone()).map_err(|err| FacetError::ForgedCaller {
                        reason: format!("invalid caller identity payload: {err}"),
                    })?;
                let mut base = CallContext {
                    call_id,
                    generation: requested_gen,
                    caller,
                    permit: None,
                    cancel: roam_core::plugin::CancelToken::new(),
                    granted_ticks: Vec::new(),
                };
                if let Some(permit_val) = obj.get("permit") {
                    let permit =
                        serde_json::from_value(permit_val.clone()).map_err(|err| FacetError::ForgedCaller {
                            reason: format!("invalid permit payload: {err}"),
                        })?;
                    base = base.with_permit(Some(permit));
                }
                base
            }
            None => {
                let local_plugin = PluginId::try_from("pi.control").unwrap_or_else(|_| handle.plugin_id.clone());
                let mut base = CallContext::trusted(call_id, local_plugin, requested_gen);
                base.generation = requested_gen;
                base
            }
        };

        let result = self.invoke(&handle, &ctx, call_args)?;
        Ok(json!({
            "generation": handle.generation.0,
            "contract": handle.contract,
            "member": handle.member,
            "result": result,
        }))
    }

    pub fn handle_local_apply_plan(&self, args: Option<&Value>) -> Result<Value, FacetError> {
        let Some(obj) = args.and_then(Value::as_object) else {
            return Err(FacetError::ManifestInvalid {
                plugin: None,
                reason: "apply.plan requires a JSON object payload".to_owned(),
            });
        };
        let next_build: BaseBuildFingerprint = match obj.get("next_build") {
            Some(val) => serde_json::from_value(val.clone()).map_err(|err| FacetError::ManifestInvalid {
                plugin: None,
                reason: format!("invalid next_build: {err}"),
            })?,
            None => self.current_build(),
        };
        let next_plugins: Vec<PluginSnapshot> = match obj.get("next_plugins") {
            Some(val) => serde_json::from_value(val.clone()).map_err(|err| FacetError::ManifestInvalid {
                plugin: None,
                reason: format!("invalid next_plugins: {err}"),
            })?,
            None => self
                .current_plugins
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        };
        let diff = self.plan_apply(&next_build, &next_plugins);
        Ok(json!({
            "restart_needed": diff.restart_needed(),
            "diff": diff,
        }))
    }
}

fn register_one_into_staged(
    staged: &mut StagedOffers,
    plugin_id: &PluginId,
    facet: &dyn BuiltInServerRuntimeFacet,
    tx: &mut dyn ChordTxHandle,
    things_world: Option<&ThingsWorld>,
    staged_world_kinds: &mut Vec<String>,
) -> Result<(), FacetError> {
    let generation = staged.generation();
    let mut callables = Vec::new();
    let mut compatibilities = Vec::new();
    let mut kinds = Vec::new();

    let returned = {
        let mut reg = StagedRegistrarAdapter {
            plugin_id: plugin_id.clone(),
            staged,
            last_error: None,
        };
        let mut sink = StagedSinkAdapter {
            callables: &mut callables,
            compatibilities: &mut compatibilities,
            kinds: &mut kinds,
        };
        let mut ctx = RegisterServerCtx::new(generation, plugin_id.clone(), tx, &mut reg, &mut sink);
        match facet.register(&mut ctx) {
            Ok(offers) => offers,
            Err(err) => {
                if let Some(specific) = reg.last_error.take() {
                    return Err(specific);
                }
                return Err(err);
            }
        }
    };

    for history in compatibilities {
        staged.stage_compatibility(plugin_id, history)?;
    }
    for kind in kinds {
        let kind_name = kind.kind_name.clone();
        staged.stage_kind(plugin_id, kind)?;
        if let Some(world) = things_world {
            let def = KindDefinition::build(&kind_name, 1, KindLevel::Thing, &[]).map_err(|err| {
                FacetError::RegistrationFailed {
                    plugin: plugin_id.clone(),
                    reason: format!("invalid kind definition {kind_name:?}: {err}"),
                }
            })?;
            world.register_kind(def).map_err(|err| FacetError::RegistrationFailed {
                plugin: plugin_id.clone(),
                reason: format!("failed to register kind {kind_name:?} in ThingsWorld: {err}"),
            })?;
            staged_world_kinds.push(kind_name);
        }
    }
    for callable in callables {
        staged.stage_callable(plugin_id, callable)?;
    }
    staged.stage_returned_offers(plugin_id, &returned)?;
    Ok(())
}

fn rollback_staged_facets(
    registered: &[Arc<dyn BuiltInServerRuntimeFacet>],
    generation: Generation,
    things_world: Option<&ThingsWorld>,
    staged_world_kinds: &[String],
) {
    if let Some(world) = things_world {
        for kind in staged_world_kinds.iter().rev() {
            let _ = world.unregister_kind(kind);
        }
    }
    for facet in registered.iter().rev() {
        let ctx = DisposeCtx {
            generation,
            plugin_id: facet.manifest().name,
            reason: DisposeReason::Rollback,
        };
        let _ = facet.dispose(&ctx);
    }
}

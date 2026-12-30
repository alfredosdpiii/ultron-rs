use crate::offers::handle::{OfferHandle, OfferKey, OfferSummary, RegisteredOffer};
use roam_core::PluginId;
use roam_core::plugin::{CallContext, CallerIdentity, FacetError, check_schema_compatibility};
use roam_core::ports::plugins::{CapabilityDescriptor, CompatibilityHistory, Generation, Offers};
use roam_plugins::runtime::{BuiltInCallable, KindRegistration, OfferLookup, OfferRef};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Default)]
struct CommittedSnapshot {
    offers: BTreeMap<OfferKey, RegisteredOffer>,
    routes: BTreeMap<String, PluginId>,
    registries: BTreeMap<String, PluginId>,
    kinds: BTreeMap<String, (PluginId, KindRegistration)>,
    compatibility: BTreeMap<String, CompatibilityHistory>,
}

pub struct StagedOffers {
    generation: Generation,
    offers: BTreeMap<OfferKey, RegisteredOffer>,
    pending_callables: BTreeMap<OfferKey, Arc<dyn BuiltInCallable>>,
    routes: BTreeMap<String, PluginId>,
    registries: BTreeMap<String, PluginId>,
    kinds: BTreeMap<String, (PluginId, KindRegistration)>,
    compatibility: BTreeMap<String, CompatibilityHistory>,
}

impl StagedOffers {
    pub fn new(generation: Generation) -> Self {
        Self {
            generation,
            offers: BTreeMap::new(),
            pending_callables: BTreeMap::new(),
            routes: BTreeMap::new(),
            registries: BTreeMap::new(),
            kinds: BTreeMap::new(),
            compatibility: BTreeMap::new(),
        }
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    pub fn stage_capability(
        &mut self,
        plugin_id: &PluginId,
        descriptor: CapabilityDescriptor,
    ) -> Result<OfferHandle, FacetError> {
        let key = OfferKey::new(descriptor.contract.clone(), descriptor.member.clone());
        if let Some(existing) = self.offers.get(&key) {
            if &existing.handle.plugin_id == plugin_id {
                return Ok(existing.handle.clone());
            }
            return Err(FacetError::Collision {
                resource_kind: "capability".to_owned(),
                key: format!("{}.{}", key.contract, key.member),
                existing_plugin: existing.handle.plugin_id.clone(),
                incoming_plugin: plugin_id.clone(),
            });
        }
        let callable = self.pending_callables.remove(&key);
        let requires_trusted = callable.as_ref().is_some_and(|c| c.requires_trusted());
        let handle = OfferHandle {
            generation: self.generation,
            plugin_id: plugin_id.clone(),
            contract: descriptor.contract.clone(),
            member: descriptor.member.clone(),
            version: descriptor.version,
            kind: descriptor.kind,
            requires_trusted,
        };
        self.offers.insert(
            key,
            RegisteredOffer {
                handle: handle.clone(),
                descriptor,
                callable,
            },
        );
        Ok(handle)
    }

    pub fn stage_callable(
        &mut self,
        plugin_id: &PluginId,
        callable: Arc<dyn BuiltInCallable>,
    ) -> Result<(), FacetError> {
        let key = OfferKey::new(callable.contract(), callable.member());
        if let Some(existing) = self.offers.get_mut(&key) {
            if &existing.handle.plugin_id != plugin_id {
                return Err(FacetError::Collision {
                    resource_kind: "callable".to_owned(),
                    key: format!("{}.{}", key.contract, key.member),
                    existing_plugin: existing.handle.plugin_id.clone(),
                    incoming_plugin: plugin_id.clone(),
                });
            }
            if existing.callable.is_some() {
                return Err(FacetError::Collision {
                    resource_kind: "callable".to_owned(),
                    key: format!("{}.{}", key.contract, key.member),
                    existing_plugin: existing.handle.plugin_id.clone(),
                    incoming_plugin: plugin_id.clone(),
                });
            }
            existing.handle.requires_trusted = callable.requires_trusted();
            existing.callable = Some(callable);
            return Ok(());
        }
        if self.pending_callables.contains_key(&key) {
            return Err(FacetError::Collision {
                resource_kind: "callable".to_owned(),
                key: format!("{}.{}", key.contract, key.member),
                existing_plugin: plugin_id.clone(),
                incoming_plugin: plugin_id.clone(),
            });
        }
        self.pending_callables.insert(key, callable);
        Ok(())
    }

    pub fn stage_route(&mut self, plugin_id: &PluginId, route: &str) -> Result<(), FacetError> {
        insert_unique_resource(&mut self.routes, "route", route, plugin_id)
    }

    pub fn stage_registry(&mut self, plugin_id: &PluginId, registry_name: &str) -> Result<(), FacetError> {
        insert_unique_resource(&mut self.registries, "registry", registry_name, plugin_id)
    }

    pub fn stage_kind(&mut self, plugin_id: &PluginId, kind: KindRegistration) -> Result<(), FacetError> {
        if let Some((existing, _)) = self.kinds.get(&kind.kind_name) {
            if existing == plugin_id {
                return Ok(());
            }
            return Err(FacetError::Collision {
                resource_kind: "kind".to_owned(),
                key: kind.kind_name,
                existing_plugin: existing.clone(),
                incoming_plugin: plugin_id.clone(),
            });
        }
        self.kinds.insert(kind.kind_name.clone(), (plugin_id.clone(), kind));
        Ok(())
    }

    pub fn stage_compatibility(
        &mut self,
        plugin_id: &PluginId,
        history: CompatibilityHistory,
    ) -> Result<(), FacetError> {
        if self.compatibility.contains_key(&history.contract) {
            return Err(FacetError::Collision {
                resource_kind: "compatibility".to_owned(),
                key: history.contract,
                existing_plugin: plugin_id.clone(),
                incoming_plugin: plugin_id.clone(),
            });
        }
        self.compatibility.insert(history.contract.clone(), history);
        Ok(())
    }

    pub fn stage_returned_offers(&mut self, plugin_id: &PluginId, offers: &Offers) -> Result<(), FacetError> {
        for cap in &offers.contracts {
            self.stage_capability(plugin_id, cap.clone())?;
        }
        for route in &offers.routes {
            self.stage_route(plugin_id, route)?;
        }
        for reg in &offers.registries {
            self.stage_registry(plugin_id, reg)?;
        }
        Ok(())
    }

    pub fn check_compatibility(&self, contract: &str, requested_version: u32) -> Result<(), FacetError> {
        if let Some(history) = self.compatibility.get(contract) {
            check_schema_compatibility(history, requested_version)?;
        }
        Ok(())
    }

    pub fn has_compatibility(&self, contract: &str) -> bool {
        self.compatibility.contains_key(contract)
    }

    pub fn staged_kind_names(&self) -> Vec<String> {
        self.kinds.keys().cloned().collect()
    }

    pub fn abort(self) {
        drop(self);
    }
}

impl OfferLookup for StagedOffers {
    fn lookup(&self, contract: &str, member: &str) -> Option<OfferRef> {
        self.offers
            .get(&OfferKey::new(contract, member))
            .map(|reg| reg.handle.to_offer_ref())
    }
}

fn insert_unique_resource(
    map: &mut BTreeMap<String, PluginId>,
    resource_kind: &str,
    key: &str,
    plugin_id: &PluginId,
) -> Result<(), FacetError> {
    if let Some(existing) = map.get(key) {
        if existing == plugin_id {
            return Ok(());
        }
        return Err(FacetError::Collision {
            resource_kind: resource_kind.to_owned(),
            key: key.to_owned(),
            existing_plugin: existing.clone(),
            incoming_plugin: plugin_id.clone(),
        });
    }
    map.insert(key.to_owned(), plugin_id.clone());
    Ok(())
}

#[derive(Default)]
pub struct OfferRegistry {
    active_generation: Option<Generation>,
    committed: CommittedSnapshot,
    disposed_generations: BTreeSet<u64>,
}

impl OfferRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_staging(&self, generation: Generation) -> StagedOffers {
        StagedOffers::new(generation)
    }

    pub fn commit_staged(&mut self, staged: StagedOffers) -> Result<Option<Generation>, FacetError> {
        for reg in staged.offers.values() {
            if let Some(history) = staged.compatibility.get(&reg.handle.contract) {
                check_schema_compatibility(history, reg.handle.version)?;
            }
        }
        let previous = self.active_generation.replace(staged.generation);
        if let Some(prev) = previous {
            self.disposed_generations.insert(prev.0);
        }
        self.committed = CommittedSnapshot {
            offers: staged.offers,
            routes: staged.routes,
            registries: staged.registries,
            kinds: staged.kinds,
            compatibility: staged.compatibility,
        };
        Ok(previous)
    }

    pub fn dispose_generation(&mut self, generation: Generation) -> bool {
        self.disposed_generations.insert(generation.0);
        if self.active_generation == Some(generation) {
            self.active_generation = None;
            self.committed = CommittedSnapshot::default();
            return true;
        }
        false
    }

    pub fn active_generation(&self) -> Option<Generation> {
        self.active_generation
    }

    pub fn is_disposed(&self, generation: Generation) -> bool {
        self.disposed_generations.contains(&generation.0)
    }

    pub fn resolve(&self, contract: &str, member: &str) -> Result<OfferHandle, FacetError> {
        let Some(_active) = self.active_generation else {
            return Err(FacetError::OfferNotFound {
                contract: contract.to_owned(),
                member: member.to_owned(),
            });
        };
        self.committed
            .offers
            .get(&OfferKey::new(contract, member))
            .map(|reg| reg.handle.clone())
            .ok_or_else(|| FacetError::OfferNotFound {
                contract: contract.to_owned(),
                member: member.to_owned(),
            })
    }

    pub fn resolve_with_schema(
        &self,
        contract: &str,
        member: &str,
        requested_version: u32,
    ) -> Result<OfferHandle, FacetError> {
        let handle = self.resolve(contract, member)?;
        if let Some(history) = self.committed.compatibility.get(contract) {
            check_schema_compatibility(history, requested_version)?;
        } else if handle.version != requested_version {
            return Err(FacetError::SchemaIncompatible {
                contract: contract.to_owned(),
                requested: requested_version,
                min_supported: handle.version,
                current: handle.version,
                reason: "exact contract version mismatch".to_owned(),
            });
        }
        Ok(handle)
    }

    pub fn validate_handle(&self, handle: &OfferHandle) -> Result<(), FacetError> {
        let Some(active) = self.active_generation else {
            return Err(FacetError::StaleGeneration {
                expected: Generation(0),
                got: handle.generation,
            });
        };
        if handle.generation != active || self.disposed_generations.contains(&handle.generation.0) {
            return Err(FacetError::StaleGeneration {
                expected: active,
                got: handle.generation,
            });
        }
        if !self.committed.offers.contains_key(&handle.key()) {
            return Err(FacetError::OfferNotFound {
                contract: handle.contract.clone(),
                member: handle.member.clone(),
            });
        }
        Ok(())
    }

    pub fn authorize_and_get_callable(
        &self,
        handle: &OfferHandle,
        ctx: &CallContext,
    ) -> Result<Arc<dyn BuiltInCallable>, FacetError> {
        ctx.check_cancelled()?;
        self.validate_handle(handle)?;
        let active = self.active_generation.unwrap_or(Generation(0));
        if ctx.generation != active {
            return Err(FacetError::StaleGeneration {
                expected: active,
                got: ctx.generation,
            });
        }
        if let Some(permit) = &ctx.permit {
            ctx.caller.verify_against_permit(permit, active)?;
        }
        if handle.requires_trusted {
            match &ctx.caller {
                CallerIdentity::Trusted { generation, .. } if *generation == active => {}
                CallerIdentity::Trusted { generation, .. } => {
                    return Err(FacetError::StaleGeneration {
                        expected: active,
                        got: *generation,
                    });
                }
                CallerIdentity::VerifiedSession { .. } | CallerIdentity::External { .. } => {
                    return Err(FacetError::ForgedCaller {
                        reason: format!(
                            "offer {}.{} requires Trusted caller identity",
                            handle.contract, handle.member
                        ),
                    });
                }
            }
        } else if let CallerIdentity::Trusted { generation, .. } = &ctx.caller
            && *generation != active
        {
            return Err(FacetError::StaleGeneration {
                expected: active,
                got: *generation,
            });
        }

        let reg = self
            .committed
            .offers
            .get(&handle.key())
            .ok_or_else(|| FacetError::OfferNotFound {
                contract: handle.contract.clone(),
                member: handle.member.clone(),
            })?;
        reg.callable.as_ref().cloned().ok_or_else(|| FacetError::OfferNotFound {
            contract: handle.contract.clone(),
            member: handle.member.clone(),
        })
    }

    pub fn list_offers(&self) -> Vec<OfferSummary> {
        self.committed.offers.values().map(RegisteredOffer::summary).collect()
    }

    pub fn list_routes(&self) -> Vec<(String, PluginId)> {
        self.committed
            .routes
            .iter()
            .map(|(route, plugin)| (route.clone(), plugin.clone()))
            .collect()
    }

    pub fn list_registries(&self) -> Vec<(String, PluginId)> {
        self.committed
            .registries
            .iter()
            .map(|(reg, plugin)| (reg.clone(), plugin.clone()))
            .collect()
    }

    pub fn list_kinds(&self) -> Vec<(String, PluginId)> {
        self.committed
            .kinds
            .iter()
            .map(|(kind, (plugin, _))| (kind.clone(), plugin.clone()))
            .collect()
    }

    pub fn offer_count(&self) -> usize {
        self.committed.offers.len()
    }
}

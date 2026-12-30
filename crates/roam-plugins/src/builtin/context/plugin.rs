use crate::BuiltinPluginDescriptor;
use crate::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, FnWorkerCallable, RegisterServerCtx,
    RegisterWorkerCtx,
};
use roam_core::PluginId;
use roam_core::plugin::FacetError;
use roam_core::ports::plugins::{
    CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin,
};
use serde_json::json;
use std::sync::Arc;

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "context",
        id: "pi.context",
        title: "Context",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct ContextServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for ContextServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Context".to_owned(),
            description: "Agent-local earlier-message search and stable-reference history read facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.context".to_owned(),
            version: 1,
            fingerprint: "context-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.context",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.context",
                    "version": env!("CARGO_PKG_VERSION"),
                    "tools": ["context_search_history", "context_read_message"],
                    "sessionScoped": true
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: Vec::new(),
            registries: Vec::new(),
        })
    }
}

struct ContextWorkerFacet {
    id: PluginId,
}

impl BuiltInWorkerRuntimeFacet for ContextWorkerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Context".to_owned(),
            description: "Built-in context worker history retrieval facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.context.worker".to_owned(),
            version: 1,
            fingerprint: "context-worker-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "ping".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnWorkerCallable::new(
            "pi.context.worker",
            "ping",
            false,
            |_call_ctx, _args| {
                Ok(json!({
                    "ok": true,
                    "worker": "pi.context",
                    "tools": ["context_search_history", "context_read_message"]
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: Vec::new(),
            registries: Vec::new(),
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = descriptor().plugin_id().ok()?;
    Some(Box::new(ContextServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    let id = descriptor().plugin_id().ok()?;
    Some(Box::new(ContextWorkerFacet { id }))
}

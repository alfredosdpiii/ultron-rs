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
        slug: "docs",
        id: "pi.docs",
        title: "Docs",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct DocsServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for DocsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Docs".to_owned(),
            description: "Revision-aware pi: topics, recipes, and plugin README/topic docs index".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.docs".to_owned(),
            version: 1,
            fingerprint: "docs-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.docs",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.docs",
                    "version": env!("CARGO_PKG_VERSION"),
                    "capabilities": ["list", "read", "outline", "section", "recipes", "plugins"]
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

struct DocsWorkerFacet {
    id: PluginId,
}

impl BuiltInWorkerRuntimeFacet for DocsWorkerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Docs".to_owned(),
            description: "Built-in docs worker lookup and identity section facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.docs.worker".to_owned(),
            version: 1,
            fingerprint: "docs-worker-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "ping".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnWorkerCallable::new(
            "pi.docs.worker",
            "ping",
            false,
            |_call_ctx, _args| {
                Ok(json!({
                    "ok": true,
                    "worker": "pi.docs",
                    "tools": ["docs_list", "docs_read", "docs_outline", "docs_section"]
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
    Some(Box::new(DocsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    let id = descriptor().plugin_id().ok()?;
    Some(Box::new(DocsWorkerFacet { id }))
}

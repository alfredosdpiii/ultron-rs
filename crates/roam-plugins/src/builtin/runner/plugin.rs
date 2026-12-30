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
        slug: "runner",
        id: "pi.runner",
        title: "Session runner",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct RunnerServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for RunnerServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Session runner".to_owned(),
            description: "Runs each session's worker as an isolated process with fenced epoch ownership.".to_owned(),
            icon: Some("restart_alt".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.runner".to_owned(),
            version: 1,
            fingerprint: "runner-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.runner",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.runner",
                    "version": env!("CARGO_PKG_VERSION"),
                    "fenced": true,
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

struct RunnerWorkerFacet {
    id: PluginId,
}

impl BuiltInWorkerRuntimeFacet for RunnerWorkerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Session runner".to_owned(),
            description: "Built-in session worker runner facet".to_owned(),
            icon: Some("restart_alt".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.runner.worker".to_owned(),
            version: 1,
            fingerprint: "runner-worker-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "health".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnWorkerCallable::new(
            "pi.runner.worker",
            "health",
            false,
            |_call_ctx, _args| Ok(json!({ "ok": true, "worker": "pi.runner" })),
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: Vec::new(),
            registries: Vec::new(),
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.runner").ok()?;
    Some(Box::new(RunnerServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    let id = PluginId::try_from("pi.runner").ok()?;
    Some(Box::new(RunnerWorkerFacet { id }))
}

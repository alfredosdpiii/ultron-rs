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
        slug: "harness",
        id: "pi.harness",
        title: "Harness",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct HarnessServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for HarnessServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Harness".to_owned(),
            description: "Built-in durable TurnDriver, thingHarness, and thingTools facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let harness_cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.harness".to_owned(),
            version: 1,
            fingerprint: "harness-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "thingHarness".to_owned(),
            grant_tick: None,
            schema: None,
        };
        let tools_cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.harness".to_owned(),
            version: 1,
            fingerprint: "harness-tools-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "thingTools".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(harness_cap.clone())?;
        ctx.register_capability(tools_cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.harness",
            "thingHarness",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.harness",
                    "capability": "thingHarness",
                    "version": env!("CARGO_PKG_VERSION"),
                    "routes": [
                        "/_ultron-roam/harness/state",
                        "/_ultron-roam/harness/turn",
                        "/_ultron-roam/harness/cancel",
                        "/_ultron-roam/harness/queue",
                        "/_ultron-roam/harness/compact",
                        "/_ultron-roam/harness/restart-worker",
                        "/_ultron-roam/harness/ws",
                    ]
                }))
            },
        )))?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.harness",
            "thingTools",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.harness",
                    "capability": "thingTools",
                    "port": "ToolDispatcher",
                    "version": env!("CARGO_PKG_VERSION"),
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![harness_cap, tools_cap],
            routes: Vec::new(),
            registries: Vec::new(),
        })
    }
}

struct HarnessWorkerFacet {
    id: PluginId,
}

impl BuiltInWorkerRuntimeFacet for HarnessWorkerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Harness".to_owned(),
            description: "Built-in durable TurnDriver worker facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.harness.worker".to_owned(),
            version: 1,
            fingerprint: "harness-worker-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "status".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnWorkerCallable::new(
            "pi.harness.worker",
            "status",
            false,
            |_call_ctx, _args| {
                Ok(json!({
                    "ok": true,
                    "worker": "pi.harness",
                    "capabilities": ["thingHarness", "thingTools"],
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
    let id = PluginId::try_from("pi.harness").ok()?;
    Some(Box::new(HarnessServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    let id = PluginId::try_from("pi.harness").ok()?;
    Some(Box::new(HarnessWorkerFacet { id }))
}

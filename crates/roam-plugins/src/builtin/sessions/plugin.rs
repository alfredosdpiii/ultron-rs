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
        slug: "sessions",
        id: "pi.sessions",
        title: "Sessions",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct SessionsServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for SessionsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Sessions".to_owned(),
            description: "First-class session workspaces, defaults, access, and lifecycle facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.sessions".to_owned(),
            version: 1,
            fingerprint: "sessions-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.sessions",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.sessions",
                    "thingKind": "pi.sessions.session",
                    "version": env!("CARGO_PKG_VERSION"),
                    "capabilities": [
                        "create", "resume", "fork", "defaults", "submit", "queue",
                        "cancel", "settings", "rename", "archive", "restore",
                        "move", "remove", "holds", "apply", "access", "ws"
                    ]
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

struct SessionsWorkerFacet {
    id: PluginId,
}

impl BuiltInWorkerRuntimeFacet for SessionsWorkerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Sessions".to_owned(),
            description: "Built-in session worker demand and lifecycle facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.sessions.worker".to_owned(),
            version: 1,
            fingerprint: "sessions-worker-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "ping".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnWorkerCallable::new(
            "pi.sessions.worker",
            "ping",
            false,
            |_call_ctx, _args| {
                Ok(json!({
                    "ok": true,
                    "worker": "pi.sessions",
                    "thingKind": "pi.sessions.session",
                    "demandTracking": true,
                    "removalHooks": true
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
    let id = PluginId::try_from("pi.sessions").ok()?;
    Some(Box::new(SessionsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    let id = PluginId::try_from("pi.sessions").ok()?;
    Some(Box::new(SessionsWorkerFacet { id }))
}

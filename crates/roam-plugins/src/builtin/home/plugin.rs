use crate::BuiltinPluginDescriptor;
use crate::runtime::{BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, RegisterServerCtx};
use roam_core::PluginId;
use roam_core::plugin::FacetError;
use roam_core::ports::plugins::{
    CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin,
};
use serde_json::json;
use std::sync::Arc;

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "home",
        id: "pi.home",
        title: "Home",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct HomeServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for HomeServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Home".to_owned(),
            description: "Home tiles for authorized apps and projects, first-run introduction, and invitee start page"
                .to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.home".to_owned(),
            version: 1,
            fingerprint: "home-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.home",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.home",
                    "version": env!("CARGO_PKG_VERSION"),
                    "routes": ["/", "/home"],
                    "capabilities": [
                        "app-tiles",
                        "project-tiles",
                        "first-run-entry",
                        "invitee-home"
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

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.home").ok()?;
    Some(Box::new(HomeServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

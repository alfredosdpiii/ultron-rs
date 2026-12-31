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
        slug: "preferences",
        id: "pi.preferences",
        title: "Preferences",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct PreferencesServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for PreferencesServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Preferences".to_owned(),
            description: "Built-in versioned per-principal preferences and settings slots facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.preferences".to_owned(),
            version: 1,
            fingerprint: "preferences-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.preferences",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.preferences",
                    "version": env!("CARGO_PKG_VERSION"),
                    "routes": [
                        "GET /_ultron-roam/preferences",
                        "PUT /_ultron-roam/preferences",
                        "DELETE /_ultron-roam/preferences",
                        "POST /_ultron-roam/preferences/migrate",
                    ],
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: vec![
                "GET /_ultron-roam/preferences".to_owned(),
                "PUT /_ultron-roam/preferences".to_owned(),
                "DELETE /_ultron-roam/preferences".to_owned(),
                "POST /_ultron-roam/preferences/migrate".to_owned(),
            ],
            registries: vec!["preferences".to_owned(), "settings-sections".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.preferences").ok()?;
    Some(Box::new(PreferencesServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

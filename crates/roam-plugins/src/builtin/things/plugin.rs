use crate::BuiltinPluginDescriptor;
use crate::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, KindRegistration, RegisterServerCtx,
    StartCtx,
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
        slug: "things",
        id: "pi.things",
        title: "Things",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct ThingsServerFacet {
    id: PluginId,
    chrome_id: PluginId,
}

fn cap(plugin: &PluginId, member: &str, fingerprint: &str) -> CapabilityDescriptor {
    CapabilityDescriptor {
        plugin: plugin.clone(),
        contract: "pi.things".to_owned(),
        version: 1,
        fingerprint: fingerprint.to_owned(),
        kind: CapabilityKind::Method,
        member: member.to_owned(),
        grant_tick: None,
        schema: None,
    }
}

impl BuiltInServerRuntimeFacet for ThingsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Things".to_owned(),
            description: "Built-in things registry, settings administration, and share facet".to_owned(),
            icon: None,
            requires: vec![self.chrome_id.clone()],
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn can_preregister(&self) -> bool {
        true
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: "pi.thing".to_owned(),
            title: "Thing".to_owned(),
        })?;
        let caps = vec![
            cap(&self.id, "info", "things-v1"),
            cap(&self.id, "admin", "things-admin-v1"),
        ];
        for c in &caps {
            ctx.register_capability(c.clone())?;
        }
        ctx.register_registry("things")?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.things",
            "info",
            false,
            |_c, _tx, _a| {
                Ok(json!({
                    "plugin": "pi.things",
                    "peer": "pi.chrome",
                    "version": env!("CARGO_PKG_VERSION")
                }))
            },
        )))?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.things",
            "admin",
            false,
            |_c, _tx, _a| {
                Ok(json!({
                    "plugin": "pi.things",
                    "activationUnit": ["pi.chrome", "pi.things"],
                    "surfaces": ["settings", "dialogs", "share"],
                    "version": env!("CARGO_PKG_VERSION")
                }))
            },
        )))?;
        Ok(Offers {
            contracts: caps,
            routes: Vec::new(),
            registries: vec!["things".to_owned()],
        })
    }

    fn start(&self, ctx: &mut StartCtx<'_>) -> Result<(), FacetError> {
        if ctx.resolve_offer("pi.chrome", "shell").is_none() || ctx.resolve_offer("pi.chrome", "info").is_none() {
            return Err(FacetError::MissingPeer {
                plugin: self.id.clone(),
                missing_peer: self.chrome_id.clone(),
            });
        }
        Ok(())
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.things").ok()?;
    let chrome_id = PluginId::try_from("pi.chrome").ok()?;
    Some(Box::new(ThingsServerFacet { id, chrome_id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

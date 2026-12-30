use crate::BuiltinPluginDescriptor;
use crate::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, RegisterServerCtx, StartCtx,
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
        slug: "chrome",
        id: "pi.chrome",
        title: "Chrome",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct ChromeServerFacet {
    id: PluginId,
    things_id: PluginId,
}

fn cap(plugin: &PluginId, member: &str, fingerprint: &str) -> CapabilityDescriptor {
    CapabilityDescriptor {
        plugin: plugin.clone(),
        contract: "pi.chrome".to_owned(),
        version: 1,
        fingerprint: fingerprint.to_owned(),
        kind: CapabilityKind::Method,
        member: member.to_owned(),
        grant_tick: None,
        schema: None,
    }
}

impl BuiltInServerRuntimeFacet for ChromeServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Chrome".to_owned(),
            description: "Built-in page frame, app switcher, Plugins, Me, and phone rail facet".to_owned(),
            icon: None,
            requires: vec![self.things_id.clone()],
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn can_preregister(&self) -> bool {
        true
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let caps = vec![
            cap(&self.id, "shell", "chrome-shell-v1"),
            cap(&self.id, "info", "chrome-v1"),
        ];
        for c in &caps {
            ctx.register_capability(c.clone())?;
        }
        ctx.register_registry("chrome")?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.chrome",
            "shell",
            false,
            |_c, _tx, _a| {
                Ok(json!({
                    "plugin": "pi.chrome",
                    "activationUnit": ["pi.chrome", "pi.things"],
                    "surfaces": ["switcher", "plugins", "me", "phone-rail"],
                    "version": env!("CARGO_PKG_VERSION")
                }))
            },
        )))?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.chrome",
            "info",
            false,
            |_c, _tx, _a| {
                Ok(json!({
                    "plugin": "pi.chrome",
                    "peer": "pi.things",
                    "version": env!("CARGO_PKG_VERSION")
                }))
            },
        )))?;
        Ok(Offers {
            contracts: caps,
            routes: Vec::new(),
            registries: vec!["chrome".to_owned()],
        })
    }

    fn start(&self, ctx: &mut StartCtx<'_>) -> Result<(), FacetError> {
        if ctx.resolve_offer("pi.things", "info").is_none() || ctx.resolve_offer("pi.things", "admin").is_none() {
            return Err(FacetError::MissingPeer {
                plugin: self.id.clone(),
                missing_peer: self.things_id.clone(),
            });
        }
        Ok(())
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.chrome").ok()?;
    let things_id = PluginId::try_from("pi.things").ok()?;
    Some(Box::new(ChromeServerFacet { id, things_id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

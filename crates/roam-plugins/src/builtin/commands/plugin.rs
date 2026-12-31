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
        slug: "commands",
        id: "pi.commands",
        title: "Commands",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct CommandsServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for CommandsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Commands".to_owned(),
            description: "Built-in scoped commands, command palette, and layered keybindings facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.commands".to_owned(),
            version: 1,
            fingerprint: "commands-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.commands",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.commands",
                    "version": env!("CARGO_PKG_VERSION"),
                    "routes": [
                        "GET /_ultron-roam/commands/bindings",
                        "PUT /_ultron-roam/commands/bindings",
                        "PUT /_ultron-roam/commands/keybindings-json",
                        "POST /_ultron-roam/commands/reset",
                    ],
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: vec![
                "GET /_ultron-roam/commands/bindings".to_owned(),
                "PUT /_ultron-roam/commands/bindings".to_owned(),
                "PUT /_ultron-roam/commands/keybindings-json".to_owned(),
                "POST /_ultron-roam/commands/reset".to_owned(),
            ],
            registries: vec!["commands".to_owned(), "keybindings".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.commands").ok()?;
    Some(Box::new(CommandsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

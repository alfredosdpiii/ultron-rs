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
        slug: "layout",
        id: "pi.layout",
        title: "Layout",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct LayoutServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for LayoutServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Layout".to_owned(),
            description:
                "Typed pane split tree, chips, drag-drop, resize bounds, keyboard focus, and per-device layout"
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
            contract: "pi.layout".to_owned(),
            version: 1,
            fingerprint: "layout-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.layout",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.layout",
                    "version": env!("CARGO_PKG_VERSION"),
                    "minRatioBp": 1500,
                    "maxRatioBp": 8500,
                    "phoneBreakpointPx": 480,
                    "capabilities": [
                        "pane-tree",
                        "split-horizontal",
                        "split-vertical",
                        "chip-drag-drop",
                        "resize-bounds",
                        "keyboard-focus",
                        "phone-stack-back",
                        "per-device-persistence"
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
    let id = PluginId::try_from("pi.layout").ok()?;
    Some(Box::new(LayoutServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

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
        slug: "canvas",
        id: "pi.canvas",
        title: "Canvas",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct CanvasServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for CanvasServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Canvas".to_owned(),
            description: "Collaborative live drawing board with agent edits, cursor presence, and Chord reconciliation"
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
            contract: "pi.canvas".to_owned(),
            version: 1,
            fingerprint: "canvas-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.canvas",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.canvas",
                    "version": env!("CARGO_PKG_VERSION"),
                    "boardKind": "pi.canvas.board",
                    "capabilities": [
                        "board-kind",
                        "drawing-tools",
                        "agent-edits",
                        "element-identity",
                        "z-ordering",
                        "pan-zoom",
                        "selection",
                        "undo-redo",
                        "cursor-presence",
                        "snapshot-export",
                        "chord-reconciliation",
                        "readonly-enforcement"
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
    let id = PluginId::try_from("pi.canvas").ok()?;
    Some(Box::new(CanvasServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

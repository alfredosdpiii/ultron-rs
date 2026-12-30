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
        slug: "markdown-documents",
        id: "pi.markdown-documents",
        title: "Markdown documents",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct MarkdownDocumentsServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for MarkdownDocumentsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Markdown documents".to_owned(),
            description: "Versioned Markdown documents with articulated co-editing, sanitized preview, history compare/restore, presence, inline comments, and agent handoff".to_owned(),
            icon: Some("description".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.markdown-documents".to_owned(),
            version: 1,
            fingerprint: "markdown-documents-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.markdown-documents",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.markdown-documents",
                    "version": env!("CARGO_PKG_VERSION"),
                    "capabilities": [
                        "articulated-coedit",
                        "sanitized-preview",
                        "history-compare-restore",
                        "presence-cursors",
                        "inline-comments",
                        "stale-anchor-detection",
                        "conversation-handoff"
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
    let id = PluginId::try_from("pi.markdown-documents").ok()?;
    Some(Box::new(MarkdownDocumentsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

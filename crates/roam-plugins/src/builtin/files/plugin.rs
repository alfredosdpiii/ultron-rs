use crate::BuiltinPluginDescriptor;
use crate::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, KindRegistration, RegisterServerCtx,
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
        slug: "files",
        id: "pi.files",
        title: "Files",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct FilesServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for FilesServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Files".to_owned(),
            description: "Scoped machine file browsing, safe previews, downloads, and streamed uploads".to_owned(),
            icon: Some("folder_open".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: "pi.files.file".to_owned(),
            title: "Machine File".to_owned(),
        })?;
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.files".to_owned(),
            version: 1,
            fingerprint: "files-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: Some("read".to_owned()),
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.files",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.files",
                    "version": env!("CARGO_PKG_VERSION"),
                    "capabilities": ["list", "mentions", "preview", "download", "upload", "watch"],
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: vec![
                "GET /_ultron-roam/files/list".to_owned(),
                "GET /_ultron-roam/files/mentions".to_owned(),
                "GET /_ultron-roam/files/preview".to_owned(),
                "GET /_ultron-roam/files/download".to_owned(),
                "GET /_ultron-roam/files/raw".to_owned(),
                "GET /_ultron-roam/files/events".to_owned(),
                "POST /_ultron-roam/files/uploads/start".to_owned(),
                "POST /_ultron-roam/files/uploads/chunk".to_owned(),
                "POST /_ultron-roam/files/uploads/finish".to_owned(),
                "POST /_ultron-roam/files/uploads/cancel".to_owned(),
            ],
            registries: vec!["files".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.files").ok()?;
    Some(Box::new(FilesServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

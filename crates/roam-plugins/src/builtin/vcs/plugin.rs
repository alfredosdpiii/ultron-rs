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
        slug: "vcs",
        id: "pi.vcs",
        title: "VCS Review",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct VcsServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for VcsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "VCS Review".to_owned(),
            description: "Review VCS changes as a stack with revision-anchored comments and conversation handoff"
                .to_owned(),
            icon: Some("diff".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: "pi.vcs.review".to_owned(),
            title: "VCS Review".to_owned(),
        })?;
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.vcs".to_owned(),
            version: 1,
            fingerprint: "vcs-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: Some("read".to_owned()),
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.vcs",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.vcs",
                    "version": env!("CARGO_PKG_VERSION"),
                    "capabilities": ["stack", "diff", "comments", "anchors", "handoff"],
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: vec![
                "GET /_ultron-roam/vcs/health".to_owned(),
                "GET /_ultron-roam/vcs/stack".to_owned(),
                "GET /_ultron-roam/vcs/diff".to_owned(),
                "GET /_ultron-roam/vcs/comments".to_owned(),
                "POST /_ultron-roam/vcs/comments".to_owned(),
                "POST /_ultron-roam/vcs/comments/handoff".to_owned(),
                "GET /_ultron-roam/vcs/deliveries".to_owned(),
                "POST /_ultron-roam/vcs/grants".to_owned(),
            ],
            registries: vec!["vcs".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.vcs").ok()?;
    Some(Box::new(VcsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

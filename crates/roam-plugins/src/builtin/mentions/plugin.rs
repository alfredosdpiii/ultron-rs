use crate::BuiltinPluginDescriptor;
use crate::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, FnWorkerCallable, KindRegistration,
    RegisterServerCtx, RegisterWorkerCtx,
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
        slug: "mentions",
        id: "pi.mentions",
        title: "Mentions",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct MentionsServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for MentionsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Mentions".to_owned(),
            description: "Typed mention sources, paged @ lookup, drag/drop tokens, and resolve-at-send expansion"
                .to_owned(),
            icon: Some("forum".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: "pi.mentions.party".to_owned(),
            title: "Person or Agent Mention".to_owned(),
        })?;
        ctx.register_kind(KindRegistration {
            kind_name: "pi.mentions.workspace".to_owned(),
            title: "Workspace Mention".to_owned(),
        })?;
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.mentions".to_owned(),
            version: 1,
            fingerprint: "mentions-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: Some("read".to_owned()),
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.mentions",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.mentions",
                    "version": env!("CARGO_PKG_VERSION"),
                    "sources": ["person", "agent", "thing", "path", "plugin"],
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: vec![
                "GET /_ultron-roam/mentions/lookup".to_owned(),
                "GET /_ultron-roam/mentions/sources".to_owned(),
                "POST /_ultron-roam/mentions/resolve".to_owned(),
                "POST /_ultron-roam/mentions/sources/register".to_owned(),
                "POST /_ultron-roam/mentions/targets/revoke".to_owned(),
            ],
            registries: vec!["mentions".to_owned()],
        })
    }
}

struct MentionsWorkerFacet {
    id: PluginId,
}

impl BuiltInWorkerRuntimeFacet for MentionsWorkerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Mentions".to_owned(),
            description: "Worker-side resolve-at-send mention expansion".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.mentions.worker".to_owned(),
            version: 1,
            fingerprint: "mentions-worker-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "expand".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnWorkerCallable::new(
            "pi.mentions.worker",
            "expand",
            false,
            |_call_ctx, _args| Ok(json!({ "ok": true, "worker": "pi.mentions", "resolveAtSend": true })),
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: Vec::new(),
            registries: Vec::new(),
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.mentions").ok()?;
    Some(Box::new(MentionsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    let id = PluginId::try_from("pi.mentions").ok()?;
    Some(Box::new(MentionsWorkerFacet { id }))
}

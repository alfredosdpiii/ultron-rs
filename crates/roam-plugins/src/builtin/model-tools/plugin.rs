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
        slug: "model-tools",
        id: "pi.model-tools",
        title: "Model tools",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct ModelToolsServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for ModelToolsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Model tools".to_owned(),
            description:
                "Capability-filtered image generation and classification tools with cost consent and durable results"
                    .to_owned(),
            icon: Some("sparkles".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: "pi.model-tools.tools".to_owned(),
            title: "Model Tools".to_owned(),
        })?;

        let specs = [
            ("models", "read", false),
            ("generate_image", "use", true),
            ("classify", "use", true),
            ("cancel", "use", true),
        ];

        let mut contracts = Vec::with_capacity(specs.len());
        for (member, grant_tick, mutating) in specs {
            let cap = CapabilityDescriptor {
                plugin: self.id.clone(),
                contract: "pi.model-tools".to_owned(),
                version: 1,
                fingerprint: format!("model-tools-{member}-v1"),
                kind: CapabilityKind::Method,
                member: member.to_owned(),
                grant_tick: Some(grant_tick.to_owned()),
                schema: None,
            };
            ctx.register_capability(cap.clone())?;
            let member_owned = member.to_owned();
            let tick_owned = grant_tick.to_owned();
            ctx.register_callable(Arc::new(FnServerCallable::new(
                "pi.model-tools",
                member,
                mutating,
                move |_call_ctx, _tx, _args| {
                    Ok(json!({
                        "plugin": "pi.model-tools",
                        "tool": member_owned,
                        "grantTick": tick_owned,
                        "mutating": mutating,
                        "version": env!("CARGO_PKG_VERSION"),
                    }))
                },
            )))?;
            contracts.push(cap);
        }

        Ok(Offers {
            contracts,
            routes: vec![
                "GET /_ultron-roam/model-calls/models".to_owned(),
                "POST /_ultron-roam/model-calls/models".to_owned(),
                "POST /_ultron-roam/model-calls/models/toggle".to_owned(),
                "POST /_ultron-roam/model-calls/image-gen".to_owned(),
                "POST /_ultron-roam/model-calls/classify".to_owned(),
                "GET /_ultron-roam/model-calls/records".to_owned(),
                "GET /_ultron-roam/model-calls/blobs".to_owned(),
                "POST /_ultron-roam/model-calls/cancel".to_owned(),
            ],
            registries: vec!["model-tools".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.model-tools").ok()?;
    Some(Box::new(ModelToolsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

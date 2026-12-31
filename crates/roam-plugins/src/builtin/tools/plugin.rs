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
        slug: "tools",
        id: "pi.tools",
        title: "Coding tools",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct ToolsServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for ToolsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Coding tools".to_owned(),
            description: "Work-gated coding tools (read, write, edit, bash) with code-mode declarations and cards"
                .to_owned(),
            icon: Some("terminal".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: "pi.tools.coding".to_owned(),
            title: "Coding Tools".to_owned(),
        })?;

        let specs = [
            ("read", "read", false),
            ("write", "work", true),
            ("edit", "work", true),
            ("bash", "work", true),
        ];

        let mut contracts = Vec::with_capacity(specs.len());
        for (member, grant_tick, mutating) in specs {
            let cap = CapabilityDescriptor {
                plugin: self.id.clone(),
                contract: "pi.tools".to_owned(),
                version: 1,
                fingerprint: format!("tools-{member}-v1"),
                kind: CapabilityKind::Method,
                member: member.to_owned(),
                grant_tick: Some(grant_tick.to_owned()),
                schema: None,
            };
            ctx.register_capability(cap.clone())?;
            let member_owned = member.to_owned();
            let tick_owned = grant_tick.to_owned();
            ctx.register_callable(Arc::new(FnServerCallable::new(
                "pi.tools",
                member,
                mutating,
                move |_call_ctx, _tx, _args| {
                    Ok(json!({
                        "plugin": "pi.tools",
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
                "GET /_ultron-roam/tools/declarations".to_owned(),
                "POST /_ultron-roam/tools/read".to_owned(),
                "POST /_ultron-roam/tools/write".to_owned(),
                "POST /_ultron-roam/tools/edit".to_owned(),
                "POST /_ultron-roam/tools/bash".to_owned(),
                "POST /_ultron-roam/tools/cancel".to_owned(),
            ],
            registries: vec!["tools".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.tools").ok()?;
    Some(Box::new(ToolsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

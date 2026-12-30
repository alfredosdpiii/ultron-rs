use crate::BuiltinPluginDescriptor;
use crate::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, FnWorkerCallable, RegisterServerCtx,
    RegisterWorkerCtx,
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
        slug: "prompt",
        id: "pi.prompt",
        title: "Prompt",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct PromptServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for PromptServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Prompt".to_owned(),
            description:
                "Effective prompt assembly: instructions, AGENTS.md ancestors, skills, templates, and guidance"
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
            contract: "pi.prompt".to_owned(),
            version: 1,
            fingerprint: "prompt-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.prompt",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.prompt",
                    "version": env!("CARGO_PKG_VERSION"),
                    "capabilities": [
                        "assemble", "instructions", "agents_files",
                        "skills", "templates", "guidance", "preview"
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

struct PromptWorkerFacet {
    id: PluginId,
}

impl BuiltInWorkerRuntimeFacet for PromptWorkerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Prompt".to_owned(),
            description: "Built-in prompt worker template expansion and skill invocation facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.prompt.worker".to_owned(),
            version: 1,
            fingerprint: "prompt-worker-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "ping".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnWorkerCallable::new(
            "pi.prompt.worker",
            "ping",
            false,
            |_call_ctx, _args| {
                Ok(json!({
                    "ok": true,
                    "worker": "pi.prompt",
                    "tools": ["prompt_preview"]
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
    let id = descriptor().plugin_id().ok()?;
    Some(Box::new(PromptServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    let id = descriptor().plugin_id().ok()?;
    Some(Box::new(PromptWorkerFacet { id }))
}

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
        slug: "agent-to-agent",
        id: "pi.agent-to-agent",
        title: "Agent to agent",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct AgentToAgentServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for AgentToAgentServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Agent to agent".to_owned(),
            description: "Place-derived agent networks, inbox hold controls, and durable inter-agent messaging"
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
            contract: "pi.agent-to-agent".to_owned(),
            version: 1,
            fingerprint: "agent-to-agent-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.agent-to-agent",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.agent-to-agent",
                    "version": env!("CARGO_PKG_VERSION"),
                    "capabilities": [
                        "place-derived-networks",
                        "inbox-hold-controls",
                        "authorized-peer-listing",
                        "durable-message-correlation",
                        "cycle-rejection",
                        "runner-only-wakeup",
                        "revocation-blocking"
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
    let id = PluginId::try_from("pi.agent-to-agent").ok()?;
    Some(Box::new(AgentToAgentServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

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
        slug: "html-widgets",
        id: "pi.html-widgets",
        title: "HTML widgets",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct HtmlWidgetsServerFacet {
    id: PluginId,
    harness_id: PluginId,
    sign_in_id: PluginId,
}

impl BuiltInServerRuntimeFacet for HtmlWidgetsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "HTML widgets".to_owned(),
            description:
                "HTML widgets the agents write, every version kept, each shown in a sandboxed frame of its own."
                    .to_owned(),
            icon: Some("code".to_owned()),
            requires: vec![self.harness_id.clone(), self.sign_in_id.clone()],
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.html-widgets".to_owned(),
            version: 1,
            fingerprint: "html-widgets-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.html-widgets",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.html-widgets",
                    "version": env!("CARGO_PKG_VERSION"),
                    "channel": "pi.html-widgets",
                    "sandbox": "allow-scripts allow-modals",
                    "capabilities": [
                        "pi.state",
                        "pi.presence",
                        "pi.send",
                        "pi.download",
                        "frames",
                        "run",
                        "errors"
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
    let id = PluginId::try_from("pi.html-widgets").ok()?;
    let harness_id = PluginId::try_from("pi.harness").ok()?;
    let sign_in_id = PluginId::try_from("pi.sign-in").ok()?;
    Some(Box::new(HtmlWidgetsServerFacet {
        id,
        harness_id,
        sign_in_id,
    }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

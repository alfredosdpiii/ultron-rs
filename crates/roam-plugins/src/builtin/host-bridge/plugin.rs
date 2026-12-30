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
        slug: "host-bridge",
        id: "pi.host-bridge",
        title: "Desktop app bridge",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct HostBridgeServerFacet {
    id: PluginId,
    chrome_id: PluginId,
}

impl BuiltInServerRuntimeFacet for HostBridgeServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Desktop app bridge".to_owned(),
            description: "The page's side of the channel to desktop apps and the Radius WebView shell".to_owned(),
            icon: Some("computer".to_owned()),
            requires: vec![self.chrome_id.clone()],
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.host-bridge".to_owned(),
            version: 1,
            fingerprint: "host-bridge-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.host-bridge",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.host-bridge",
                    "version": env!("CARGO_PKG_VERSION"),
                    "protocolVersion": 1,
                    "channel": "pi.host-bridge.v1",
                    "hostKinds": ["desktop-mac", "radius-webview", "standalone"],
                    "capabilities": [
                        "hostSignIn",
                        "navigationHandoff",
                        "phoneRailOverride",
                        "externalOpen",
                        "clipboard"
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
    let id = PluginId::try_from("pi.host-bridge").ok()?;
    let chrome_id = PluginId::try_from("pi.chrome").ok()?;
    Some(Box::new(HostBridgeServerFacet { id, chrome_id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

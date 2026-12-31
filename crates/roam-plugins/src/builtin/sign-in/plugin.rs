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
        slug: "sign-in",
        id: "pi.sign-in",
        title: "Sign-In",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct SignInServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for SignInServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Sign-In".to_owned(),
            description: "Built-in token-only sign-in, owner link, invite, and revocation facet".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.sign-in".to_owned(),
            version: 1,
            fingerprint: "sign-in-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.sign-in",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.sign-in",
                    "version": env!("CARGO_PKG_VERSION"),
                    "routes": [
                        "GET /_ultron-roam/signed-in",
                        "GET /_ultron-roam/redeem",
                        "POST /_ultron-roam/redeem",
                        "POST /_ultron-roam/sign-out",
                        "POST /_ultron-roam/invites",
                    ],
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: vec![
                "GET /_ultron-roam/signed-in".to_owned(),
                "GET /_ultron-roam/redeem".to_owned(),
                "POST /_ultron-roam/redeem".to_owned(),
                "POST /_ultron-roam/sign-out".to_owned(),
                "POST /_ultron-roam/invites".to_owned(),
            ],
            registries: vec!["sign-ins".to_owned(), "invites".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.sign-in").ok()?;
    Some(Box::new(SignInServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

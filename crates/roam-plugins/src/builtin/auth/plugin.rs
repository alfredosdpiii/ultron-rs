use crate::BuiltinPluginDescriptor;
use crate::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, KindRegistration, RegisterServerCtx,
};
use roam_core::id::PluginId;
use roam_core::plugin::FacetError;
use roam_core::ports::{CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin};
use serde_json::json;
use std::sync::Arc;

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "auth",
        id: "pi.auth",
        title: "Sign-in methods",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct AuthServerFacet {
    id: PluginId,
    secrets_dep: PluginId,
}

impl BuiltInServerRuntimeFacet for AuthServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Sign-in methods".to_owned(),
            description: "Sign-in flows with external services: attempts, PKCE, and OAuth callback returns".to_owned(),
            icon: Some("key".to_owned()),
            requires: vec![self.secrets_dep.clone()],
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: "pi.auth.external-attempt".to_owned(),
            title: "External Sign-In Attempt".to_owned(),
        })?;
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.auth".to_owned(),
            version: 1,
            fingerprint: "auth-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "status".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.auth",
            "status",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.auth",
                    "version": env!("CARGO_PKG_VERSION"),
                    "callback_path": "/_ultron-roam/oauth/callback",
                    "plaintext_exposed": false
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: vec!["GET /_ultron-roam/oauth/callback".to_owned()],
            registries: vec!["auth.providers".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.auth").ok()?;
    let secrets_dep = PluginId::try_from("pi.secrets").ok()?;
    Some(Box::new(AuthServerFacet { id, secrets_dep }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

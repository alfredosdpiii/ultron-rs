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
        slug: "secrets",
        id: "pi.secrets",
        title: "Secrets",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct SecretsServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for SecretsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Secrets".to_owned(),
            description: "Encrypted values, recovery keys, and atomic vault migration".to_owned(),
            icon: Some("lock".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: "pi.secrets.file-vault".to_owned(),
            title: "File Vault".to_owned(),
        })?;
        ctx.register_kind(KindRegistration {
            kind_name: "pi.secrets.os-keychain".to_owned(),
            title: "OS Keychain".to_owned(),
        })?;
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.secrets".to_owned(),
            version: 1,
            fingerprint: "secrets-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "health".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.secrets",
            "health",
            false,
            |_call_ctx, _tx, _args| {
                // Publishes vault metadata and health only; never exposes secret plaintext.
                Ok(json!({
                    "plugin": "pi.secrets",
                    "version": env!("CARGO_PKG_VERSION"),
                    "backends": ["pi.secrets.file-vault", "pi.secrets.os-keychain"],
                    "plaintext_exposed": false
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: Vec::new(),
            registries: vec!["secrets.backends".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.secrets").ok()?;
    Some(Box::new(SecretsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

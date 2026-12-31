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
        slug: "providers",
        id: "pi.providers",
        title: "Providers",
        version: env!("CARGO_PKG_VERSION"),
    }
}

fn provider_capability(plugin: &PluginId, member: &str, fingerprint: &str) -> CapabilityDescriptor {
    CapabilityDescriptor {
        plugin: plugin.clone(),
        contract: "pi.providers".to_owned(),
        version: 1,
        fingerprint: fingerprint.to_owned(),
        kind: CapabilityKind::Method,
        member: member.to_owned(),
        grant_tick: None,
        schema: None,
    }
}

fn register_provider_callables(ctx: &mut RegisterServerCtx<'_>) -> Result<(), FacetError> {
    ctx.register_callable(Arc::new(FnServerCallable::new(
        "pi.providers",
        "catalog",
        false,
        |_call_ctx, _tx, _args| {
            // Publishes provider routes and capability metadata only; raw secrets stay in SecretVault.
            Ok(json!({
                "plugin": "pi.providers",
                "version": env!("CARGO_PKG_VERSION"),
                "routes": [
                    "/_ultron-roam/providers/kinds",
                    "/_ultron-roam/providers/snapshot",
                    "/_ultron-roam/providers/catalog",
                    "/_ultron-roam/providers/accounts/api-key",
                    "/_ultron-roam/providers/accounts/oauth",
                    "/_ultron-roam/providers/accounts/env",
                    "/_ultron-roam/providers/accounts/endpoint",
                    "/_ultron-roam/providers/accounts/refresh",
                    "/_ultron-roam/providers/accounts/revoke",
                    "/_ultron-roam/providers/select",
                    "/_ultron-roam/providers/models-json",
                    "/_ultron-roam/providers/models-json/reload",
                ],
                "plaintext_exposed": false,
            }))
        },
    )))?;
    ctx.register_callable(Arc::new(FnServerCallable::new(
        "pi.providers",
        "select",
        false,
        |_call_ctx, _tx, _args| {
            Ok(json!({
                "plugin": "pi.providers",
                "capability": "select",
                "plaintext_exposed": false,
            }))
        },
    )))
}

struct ProvidersServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for ProvidersServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Providers".to_owned(),
            description: "Model provider selection, vault-backed credential references, and catalog resolution"
                .to_owned(),
            icon: Some("cpu".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: "pi.providers.account".to_owned(),
            title: "Provider Account".to_owned(),
        })?;
        ctx.register_kind(KindRegistration {
            kind_name: "pi.providers.model-selection".to_owned(),
            title: "Selected Model".to_owned(),
        })?;
        let catalog_cap = provider_capability(&self.id, "catalog", "providers-catalog-v1");
        let select_cap = provider_capability(&self.id, "select", "providers-select-v1");
        ctx.register_capability(catalog_cap.clone())?;
        ctx.register_capability(select_cap.clone())?;
        register_provider_callables(ctx)?;
        Ok(Offers {
            contracts: vec![catalog_cap, select_cap],
            routes: Vec::new(),
            registries: vec!["providers.kinds".to_owned(), "providers.catalog".to_owned()],
        })
    }
}

struct ProvidersWorkerFacet {
    id: PluginId,
}

impl BuiltInWorkerRuntimeFacet for ProvidersWorkerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Providers".to_owned(),
            description: "Redacted provider selection view for workers (never exposes raw secrets)".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.providers.worker".to_owned(),
            version: 1,
            fingerprint: "providers-worker-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "status".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnWorkerCallable::new(
            "pi.providers.worker",
            "status",
            false,
            |_call_ctx, _args| {
                Ok(json!({
                    "ok": true,
                    "worker": "pi.providers",
                    "plaintext_exposed": false,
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
    let id = PluginId::try_from("pi.providers").ok()?;
    Some(Box::new(ProvidersServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    let id = PluginId::try_from("pi.providers").ok()?;
    Some(Box::new(ProvidersWorkerFacet { id }))
}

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
        slug: "onboarding",
        id: "pi.onboarding",
        title: "Onboarding",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct OnboardingServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for OnboardingServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Onboarding".to_owned(),
            description:
                "Resumable owner walkthrough from provider choice beside Global settings to first project and session"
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
            contract: "pi.onboarding".to_owned(),
            version: 1,
            fingerprint: "onboarding-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.onboarding",
            "info",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.onboarding",
                    "version": env!("CARGO_PKG_VERSION"),
                    "routes": ["/onboarding"],
                    "steps": [
                        "welcome",
                        "choose_provider",
                        "create_project",
                        "first_session",
                        "complete",
                        "skipped"
                    ],
                    "capabilities": [
                        "owner-walkthrough",
                        "provider-choice",
                        "resumable-progress",
                        "skip-and-return",
                        "invitee-bypass"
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
    let id = PluginId::try_from("pi.onboarding").ok()?;
    Some(Box::new(OnboardingServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

use crate::BuiltinPluginDescriptor;
use crate::runtime::{BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, RegisterServerCtx};
use roam_core::PluginId;
use roam_core::plugin::{CallerIdentity, FacetError};
use roam_core::ports::plugins::{
    CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin,
};
use serde_json::json;
use std::sync::Arc;

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "control",
        id: "pi.control",
        title: "Control",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct ControlServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for ControlServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Control".to_owned(),
            description: "Built-in generation control, diagnostics, and owner apply/restart actions".to_owned(),
            icon: None,
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let mut caps = Vec::new();
        for (member, fingerprint) in [
            ("status", "control.status.v1"),
            ("diagnostics", "control.diagnostics.v1"),
            ("apply", "control.apply.v1"),
            ("restart", "control.restart.v1"),
        ] {
            let cap = CapabilityDescriptor {
                plugin: self.id.clone(),
                contract: "pi.control".to_owned(),
                version: 1,
                fingerprint: fingerprint.to_owned(),
                kind: CapabilityKind::Method,
                member: member.to_owned(),
                grant_tick: None,
                schema: None,
            };
            ctx.register_capability(cap.clone())?;
            caps.push(cap);
        }

        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.control",
            "status",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.control",
                    "generationId": "gen_1",
                    "restartNeeded": [],
                    "diagnostics": []
                }))
            },
        )))?;

        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.control",
            "diagnostics",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.control",
                    "restartNeeded": [],
                    "diagnostics": []
                }))
            },
        )))?;

        let plugin_id_apply = self.id.clone();
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.control",
            "apply",
            true,
            move |call_ctx, _tx, args| {
                if matches!(call_ctx.caller, CallerIdentity::External { .. }) {
                    return Err(FacetError::PolicyDenied {
                        plugin: plugin_id_apply.clone(),
                        reason: "only an owner or trusted control caller may invoke pi.control.apply".to_owned(),
                    });
                }
                Ok(json!({
                    "plugin": "pi.control",
                    "action": "apply",
                    "accepted": true,
                    "args": args
                }))
            },
        )))?;

        let plugin_id_restart = self.id.clone();
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.control",
            "restart",
            true,
            move |call_ctx, _tx, args| {
                if matches!(call_ctx.caller, CallerIdentity::External { .. }) {
                    return Err(FacetError::PolicyDenied {
                        plugin: plugin_id_restart.clone(),
                        reason: "only an owner or trusted control caller may invoke pi.control.restart".to_owned(),
                    });
                }
                Ok(json!({
                    "plugin": "pi.control",
                    "action": "restart",
                    "accepted": true,
                    "args": args
                }))
            },
        )))?;

        Ok(Offers {
            contracts: caps,
            routes: vec![
                "/_ultron-roam/control/status".to_owned(),
                "/_ultron-roam/control/generation".to_owned(),
                "/_ultron-roam/control/apply".to_owned(),
                "/_ultron-roam/control/restart".to_owned(),
            ],
            registries: vec!["control".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.control").ok()?;
    Some(Box::new(ControlServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

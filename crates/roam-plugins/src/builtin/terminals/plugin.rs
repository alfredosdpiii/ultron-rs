use crate::BuiltinPluginDescriptor;
use crate::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, KindRegistration, RegisterServerCtx,
};
use roam_core::PluginId;
use roam_core::plugin::FacetError;
use roam_core::ports::plugins::{
    CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub const TERMINAL_SESSION_KIND: &str = "pi.terminals.session";

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "terminals",
        id: "pi.terminals",
        title: "Terminals",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct TerminalsServerFacet {
    id: PluginId,
}

fn handle_info(_args: &Value) -> Result<Value, FacetError> {
    Ok(json!({
        "plugin": "pi.terminals",
        "kind": TERMINAL_SESSION_KIND,
        "env_owned_pty": true,
        "reattach_with_monotonic_seq": true,
        "requires_attach_ticket": true,
        "requires_write_grant": true,
    }))
}

impl BuiltInServerRuntimeFacet for TerminalsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Terminals".to_owned(),
            description: "Env-owned persistent PTY terminals with monotonic scrollback, short-lived attach tickets, resize mediation, and write grants."
                .to_owned(),
            icon: Some("terminal".to_owned()),
            requires: ["pi.environments", "pi.ssh"]
                .into_iter()
                .filter_map(|id| PluginId::try_from(id).ok())
                .collect(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: TERMINAL_SESSION_KIND.to_owned(),
            title: "Terminal session".to_owned(),
        })?;
        let info_cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.terminals".to_owned(),
            version: 1,
            fingerprint: "terminals-v1-info".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(info_cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.terminals",
            "info",
            false,
            |_call_ctx, _tx, args| handle_info(&args),
        )))?;
        Ok(Offers {
            contracts: vec![info_cap],
            routes: vec!["/_ultron-roam/terminals".to_owned()],
            registries: vec!["terminals".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.terminals").ok()?;
    Some(Box::new(TerminalsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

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

pub const PORTS_FORWARDS_KIND: &str = "pi.ports.forwards";

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "ports",
        id: "pi.ports",
        title: "Port forwards",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct PortsServerFacet {
    id: PluginId,
}

fn handle_info(_args: &Value) -> Result<Value, FacetError> {
    Ok(json!({
        "plugin": "pi.ports",
        "kind": PORTS_FORWARDS_KIND,
        "origin_isolated": true,
        "strips_roam_credentials": true,
    }))
}

impl BuiltInServerRuntimeFacet for PortsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Port forwards".to_owned(),
            description:
                "Port forwards: a program on a port of a machine reached at an address of its own, private or public."
                    .to_owned(),
            icon: Some("lan".to_owned()),
            requires: ["pi.environments"]
                .into_iter()
                .filter_map(|id| PluginId::try_from(id).ok())
                .collect(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: PORTS_FORWARDS_KIND.to_owned(),
            title: "Port forward tools".to_owned(),
        })?;
        let info_cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.ports".to_owned(),
            version: 1,
            fingerprint: "ports-v1-info".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(info_cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.ports",
            "info",
            false,
            |_call_ctx, _tx, args| handle_info(&args),
        )))?;
        Ok(Offers {
            contracts: vec![info_cap],
            routes: vec!["/_ultron-roam/ports".to_owned()],
            registries: vec!["port_carriers".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.ports").ok()?;
    Some(Box::new(PortsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

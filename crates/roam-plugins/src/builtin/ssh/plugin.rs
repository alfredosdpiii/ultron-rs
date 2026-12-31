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

pub const SSH_HOST_KIND: &str = "pi.ssh.host";

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "ssh",
        id: "pi.ssh",
        title: "SSH hosts",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct SshServerFacet {
    id: PluginId,
}

fn handle_info(_args: &Value) -> Result<Value, FacetError> {
    Ok(json!({
        "plugin": "pi.ssh",
        "kind": SSH_HOST_KIND,
        "requires_host_key_approval": true,
        "fallback_to_local_on_disconnect": false,
    }))
}

impl BuiltInServerRuntimeFacet for SshServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "SSH hosts".to_owned(),
            description: "Attach remote machines over SSH with pinned host keys, daemon handshake, and Work rules."
                .to_owned(),
            icon: Some("terminal".to_owned()),
            requires: ["pi.environments", "pi.secrets"]
                .into_iter()
                .filter_map(|id| PluginId::try_from(id).ok())
                .collect(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: SSH_HOST_KIND.to_owned(),
            title: "SSH host".to_owned(),
        })?;
        let info_cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.ssh".to_owned(),
            version: 1,
            fingerprint: "ssh-v1-info".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(info_cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.ssh",
            "info",
            false,
            |_call_ctx, _tx, args| handle_info(&args),
        )))?;
        Ok(Offers {
            contracts: vec![info_cap],
            routes: vec!["/_ultron-roam/ssh".to_owned()],
            registries: vec!["ssh_hosts".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.ssh").ok()?;
    Some(Box::new(SshServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

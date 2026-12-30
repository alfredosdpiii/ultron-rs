use crate::BuiltinPluginDescriptor;
use crate::runtime::{BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, RegisterServerCtx};
use roam_core::PluginId;
use roam_core::plugin::FacetError;
use roam_core::ports::plugins::{
    CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin,
};
use serde_json::json;
use std::sync::Arc;

pub const WATCHED_STARTUP_DOTFILES: &[&str] =
    &[".zshenv", ".zprofile", ".zshrc", ".bash_profile", ".bashrc", ".profile"];

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "shell-env",
        id: "pi.shell-env",
        title: "Shell environment",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct ShellEnvServerFacet {
    id: PluginId,
}

impl BuiltInServerRuntimeFacet for ShellEnvServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Shell environment".to_owned(),
            description: "The login shell's environment on the server's machine, followed as its startup files change."
                .to_owned(),
            icon: Some("terminal".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.shell-env".to_owned(),
            version: 1,
            fingerprint: "shell-env-v1-watched".to_owned(),
            kind: CapabilityKind::Method,
            member: "watched_files".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.shell-env",
            "watched_files",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.shell-env",
                    "dotfiles": WATCHED_STARTUP_DOTFILES,
                }))
            },
        )))?;
        Ok(Offers {
            contracts: vec![cap],
            routes: Vec::new(),
            registries: vec!["shell-env".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.shell-env").ok()?;
    Some(Box::new(ShellEnvServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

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

pub const MCP_SERVER_KIND: &str = "pi.mcp.server";
pub const MCP_FILES_KIND: &str = "pi.mcp.files";

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "mcp",
        id: "pi.mcp",
        title: "MCP servers",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct McpServerFacet {
    id: PluginId,
}

fn handle_info(_args: &Value) -> Result<Value, FacetError> {
    Ok(json!({
        "plugin": "pi.mcp",
        "kinds": [MCP_SERVER_KIND, MCP_FILES_KIND],
        "transports": ["stdio", "http", "sse"],
        "revocation_enforced": true,
    }))
}

impl BuiltInServerRuntimeFacet for McpServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "MCP servers".to_owned(),
            description: "Discover and call MCP servers from configured Things and machine/project mcp.json with live revocation."
                .to_owned(),
            icon: Some("plug".to_owned()),
            requires: ["pi.environments", "pi.secrets", "pi.tools"]
                .into_iter()
                .filter_map(|id| PluginId::try_from(id).ok())
                .collect(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: MCP_SERVER_KIND.to_owned(),
            title: "MCP server".to_owned(),
        })?;
        ctx.register_kind(KindRegistration {
            kind_name: MCP_FILES_KIND.to_owned(),
            title: "MCP files".to_owned(),
        })?;
        let info_cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.mcp".to_owned(),
            version: 1,
            fingerprint: "mcp-v1-info".to_owned(),
            kind: CapabilityKind::Method,
            member: "info".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(info_cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.mcp",
            "info",
            false,
            |_call_ctx, _tx, args| handle_info(&args),
        )))?;
        Ok(Offers {
            contracts: vec![info_cap],
            routes: vec!["/_ultron-roam/mcp".to_owned()],
            registries: vec!["mcp_servers".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.mcp").ok()?;
    Some(Box::new(McpServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

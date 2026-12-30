use crate::BuiltinPluginDescriptor;
use crate::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, KindRegistration, RegisterServerCtx,
};
use roam_core::access::Audience;
use roam_core::machine::{MachineRow, MachineRule, THIS_DEVICE_KIND, access_of_ticks};
use roam_core::plugin::FacetError;
use roam_core::ports::machine::{MachineAccess, MachinePlatform, MachineStatus};
use roam_core::ports::plugins::{
    CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin,
};
use roam_core::{MachineId, PluginId};
use serde_json::{Value, json};
use std::sync::Arc;

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "environments",
        id: "pi.environments",
        title: "Machines",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct EnvironmentsServerFacet {
    id: PluginId,
}

fn current_platform() -> MachinePlatform {
    if cfg!(windows) {
        MachinePlatform::Windows
    } else {
        MachinePlatform::Posix
    }
}

fn parse_audience_and_ticks(args: &Value) -> (Audience, Vec<String>) {
    let audience = match args.get("audience").and_then(|v| v.as_str()) {
        Some("agents") => Audience::Agents,
        _ => Audience::People,
    };
    let ticks = args
        .get("ticks")
        .and_then(|v| v.as_array())
        .map_or_default(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect());
    (audience, ticks)
}

fn handle_list(plugin_id: &PluginId, args: &Value) -> Result<Value, FacetError> {
    let (audience, tick_vals) = parse_audience_and_ticks(args);
    let tick_refs: Vec<&str> = tick_vals.iter().map(String::as_str).collect();
    let access = access_of_ticks(audience, Some(&tick_refs));
    let id = MachineId::try_from("this-device").map_err(|err| FacetError::RegistrationFailed {
        plugin: plugin_id.clone(),
        reason: err.to_string(),
    })?;
    let mut rows = vec![MachineRow::this_device(
        id,
        current_platform(),
        MachineStatus::Online,
        access,
    )];
    rows.sort();
    Ok(json!({ "machines": rows }))
}

fn handle_check_exec(args: &Value) -> Result<Value, FacetError> {
    let (audience, tick_vals) = parse_audience_and_ticks(args);
    let tick_refs: Vec<&str> = tick_vals.iter().map(String::as_str).collect();
    match MachineRule::authorize_exec(audience, Some(&tick_refs)) {
        Ok(MachineAccess::Use) => Ok(json!({ "allowed": true, "access": "use" })),
        Ok(_) => Ok(json!({ "allowed": false, "access": "none" })),
        Err(err) => Ok(json!({ "allowed": false, "error": err.to_string() })),
    }
}

impl BuiltInServerRuntimeFacet for EnvironmentsServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Machines".to_owned(),
            description: "The machine interface, This device and the machine rule, the machine connections and HTTP requests sent from a machine.".to_owned(),
            icon: Some("computer".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: THIS_DEVICE_KIND.to_owned(),
            title: "This device".to_owned(),
        })?;
        let list_cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.environments".to_owned(),
            version: 1,
            fingerprint: "environments-v1-list".to_owned(),
            kind: CapabilityKind::Method,
            member: "list".to_owned(),
            grant_tick: None,
            schema: None,
        };
        let access_cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.environments".to_owned(),
            version: 1,
            fingerprint: "environments-v1-access".to_owned(),
            kind: CapabilityKind::Method,
            member: "check_exec".to_owned(),
            grant_tick: Some("work".to_owned()),
            schema: None,
        };
        ctx.register_capability(list_cap.clone())?;
        ctx.register_capability(access_cap.clone())?;
        let plugin_id = self.id.clone();
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.environments",
            "list",
            false,
            move |_call_ctx, _tx, args| handle_list(&plugin_id, &args),
        )))?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.environments",
            "check_exec",
            false,
            |_call_ctx, _tx, args| handle_check_exec(&args),
        )))?;
        Ok(Offers {
            contracts: vec![list_cap, access_cap],
            routes: Vec::new(),
            registries: vec!["machines".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.environments").ok()?;
    Some(Box::new(EnvironmentsServerFacet { id }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

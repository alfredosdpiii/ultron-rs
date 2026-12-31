use crate::BuiltinPluginDescriptor;
use crate::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, KindRegistration, RegisterServerCtx,
};
use roam_core::id::PluginId;
use roam_core::plugin::FacetError;
use roam_core::ports::{CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;

pub const OPTIONAL_OFFER_CONTRACTS: &[&str] = &["pi.mcp", "pi.model-tools", "pi.terminals", "pi.ports"];

const RADIUS_ROUTES: &[&str] = &[
    "GET /_ultron-roam/radius/status",
    "POST /_ultron-roam/radius/login/start",
    "POST /_ultron-roam/radius/login/callback",
    "POST /_ultron-roam/radius/installation",
    "GET /_ultron-roam/radius/addresses",
    "POST /_ultron-roam/radius/addresses",
    "POST /_ultron-roam/radius/invites/admit",
    "POST /_ultron-roam/radius/invites/revoke",
    "POST /_ultron-roam/radius/relay/connect",
    "POST /_ultron-roam/radius/relay/disconnect",
    "POST /_ultron-roam/radius/logout",
    "POST /_ultron-roam/radius/remote/authorize",
    "GET /_ultron-roam/radius/services/catalog",
    "GET /_ultron-roam/radius/services/billing",
    "POST /_ultron-roam/radius/services/policy",
    "POST /_ultron-roam/radius/services/machine/select",
    "POST /_ultron-roam/radius/services/machine/allocate",
    "POST /_ultron-roam/radius/services/machine/attach",
    "POST /_ultron-roam/radius/services/machine/suspend",
    "POST /_ultron-roam/radius/services/machine/delete",
    "POST /_ultron-roam/radius/services/files/op",
    "POST /_ultron-roam/radius/services/models/call",
    "POST /_ultron-roam/radius/services/mcp/call",
    "POST /_ultron-roam/radius/services/terminals/reconnect",
    "POST /_ultron-roam/radius/services/forwards/open",
    "POST /_ultron-roam/radius/services/forwards/withdraw",
    "POST /_ultron-roam/radius/services/teardown",
];

const RADIUS_KINDS: &[(&str, &str)] = &[
    ("pi.radius.account", "Radius Account"),
    ("pi.radius.relay", "Radius Relay"),
    ("pi.radius.remote-identity", "Radius Remote Identity"),
    ("pi.radius.machine", "Radius Machine"),
    ("pi.radius.forward", "Radius Forward"),
    ("pi.radius.billing", "Radius Billing"),
];

const RADIUS_REGISTRIES: &[&str] = &[
    "radius.account",
    "radius.relay",
    "radius.remote-identities",
    "radius.machines",
    "radius.services",
    "radius.forwards",
];

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "radius",
        id: "pi.radius",
        title: "Radius",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct RadiusServerFacet {
    id: PluginId,
    auth_dep: PluginId,
    secrets_dep: PluginId,
    sign_in_dep: PluginId,
}

fn evaluate_optional_offers(present: &BTreeSet<String>) -> Value {
    let available: Vec<&str> = OPTIONAL_OFFER_CONTRACTS
        .iter()
        .copied()
        .filter(|contract| present.contains(*contract))
        .collect();
    let absent: Vec<&str> = OPTIONAL_OFFER_CONTRACTS
        .iter()
        .copied()
        .filter(|contract| !present.contains(*contract))
        .collect();
    let degraded = !absent.is_empty();
    json!({
        "plugin": "pi.radius",
        "optionalOffers": OPTIONAL_OFFER_CONTRACTS,
        "available": available,
        "absent": absent,
        "degraded": degraded,
        "activation": "ok",
    })
}

fn extract_present_contracts(args: &Value) -> BTreeSet<String> {
    args.get("presentOffers")
        .and_then(Value::as_array)
        .map_or_default(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
}

fn radius_capabilities(plugin: &PluginId) -> Vec<CapabilityDescriptor> {
    [
        "status",
        "optional_offers",
        "remote_login",
        "services_catalog",
        "machine_lifecycle",
        "gateway_models",
        "gateway_mcp",
        "forward_carrier",
        "billing_visibility",
    ]
    .into_iter()
    .map(|member| CapabilityDescriptor {
        plugin: plugin.clone(),
        contract: "pi.radius".to_owned(),
        version: 1,
        fingerprint: "radius-v1".to_owned(),
        kind: CapabilityKind::Method,
        member: member.to_owned(),
        grant_tick: None,
        schema: None,
    })
    .collect()
}

fn register_radius_callables(ctx: &mut RegisterServerCtx<'_>) -> Result<(), FacetError> {
    ctx.register_callable(Arc::new(FnServerCallable::new(
        "pi.radius",
        "status",
        false,
        |_call_ctx, _tx, args| {
            let present = extract_present_contracts(&args);
            Ok(json!({
                "plugin": "pi.radius",
                "version": env!("CARGO_PKG_VERSION"),
                "capabilities": ["account", "relay", "remote-login"],
                "optionalOffers": evaluate_optional_offers(&present),
            }))
        },
    )))?;
    ctx.register_callable(Arc::new(FnServerCallable::new(
        "pi.radius",
        "optional_offers",
        false,
        |_call_ctx, _tx, args| Ok(evaluate_optional_offers(&extract_present_contracts(&args))),
    )))?;
    ctx.register_callable(Arc::new(FnServerCallable::new(
        "pi.radius",
        "remote_login",
        false,
        |_call_ctx, _tx, _args| {
            Ok(json!({
                "plugin": "pi.radius",
                "provider": "radius",
                "routes": RADIUS_ROUTES,
            }))
        },
    )))?;
    for (member, facet) in [
        ("services_catalog", "catalog"),
        ("machine_lifecycle", "machine"),
        ("gateway_models", "providers"),
        ("gateway_mcp", "mcp"),
        ("forward_carrier", "forward"),
        ("billing_visibility", "billing"),
    ] {
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.radius",
            member,
            false,
            move |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.radius",
                    "serviceFacet": facet,
                    "failClosed": true,
                }))
            },
        )))?;
    }
    Ok(())
}

impl BuiltInServerRuntimeFacet for RadiusServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Radius".to_owned(),
            description: "Sign the installation in to Radius: account binding, remote relay, and remote browser sign-in with optional service offers".to_owned(),
            icon: Some("cloud".to_owned()),
            requires: vec![
                self.auth_dep.clone(),
                self.secrets_dep.clone(),
                self.sign_in_dep.clone(),
            ],
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        for &(kind_name, title) in RADIUS_KINDS {
            ctx.register_kind(KindRegistration {
                kind_name: kind_name.to_owned(),
                title: title.to_owned(),
            })?;
        }
        let contracts = radius_capabilities(&self.id);
        for cap in &contracts {
            ctx.register_capability(cap.clone())?;
        }
        register_radius_callables(ctx)?;
        for &registry in RADIUS_REGISTRIES {
            ctx.register_registry(registry)?;
        }
        Ok(Offers {
            contracts,
            routes: RADIUS_ROUTES.iter().map(|r| (*r).to_owned()).collect(),
            registries: RADIUS_REGISTRIES.iter().map(|r| (*r).to_owned()).collect(),
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.radius").ok()?;
    let auth_dep = PluginId::try_from("pi.auth").ok()?;
    let secrets_dep = PluginId::try_from("pi.secrets").ok()?;
    let sign_in_dep = PluginId::try_from("pi.sign-in").ok()?;
    Some(Box::new(RadiusServerFacet {
        id,
        auth_dep,
        secrets_dep,
        sign_in_dep,
    }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

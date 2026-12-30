use crate::BuiltinPluginDescriptor;
use crate::runtime::{BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, RegisterServerCtx};
use roam_core::PluginId;
use roam_core::plugin::FacetError;
use roam_core::ports::plugins::{
    CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin,
};
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use std::sync::{Arc, RwLock};

pub const HOSTS_MAX: usize = 32;
const HOST_NAME_MAX_BYTES: usize = 260;

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "public-address",
        id: "pi.public-address",
        title: "Public address",
        version: env!("CARGO_PKG_VERSION"),
    }
}

#[derive(Clone, Debug, Default)]
pub struct PublicAddressStore {
    hosts: Vec<String>,
}

impl PublicAddressStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn hosts(&self) -> &[String] {
        &self.hosts
    }

    pub fn public_origin(&self) -> Option<String> {
        self.hosts.first().map(|first| format!("https://{first}"))
    }

    pub fn others(&self, router_hosts: &[String]) -> Vec<String> {
        let mut out: Vec<String> = router_hosts
            .iter()
            .filter(|host| !self.hosts.iter().any(|own| own == *host))
            .cloned()
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Applies `remove` first, then appends deduplicated canonical entries from `add`.
    pub fn change(&mut self, add: &[String], remove: &[String], plugin: &PluginId) -> Result<Vec<String>, FacetError> {
        for each in add {
            if !is_canonical_public_host(each) {
                return Err(FacetError::ManifestInvalid {
                    plugin: Some(plugin.clone()),
                    reason: format!("public-address: {each:?} is not a canonical browser Host name"),
                });
            }
        }
        let mut next: Vec<String> = self
            .hosts
            .iter()
            .filter(|existing| !remove.iter().any(|r| r == *existing))
            .cloned()
            .collect();
        for candidate in add {
            if !next.iter().any(|h| h == candidate) {
                next.push(candidate.clone());
            }
        }
        if next.len() > HOSTS_MAX {
            return Err(FacetError::ManifestInvalid {
                plugin: Some(plugin.clone()),
                reason: format!("public-address: at most {HOSTS_MAX} host names"),
            });
        }
        self.hosts = next.clone();
        Ok(next)
    }
}

fn is_canonical_public_host(raw: &str) -> bool {
    if raw.is_empty()
        || raw.len() > HOST_NAME_MAX_BYTES
        || raw.bytes().any(|b| b <= 0x20 || b == 0x7f || !b.is_ascii())
        || raw.contains(['/', '?', '#', '@', '[', ']', '\\'])
    {
        return false;
    }
    let Some(host) = split_canonical_host_and_port(raw) else {
        return false;
    };
    is_valid_public_hostname(host)
}

fn split_canonical_host_and_port(raw: &str) -> Option<&str> {
    let Some((host, port)) = raw.split_once(':') else {
        return Some(raw);
    };
    if port.is_empty() || port.starts_with('0') || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = port.parse::<u16>().ok()?;
    (num != 0 && num != 443).then_some(host)
}

fn is_valid_public_hostname(host: &str) -> bool {
    if host.is_empty() || host.ends_with('.') || !host.split('.').all(is_valid_label) {
        return false;
    }
    if host == "localhost" || host.ends_with(".localhost") {
        return false;
    }
    !host
        .parse::<Ipv4Addr>()
        .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

fn is_valid_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    let (Some(&first), Some(&last)) = (bytes.first(), bytes.last()) else {
        return false;
    };
    is_lower_alnum(first) && is_lower_alnum(last) && bytes.iter().all(|&b| is_lower_alnum(b) || b == b'-')
}

fn is_lower_alnum(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

fn parse_string_list(args: &Value, field: &str, plugin: &PluginId) -> Result<Vec<String>, FacetError> {
    let Some(val) = args.get(field) else {
        return Ok(Vec::new());
    };
    let Some(arr) = val.as_array() else {
        return Err(FacetError::ManifestInvalid {
            plugin: Some(plugin.clone()),
            reason: format!("public-address: `{field}` must be an array of strings"),
        });
    };
    arr.iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| FacetError::ManifestInvalid {
                    plugin: Some(plugin.clone()),
                    reason: format!("public-address: `{field}` entries must be strings"),
                })
        })
        .collect()
}

fn build_capabilities(plugin: &PluginId) -> Vec<CapabilityDescriptor> {
    [("hosts", "read"), ("others", "read"), ("change", "edit")]
        .into_iter()
        .map(|(member, tick)| CapabilityDescriptor {
            plugin: plugin.clone(),
            contract: "pi.public-address".to_owned(),
            version: 2,
            fingerprint: "public-address-v2".to_owned(),
            kind: CapabilityKind::Method,
            member: member.to_owned(),
            grant_tick: Some(tick.to_owned()),
            schema: None,
        })
        .collect()
}

fn make_hosts_callable(store: Arc<RwLock<PublicAddressStore>>) -> Arc<FnServerCallable> {
    Arc::new(FnServerCallable::new(
        "pi.public-address",
        "hosts",
        false,
        move |_call_ctx, _tx, _args| {
            let guard = store.read().map_err(|_| FacetError::TxError {
                message: "public-address store lock poisoned".to_owned(),
            })?;
            Ok(json!({ "hosts": guard.hosts(), "origin": guard.public_origin() }))
        },
    ))
}

fn make_others_callable(store: Arc<RwLock<PublicAddressStore>>, plugin: PluginId) -> Arc<FnServerCallable> {
    Arc::new(FnServerCallable::new(
        "pi.public-address",
        "others",
        false,
        move |_call_ctx, _tx, args| {
            let router_hosts = parse_string_list(&args, "router_hosts", &plugin)?;
            let guard = store.read().map_err(|_| FacetError::TxError {
                message: "public-address store lock poisoned".to_owned(),
            })?;
            Ok(json!({ "others": guard.others(&router_hosts) }))
        },
    ))
}

fn make_change_callable(store: Arc<RwLock<PublicAddressStore>>, plugin: PluginId) -> Arc<FnServerCallable> {
    Arc::new(FnServerCallable::new(
        "pi.public-address",
        "change",
        true,
        move |_call_ctx, _tx, args| {
            let add = parse_string_list(&args, "add", &plugin)?;
            let remove = parse_string_list(&args, "remove", &plugin)?;
            let mut guard = store.write().map_err(|_| FacetError::TxError {
                message: "public-address store lock poisoned".to_owned(),
            })?;
            let hosts = guard.change(&add, &remove, &plugin)?;
            Ok(json!({ "hosts": hosts, "origin": guard.public_origin() }))
        },
    ))
}

struct PublicAddressServerFacet {
    id: PluginId,
    store: Arc<RwLock<PublicAddressStore>>,
}

impl BuiltInServerRuntimeFacet for PublicAddressServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Public address".to_owned(),
            description:
                "The host names this Pi answers on besides localhost, such as behind a reverse proxy or tunnel."
                    .to_owned(),
            icon: Some("public".to_owned()),
            requires: Vec::new(),
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        let contracts = build_capabilities(&self.id);
        for cap in &contracts {
            ctx.register_capability(cap.clone())?;
        }
        ctx.register_registry("public-address")?;
        ctx.register_callable(make_hosts_callable(Arc::clone(&self.store)))?;
        ctx.register_callable(make_others_callable(Arc::clone(&self.store), self.id.clone()))?;
        ctx.register_callable(make_change_callable(Arc::clone(&self.store), self.id.clone()))?;
        Ok(Offers {
            contracts,
            routes: Vec::new(),
            registries: vec!["public-address".to_owned()],
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.public-address").ok()?;
    Some(Box::new(PublicAddressServerFacet {
        id,
        store: Arc::new(RwLock::new(PublicAddressStore::new())),
    }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

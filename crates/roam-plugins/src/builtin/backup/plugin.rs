use crate::BuiltinPluginDescriptor;
use crate::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, FnServerCallable, KindRegistration, RegisterServerCtx,
};
use roam_core::id::PluginId;
use roam_core::plugin::FacetError;
use roam_core::ports::{CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin};
use serde_json::json;
use std::sync::Arc;

const BACKUP_ROUTES: &[&str] = &[
    "GET /_ultron-roam/backup/status",
    "GET /_ultron-roam/backup/targets",
    "POST /_ultron-roam/backup/targets",
    "POST /_ultron-roam/backup/run",
    "GET /_ultron-roam/backup/devices",
    "GET /_ultron-roam/backup/devices/download",
    "POST /_ultron-roam/backup/restore/preview",
    "POST /_ultron-roam/backup/restore/apply",
];

const BACKUP_REGISTRIES: &[&str] = &["backup.targets", "backup.carry_over"];

pub fn descriptor() -> BuiltinPluginDescriptor {
    BuiltinPluginDescriptor {
        slug: "backup",
        id: "pi.backup",
        title: "Backup",
        version: env!("CARGO_PKG_VERSION"),
    }
}

struct BackupServerFacet {
    id: PluginId,
    secrets_dep: PluginId,
    sessions_dep: PluginId,
    environments_dep: PluginId,
}

impl BuiltInServerRuntimeFacet for BackupServerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            title: "Backup".to_owned(),
            description: "Backup targets, snapshot barrier, manifest verification, and staged restore with carry-over"
                .to_owned(),
            icon: Some("cloud".to_owned()),
            requires: vec![
                self.secrets_dep.clone(),
                self.sessions_dep.clone(),
                self.environments_dep.clone(),
            ],
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        ctx.register_kind(KindRegistration {
            kind_name: "pi.backup.target".to_owned(),
            title: "Backup Target".to_owned(),
        })?;
        ctx.register_kind(KindRegistration {
            kind_name: "pi.backup.restore-carry-over".to_owned(),
            title: "Restore Carry-Over".to_owned(),
        })?;
        let cap = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: "pi.backup".to_owned(),
            version: 1,
            fingerprint: "backup-v1".to_owned(),
            kind: CapabilityKind::Method,
            member: "status".to_owned(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(cap.clone())?;
        ctx.register_callable(Arc::new(FnServerCallable::new(
            "pi.backup",
            "status",
            false,
            |_call_ctx, _tx, _args| {
                Ok(json!({
                    "plugin": "pi.backup",
                    "version": env!("CARGO_PKG_VERSION"),
                    "routes": BACKUP_ROUTES,
                    "carryOverHooks": ["device-identity", "radius-link", "local-overrides"],
                }))
            },
        )))?;
        for &registry in BACKUP_REGISTRIES {
            ctx.register_registry(registry)?;
        }
        Ok(Offers {
            contracts: vec![cap],
            routes: BACKUP_ROUTES.iter().map(|r| (*r).to_owned()).collect(),
            registries: BACKUP_REGISTRIES.iter().map(|r| (*r).to_owned()).collect(),
        })
    }
}

pub fn server_facet() -> Option<Box<dyn BuiltInServerRuntimeFacet>> {
    let id = PluginId::try_from("pi.backup").ok()?;
    let secrets_dep = PluginId::try_from("pi.secrets").ok()?;
    let sessions_dep = PluginId::try_from("pi.sessions").ok()?;
    let environments_dep = PluginId::try_from("pi.environments").ok()?;
    Some(Box::new(BackupServerFacet {
        id,
        secrets_dep,
        sessions_dep,
        environments_dep,
    }))
}

pub fn worker_facet() -> Option<Box<dyn BuiltInWorkerRuntimeFacet>> {
    None
}

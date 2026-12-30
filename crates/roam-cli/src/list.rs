//! Read-only instance inventory (`list [--json]`) with running-state probing without initializing absent instances.

use crate::paths::{
    InstanceSelector, PathEnv, PathError, PosixLocalSocketEndpoint, resolve_family_roots, resolve_instance_paths,
};
use crate::status::{InstanceRunState, query_status_with_timeout};
use crate::trust::{PosixConfigTrustWalker, user_trust_policy, verify_private_dir_0700};
use roam_core::PiName;
use roam_core::ports::security::{LocalSocketEndpoint, TrustRole};
use rustix::fs::lstat;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

pub const LIST_SCHEMA_VERSION: u32 = 1;
const LIST_STATUS_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceTrustStatus {
    Ready,
    Uninitialized,
    Untrusted,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedInstance {
    pub name: String,
    pub status: InstanceTrustStatus,
    pub initialized: bool,
    pub config_exists: bool,
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub socket_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_socket_link: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub run_state: InstanceRunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub version_mismatch: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListInventory {
    pub v: u32,
    pub instances: Vec<ListedInstance>,
}

/// Scans existing named instances under `<data_root>/instances` in strictly read-only mode.
///
/// Refuses hostile symlink ancestors on the family roots; never creates any directory or config file.
pub fn list_instances(env: &PathEnv) -> Result<ListInventory, PathError> {
    let family = resolve_family_roots(env)?;
    let data_instances_root = family.data.join("instances");
    let config_instances_root = family.config.join("instances");

    let walker = PosixConfigTrustWalker::for_user(env.private_group);
    let policy = user_trust_policy(env.uid);

    let data_walk = walker.walk_existing_ancestors(&data_instances_root, &policy, TrustRole::Listing)?;
    let _config_walk = walker.walk_existing_ancestors(&config_instances_root, &policy, TrustRole::Listing)?;

    if !data_walk.exists {
        return Ok(ListInventory {
            v: LIST_SCHEMA_VERSION,
            instances: Vec::new(),
        });
    }

    let entries = std::fs::read_dir(&data_walk.resolved_path).map_err(|err| PathError::InvalidPath {
        path: data_walk.resolved_path.clone(),
        reason: format!("cannot list instances ({err})"),
    })?;

    let mut names: Vec<PiName> = Vec::new();
    for entry_res in entries {
        let entry = entry_res.map_err(|err| PathError::InvalidPath {
            path: data_walk.resolved_path.clone(),
            reason: format!("cannot read instance entry ({err})"),
        })?;
        let Some(name_str) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if let Ok(pi_name) = PiName::from_str(&name_str) {
            names.push(pi_name);
        }
    }
    names.sort();

    let mut instances = Vec::with_capacity(names.len());
    for name in names {
        let entry_path = data_walk.resolved_path.join(name.as_str());
        if let Some(listed) = inspect_named_instance(&name, &entry_path, env, &walker, &policy)? {
            instances.push(listed);
        }
    }

    Ok(ListInventory {
        v: LIST_SCHEMA_VERSION,
        instances,
    })
}

fn inspect_named_instance(
    name: &PiName,
    entry_path: &Path,
    env: &PathEnv,
    walker: &PosixConfigTrustWalker,
    policy: &roam_core::ports::security::ConfigTrustPolicy,
) -> Result<Option<ListedInstance>, PathError> {
    let st = match lstat(entry_path) {
        Ok(st) => st,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(err) => {
            return Err(PathError::InvalidPath {
                path: entry_path.to_path_buf(),
                reason: format!("lstat failed ({err})"),
            });
        }
    };
    let ft = st.st_mode & 0o170000;
    let is_dir = ft == 0o040000;
    let is_symlink = ft == 0o120000;
    if !is_dir && !is_symlink {
        return Ok(None);
    }

    let paths = resolve_instance_paths(&InstanceSelector::Named(name.clone()), env)?;
    let mut errors: Vec<String> = Vec::new();

    if is_symlink {
        errors.push(format!("data directory {} must not be a symlink", entry_path.display()));
    } else if let Err(err) = verify_private_dir_0700(&paths.data_dir, env.uid, env.private_group) {
        errors.push(err.to_string());
    }

    let config_exists = match walker.walk_existing_ancestors(&paths.config_dir, policy, TrustRole::Listing) {
        Ok(walk) => walk.exists,
        Err(err) => {
            errors.push(err.to_string());
            false
        }
    };

    let endpoint = PosixLocalSocketEndpoint::from_instance_paths(&paths, env);
    if endpoint.config().needs_short_link()
        && let Err(err) = endpoint.inspect_short_link()
    {
        errors.push(err.message);
    }

    let initialized = is_dir && (paths.data_dir.join("server").is_dir() || paths.socket_path.exists());
    let status = if !errors.is_empty() {
        InstanceTrustStatus::Untrusted
    } else if initialized {
        InstanceTrustStatus::Ready
    } else {
        InstanceTrustStatus::Uninitialized
    };
    let error = if errors.is_empty() {
        None
    } else {
        Some(errors.join("; "))
    };

    let (run_state, pid, port, epoch, version, version_mismatch) =
        if status != InstanceTrustStatus::Untrusted && paths.socket_path.exists() {
            match query_status_with_timeout(&paths, env, LIST_STATUS_TIMEOUT) {
                Ok(report) => (
                    report.state,
                    report.pid,
                    report.port,
                    report.epoch,
                    report.version,
                    report.version_mismatch,
                ),
                Err(_) => (InstanceRunState::Stopped, None, None, None, None, false),
            }
        } else {
            (InstanceRunState::Stopped, None, None, None, None, false)
        };

    Ok(Some(ListedInstance {
        name: name.as_str().to_owned(),
        status,
        initialized,
        config_exists,
        data_dir: paths.data_dir,
        config_dir: paths.config_dir,
        socket_path: paths.socket_path,
        short_socket_link: paths.short_socket_link,
        error,
        run_state,
        pid,
        port,
        epoch,
        version,
        version_mismatch,
    }))
}

//! Resume-time format check: every versioned session value Ultron owns must be readable by this build.

use crate::storage_port::{SessionStoragePort, ns};

/// Check every versioned session document and `ultron.module/*` entry for unknown format versions.
pub fn assert_session_formats_readable(storage: &dyn SessionStoragePort) -> Result<(), String> {
    for document in ns::VERSIONED {
        let value = storage
            .value(document.namespace, document.key)
            .map_err(|err| err.to_string())?;
        kernel_apis::store::read_versioned(&document.address(), value, document.version_field)?;
    }
    for stored in storage.scan_values(ns::MODULE, "").map_err(|err| err.to_string())? {
        kernel_apis::store::read_versioned(
            &format!("{}/{}", ns::MODULE, stored.key),
            Some(stored.value),
            ns::module_version_field(&stored.key),
        )?;
    }
    Ok(())
}

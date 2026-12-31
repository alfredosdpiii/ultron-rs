use crate::vault::backend::{VaultBackend, VaultBackendKind, VaultHealthState};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use roam_core::id::ThingId;
use roam_core::vault::{SecretKey, VaultError, VaultErrorCode};
use std::collections::BTreeMap;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use zeroize::{Zeroize, Zeroizing};

const KEYCHAIN_SERVICE: &str = "ultron.roam.secrets";

/// Safe, zero-`unsafe` abstraction over an OS keyring daemon or deterministic test custodian.
pub trait KeychainDriver: Send + Sync {
    fn probe(&self) -> Result<(), VaultError>;
    fn store(&self, service: &str, account: &str, secret_b64: &str) -> Result<(), VaultError>;
    fn load(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, VaultError>;
    fn delete(&self, service: &str, account: &str) -> Result<(), VaultError>;
}

/// Zero-`unsafe` OS keychain adapter using `secret-tool` (Linux Secret Service) or `security` (macOS).
/// Cleanly reports `Unavailable` when the CLI or keyring daemon is absent, leaving file vault authoritative.
#[derive(Clone, Debug, Default)]
pub struct SystemKeychainDriver;

#[cfg(target_os = "linux")]
fn sys_probe() -> Result<(), VaultError> {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        return Err(VaultError::new(
            VaultErrorCode::Unavailable,
            "OS Secret Service D-Bus session is unavailable",
        ));
    }
    let output = Command::new("secret-tool")
        .args(["lookup", "service", KEYCHAIN_SERVICE, "account", "__probe__"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|_| VaultError::new(VaultErrorCode::Unavailable, "secret-tool CLI unavailable"))?;
    if output.status.success() || output.status.code() == Some(1) {
        return Ok(());
    }
    Err(VaultError::new(
        VaultErrorCode::Unavailable,
        "OS Secret Service daemon is unavailable",
    ))
}

#[cfg(target_os = "macos")]
fn sys_probe() -> Result<(), VaultError> {
    let status = Command::new("security")
        .arg("default-keychain")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| VaultError::new(VaultErrorCode::Unavailable, "macOS security CLI unavailable"))?;
    if status.success() {
        Ok(())
    } else {
        Err(VaultError::new(
            VaultErrorCode::Unavailable,
            "macOS default keychain unavailable",
        ))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sys_probe() -> Result<(), VaultError> {
    Err(VaultError::new(
        VaultErrorCode::Unavailable,
        "OS keychain unsupported on this platform",
    ))
}

#[cfg(target_os = "linux")]
fn sys_store(service: &str, account: &str, secret_b64: &str) -> Result<(), VaultError> {
    let mut child = Command::new("secret-tool")
        .args([
            "store",
            "--label",
            "Ultron Roam Vault Key",
            "service",
            service,
            "account",
            account,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| VaultError::new(VaultErrorCode::Unavailable, "secret-tool CLI unavailable"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(secret_b64.as_bytes())
            .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to write key to secret-tool stdin"))?;
    }
    let status = child
        .wait()
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "secret-tool wait failed"))?;
    if status.success() {
        Ok(())
    } else {
        Err(VaultError::new(
            VaultErrorCode::Unavailable,
            "secret-tool failed to store key",
        ))
    }
}

#[cfg(target_os = "macos")]
fn sys_store(service: &str, account: &str, secret_b64: &str) -> Result<(), VaultError> {
    let status = Command::new("security")
        .args([
            "add-generic-password",
            "-U",
            "-s",
            service,
            "-a",
            account,
            "-w",
            secret_b64,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| VaultError::new(VaultErrorCode::Unavailable, "macOS security CLI unavailable"))?;
    if status.success() {
        Ok(())
    } else {
        Err(VaultError::new(
            VaultErrorCode::VaultFailed,
            "failed to store key in macOS Keychain",
        ))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sys_store(_service: &str, _account: &str, _secret_b64: &str) -> Result<(), VaultError> {
    Err(VaultError::new(
        VaultErrorCode::Unavailable,
        "OS keychain unsupported on this platform",
    ))
}

#[cfg(target_os = "linux")]
fn sys_load(service: &str, account: &str) -> Result<Option<Zeroizing<String>>, VaultError> {
    let output = Command::new("secret-tool")
        .args(["lookup", "service", service, "account", account])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| VaultError::new(VaultErrorCode::Unavailable, "secret-tool CLI unavailable"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| VaultError::new(VaultErrorCode::AccessDenied, "keychain returned non-UTF-8 key"))?;
    let trimmed = text.trim().to_owned();
    Ok((!trimmed.is_empty()).then(|| Zeroizing::new(trimmed)))
}

#[cfg(target_os = "macos")]
fn sys_load(service: &str, account: &str) -> Result<Option<Zeroizing<String>>, VaultError> {
    let output = Command::new("security")
        .args(["find-generic-password", "-w", "-s", service, "-a", account])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| VaultError::new(VaultErrorCode::Unavailable, "macOS security CLI unavailable"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| VaultError::new(VaultErrorCode::AccessDenied, "keychain returned non-UTF-8 key"))?;
    let trimmed = text.trim().to_owned();
    Ok((!trimmed.is_empty()).then(|| Zeroizing::new(trimmed)))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sys_load(_service: &str, _account: &str) -> Result<Option<Zeroizing<String>>, VaultError> {
    Err(VaultError::new(
        VaultErrorCode::Unavailable,
        "OS keychain unsupported on this platform",
    ))
}

#[cfg(target_os = "linux")]
fn sys_delete(service: &str, account: &str) -> Result<(), VaultError> {
    let status = Command::new("secret-tool")
        .args(["clear", "service", service, "account", account])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| VaultError::new(VaultErrorCode::Unavailable, "secret-tool CLI unavailable"))?;
    let _ = status.success();
    Ok(())
}

#[cfg(target_os = "macos")]
fn sys_delete(service: &str, account: &str) -> Result<(), VaultError> {
    let status = Command::new("security")
        .args(["delete-generic-password", "-s", service, "-a", account])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| VaultError::new(VaultErrorCode::Unavailable, "macOS security CLI unavailable"))?;
    let _ = status.success();
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sys_delete(_service: &str, _account: &str) -> Result<(), VaultError> {
    Err(VaultError::new(
        VaultErrorCode::Unavailable,
        "OS keychain unsupported on this platform",
    ))
}

impl KeychainDriver for SystemKeychainDriver {
    fn probe(&self) -> Result<(), VaultError> {
        sys_probe()
    }

    fn store(&self, service: &str, account: &str, secret_b64: &str) -> Result<(), VaultError> {
        self.probe()?;
        sys_store(service, account, secret_b64)
    }

    fn load(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, VaultError> {
        self.probe()?;
        sys_load(service, account)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), VaultError> {
        self.probe()?;
        sys_delete(service, account)
    }
}

/// Deterministic in-memory custodian for testing OS keychain migration, unavailability, and fuzzing.
#[derive(Debug)]
pub struct InMemoryKeychainDriver {
    available: AtomicBool,
    entries: Mutex<BTreeMap<(String, String), Zeroizing<String>>>,
}

impl InMemoryKeychainDriver {
    pub fn new(available: bool) -> Self {
        Self {
            available: AtomicBool::new(available),
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn set_available(&self, available: bool) {
        self.available.store(available, Ordering::SeqCst);
    }

    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::SeqCst)
    }
}

impl KeychainDriver for InMemoryKeychainDriver {
    fn probe(&self) -> Result<(), VaultError> {
        if self.available.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(VaultError::new(
                VaultErrorCode::Unavailable,
                "OS keychain backend is unavailable",
            ))
        }
    }

    fn store(&self, service: &str, account: &str, secret_b64: &str) -> Result<(), VaultError> {
        self.probe()?;
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "keychain mutex poisoned"))?;
        guard.insert(
            (service.to_owned(), account.to_owned()),
            Zeroizing::new(secret_b64.to_owned()),
        );
        Ok(())
    }

    fn load(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, VaultError> {
        self.probe()?;
        let guard = self
            .entries
            .lock()
            .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "keychain mutex poisoned"))?;
        Ok(guard.get(&(service.to_owned(), account.to_owned())).cloned())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), VaultError> {
        self.probe()?;
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "keychain mutex poisoned"))?;
        guard.remove(&(service.to_owned(), account.to_owned()));
        Ok(())
    }
}

/// Pluggable OS Keychain `VaultBackend` backed by either `SystemKeychainDriver` or a mock driver.
pub struct OsKeychainBackend {
    service: String,
    driver: Arc<dyn KeychainDriver>,
}

impl OsKeychainBackend {
    pub fn system() -> Self {
        Self::with_driver(Arc::new(SystemKeychainDriver))
    }

    pub fn with_driver(driver: Arc<dyn KeychainDriver>) -> Self {
        Self {
            service: KEYCHAIN_SERVICE.to_owned(),
            driver,
        }
    }

    pub fn remove_key(&self, vault: &ThingId) -> Result<(), VaultError> {
        self.driver.delete(&self.service, vault.as_str())
    }
}

impl VaultBackend for OsKeychainBackend {
    fn kind(&self) -> VaultBackendKind {
        VaultBackendKind::OsKeychain
    }

    fn provision_key(&self, vault: &ThingId) -> Result<String, VaultError> {
        self.driver.probe()?;
        if let Some(existing_b64) = self.driver.load(&self.service, vault.as_str())? {
            let existing = decode_key_b64(&existing_b64)?;
            return Ok(existing.fingerprint());
        }
        let fresh = SecretKey::generate()?;
        let mut encoded = STANDARD.encode(fresh.as_bytes());
        let res = self.driver.store(&self.service, vault.as_str(), &encoded);
        encoded.zeroize();
        res?;
        Ok(fresh.fingerprint())
    }

    fn load_key(&self, vault: &ThingId, expected_fingerprint: &str) -> Result<SecretKey, VaultError> {
        let Some(encoded) = self.driver.load(&self.service, vault.as_str())? else {
            return Err(VaultError::new(
                VaultErrorCode::KeyMissing,
                "vault key not found in OS keychain",
            ));
        };
        let key = decode_key_b64(&encoded)?;
        if key.fingerprint() != expected_fingerprint {
            return Err(VaultError::new(
                VaultErrorCode::KeyMissing,
                "OS keychain key fingerprint does not match registered fingerprint",
            ));
        }
        Ok(key)
    }

    fn health(&self, vault: Option<&ThingId>, expected_fingerprint: Option<&str>) -> VaultHealthState {
        if self.driver.probe().is_err() {
            return VaultHealthState::Unavailable;
        }
        let Some(vault_id) = vault else {
            return VaultHealthState::Ready;
        };
        match self.driver.load(&self.service, vault_id.as_str()) {
            Ok(Some(encoded)) => match decode_key_b64(&encoded) {
                Ok(key) => match expected_fingerprint {
                    Some(fp) if key.fingerprint() != fp => VaultHealthState::KeyMissing,
                    _ => VaultHealthState::Ready,
                },
                Err(_) => VaultHealthState::Unavailable,
            },
            Ok(None) => VaultHealthState::KeyMissing,
            Err(_) => VaultHealthState::Unavailable,
        }
    }
}

fn decode_key_b64(encoded: &str) -> Result<SecretKey, VaultError> {
    let mut raw = STANDARD
        .decode(encoded.as_bytes())
        .map_err(|_| VaultError::new(VaultErrorCode::AccessDenied, "corrupted keychain key encoding"))?;
    let key = SecretKey::from_slice(&raw);
    raw.zeroize();
    key
}

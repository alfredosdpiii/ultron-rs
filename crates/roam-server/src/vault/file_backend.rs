use crate::vault::backend::{VaultBackend, VaultBackendKind, VaultHealthState};
use roam_core::id::ThingId;
use roam_core::vault::{SECRET_KEY_BYTES, SecretKey, VaultError, VaultErrorCode, vault_sha256_hex};
use rustix::fs::{Mode, chmod, lstat, rename, unlink};
use rustix::process::getuid;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use zeroize::Zeroize;

const KEY_FILE_NAME: &str = "key";
const KEY_FILE_HEADER: [u8; 5] = [0x50, 0x34, 0x53, 0x4b, 1];
const KEY_FILE_BYTES: usize = KEY_FILE_HEADER.len() + SECRET_KEY_BYTES;
const STAGED_FILE_PREFIX: &str = ".key-";
const STAGED_FOLDER_SUFFIX: &str = ".tmp-";
const S_IFMT: u32 = 0o170_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFREG: u32 = 0o100_000;

/// Built-in file vault custodian storing keys beside `data_dir` with strict POSIX `0o700`/`0o600` checks.
#[derive(Clone, Debug)]
pub struct FileVaultBackend {
    data_dir: PathBuf,
}

impl FileVaultBackend {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Key path beside `data_dir` and outside its backups:
    /// `<parent(data_dir)>/.<basename(data_dir)>.secrets-key-<sha256(vault)>/key`.
    pub fn key_path(&self, vault: &ThingId) -> PathBuf {
        let scope = vault_sha256_hex(vault.as_str().as_bytes());
        let parent = self.data_dir.parent().unwrap_or_else(|| Path::new("."));
        let base = self.data_dir.file_name().and_then(|n| n.to_str()).unwrap_or("roam");
        parent.join(format!(".{base}.secrets-key-{scope}")).join(KEY_FILE_NAME)
    }

    /// Durably writes a recovery key after verifying its fingerprint matches `expected_fingerprint`.
    /// Never overwrites an existing different key.
    pub fn restore_key(&self, vault: &ThingId, expected_fingerprint: &str, key: &SecretKey) -> Result<(), VaultError> {
        if key.fingerprint() != expected_fingerprint {
            return Err(VaultError::new(
                VaultErrorCode::RecoveryKeyWrong,
                "recovery key fingerprint does not match vault",
            ));
        }
        let path = self.key_path(vault);
        if lstat(&path).is_ok() {
            let existing = read_verified_key(&path)?;
            if existing.fingerprint() == expected_fingerprint {
                return Ok(());
            }
            return Err(VaultError::new(
                VaultErrorCode::KeyMissing,
                "existing key file has a different fingerprint and will not be overwritten",
            ));
        }
        self.clear_temporaries(vault)?;
        let written_fp = write_key_if_absent(&path, key)?;
        if written_fp != expected_fingerprint {
            return Err(VaultError::new(
                VaultErrorCode::KeyMissing,
                "restored key fingerprint did not match expected vault fingerprint",
            ));
        }
        Ok(())
    }

    /// Durably removes a vault's key file, its staged temporaries, and its directory if empty.
    pub fn remove_key(&self, vault: &ThingId) -> Result<(), VaultError> {
        let path = self.key_path(vault);
        let Some(dir) = path.parent() else {
            return Err(VaultError::new(VaultErrorCode::VaultFailed, "invalid key path"));
        };
        if let Ok(stat) = lstat(dir) {
            if (stat.st_mode & S_IFMT) != S_IFDIR {
                return Err(VaultError::new(
                    VaultErrorCode::PermissionsChanged,
                    "vault key directory was replaced with a non-directory or symlink",
                ));
            }
            unlink_if_present(&path);
            self.clear_temporaries(vault)?;
            remove_dir_if_empty(dir)?;
        } else {
            self.clear_temporaries(vault)?;
        }
        Ok(())
    }

    /// Removes staged key files (`.key-<12hex>`) and staged sibling dirs (`<dir>.tmp-<6alnum>`).
    pub fn clear_temporaries(&self, vault: &ThingId) -> Result<(), VaultError> {
        let path = self.key_path(vault);
        let Some(dir) = path.parent() else {
            return Ok(());
        };
        if let Some(parent) = dir.parent() {
            clear_staged_sibling_dirs(parent, dir);
        }
        if let Ok(stat) = lstat(dir)
            && (stat.st_mode & S_IFMT) == S_IFDIR
            && let Ok(entries) = fs::read_dir(dir)
        {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if is_staged_key_file(&name.to_string_lossy())
                    && let Ok(st) = lstat(entry.path())
                    && (st.st_mode & S_IFMT) == S_IFREG
                {
                    unlink_if_present(&entry.path());
                }
            }
        }
        Ok(())
    }
}

impl VaultBackend for FileVaultBackend {
    fn kind(&self) -> VaultBackendKind {
        VaultBackendKind::File
    }

    fn provision_key(&self, vault: &ThingId) -> Result<String, VaultError> {
        let path = self.key_path(vault);
        if lstat(&path).is_ok() {
            let existing = read_verified_key(&path)?;
            return Ok(existing.fingerprint());
        }
        let fresh = SecretKey::generate()?;
        write_key_if_absent(&path, &fresh)
    }

    fn load_key(&self, vault: &ThingId, expected_fingerprint: &str) -> Result<SecretKey, VaultError> {
        let path = self.key_path(vault);
        let key = read_verified_key(&path)?;
        if key.fingerprint() != expected_fingerprint {
            return Err(VaultError::new(
                VaultErrorCode::KeyMissing,
                "loaded vault key fingerprint does not match registered fingerprint",
            ));
        }
        Ok(key)
    }

    fn health(&self, vault: Option<&ThingId>, expected_fingerprint: Option<&str>) -> VaultHealthState {
        let Some(vault_id) = vault else {
            return VaultHealthState::Ready;
        };
        let path = self.key_path(vault_id);
        match read_verified_key(&path) {
            Ok(key) => match expected_fingerprint {
                Some(fp) if key.fingerprint() != fp => VaultHealthState::KeyMissing,
                _ => VaultHealthState::Ready,
            },
            Err(err) => match err.code {
                VaultErrorCode::PermissionsChanged => VaultHealthState::PermissionsChanged,
                VaultErrorCode::KeyMissing => VaultHealthState::KeyMissing,
                _ => VaultHealthState::Unavailable,
            },
        }
    }

    fn supports_recovery_key(&self) -> bool {
        true
    }
}

fn check_posix_dir(dir: &Path) -> Result<(), VaultError> {
    let stat = lstat(dir).map_err(|_| VaultError::new(VaultErrorCode::KeyMissing, "vault key directory is missing"))?;
    if (stat.st_mode & S_IFMT) != S_IFDIR {
        return Err(VaultError::new(
            VaultErrorCode::PermissionsChanged,
            "vault key directory is not a regular directory",
        ));
    }
    if stat.st_uid != getuid().as_raw() {
        return Err(VaultError::new(
            VaultErrorCode::PermissionsChanged,
            "vault key directory owner changed",
        ));
    }
    let mode = stat.st_mode & 0o777;
    if mode != 0o700 {
        return Err(VaultError::new(
            VaultErrorCode::PermissionsChanged,
            format!("vault key directory mode {mode:o} must be 700"),
        ));
    }
    Ok(())
}

fn check_posix_file(path: &Path) -> Result<(), VaultError> {
    let stat = lstat(path).map_err(|_| VaultError::new(VaultErrorCode::KeyMissing, "vault key file is missing"))?;
    if (stat.st_mode & S_IFMT) != S_IFREG {
        return Err(VaultError::new(
            VaultErrorCode::PermissionsChanged,
            "vault key file is not a regular file",
        ));
    }
    if stat.st_uid != getuid().as_raw() {
        return Err(VaultError::new(
            VaultErrorCode::PermissionsChanged,
            "vault key file owner changed",
        ));
    }
    let mode = stat.st_mode & 0o777;
    if mode != 0o600 && mode != 0o400 {
        return Err(VaultError::new(
            VaultErrorCode::PermissionsChanged,
            format!("vault key file mode {mode:o} must be 600 or 400"),
        ));
    }
    Ok(())
}

fn read_verified_key(path: &Path) -> Result<SecretKey, VaultError> {
    let Some(dir) = path.parent() else {
        return Err(VaultError::new(VaultErrorCode::VaultFailed, "invalid key path"));
    };
    check_posix_dir(dir)?;
    check_posix_file(path)?;

    let mut file =
        File::open(path).map_err(|_| VaultError::new(VaultErrorCode::KeyMissing, "failed to open vault key file"))?;
    let mut raw = [0u8; KEY_FILE_BYTES + 1];
    let n = file.read(&mut raw).map_err(|_| {
        raw.zeroize();
        VaultError::new(VaultErrorCode::AccessDenied, "failed to read vault key file")
    })?;
    check_posix_dir(dir)?;

    if n != KEY_FILE_BYTES || raw[..KEY_FILE_HEADER.len()] != KEY_FILE_HEADER {
        raw.zeroize();
        return Err(VaultError::new(
            VaultErrorCode::AccessDenied,
            "vault key file header or size is invalid",
        ));
    }
    let key = SecretKey::from_slice(&raw[KEY_FILE_HEADER.len()..KEY_FILE_BYTES]);
    raw.zeroize();
    key
}

fn write_key_if_absent(path: &Path, key: &SecretKey) -> Result<String, VaultError> {
    let Some(dir) = path.parent() else {
        return Err(VaultError::new(VaultErrorCode::VaultFailed, "invalid key path"));
    };
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)
            .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to create key parent dir"))?;
    }
    ensure_key_dir_0700(dir)?;
    if lstat(path).is_ok() {
        let existing = read_verified_key(path)?;
        return Ok(existing.fingerprint());
    }

    let tmp_path = dir.join(random_staged_filename()?);
    let mut payload = [0u8; KEY_FILE_BYTES];
    payload[..KEY_FILE_HEADER.len()].copy_from_slice(&KEY_FILE_HEADER);
    payload[KEY_FILE_HEADER.len()..].copy_from_slice(key.as_bytes());

    let write_res = write_staged_file(&tmp_path, &payload);
    payload.zeroize();
    write_res?;

    // Atomic replacement via rustix::fs::rename (never std::fs::rename).
    if let Err(err) = rename(&tmp_path, path) {
        unlink_if_present(&tmp_path);
        return Err(VaultError::new(
            VaultErrorCode::VaultFailed,
            format!("atomic key publish failed ({err})"),
        ));
    }
    sync_dir(dir)?;
    if let Some(parent) = dir.parent() {
        sync_dir(parent)?;
    }

    let verified = read_verified_key(path)?;
    Ok(verified.fingerprint())
}

fn ensure_key_dir_0700(dir: &Path) -> Result<(), VaultError> {
    if lstat(dir).is_ok() {
        return check_posix_dir(dir);
    }
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    builder
        .create(dir)
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to create 0700 key dir"))?;
    chmod(dir, Mode::from_raw_mode(0o700))
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to chmod key dir to 0700"))?;
    check_posix_dir(dir)
}

fn write_staged_file(tmp_path: &Path, payload: &[u8]) -> Result<(), VaultError> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(tmp_path)
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to create staged key file"))?;
    if file.write_all(payload).and_then(|()| file.sync_all()).is_err() {
        unlink_if_present(tmp_path);
        return Err(VaultError::new(
            VaultErrorCode::VaultFailed,
            "failed to write and sync staged key file",
        ));
    }
    chmod(tmp_path, Mode::from_raw_mode(0o600)).map_err(|_| {
        unlink_if_present(tmp_path);
        VaultError::new(VaultErrorCode::VaultFailed, "failed to chmod staged key file")
    })?;
    Ok(())
}

fn random_staged_filename() -> Result<String, VaultError> {
    let mut bytes = [0u8; 6];
    getrandom::fill(&mut bytes)
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to generate staged filename"))?;
    let mut out = String::with_capacity(STAGED_FILE_PREFIX.len() + 12);
    out.push_str(STAGED_FILE_PREFIX);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(out)
}

fn sync_dir(dir: &Path) -> Result<(), VaultError> {
    let handle = File::open(dir)
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to open directory for fsync"))?;
    if let Err(err) = handle.sync_all()
        && err.kind() != ErrorKind::InvalidInput
        && err.kind() != ErrorKind::PermissionDenied
    {
        return Err(VaultError::new(
            VaultErrorCode::VaultFailed,
            "failed to fsync key directory",
        ));
    }
    Ok(())
}

fn unlink_if_present(path: &Path) {
    if let Err(err) = unlink(path) {
        // ENOENT is expected on idempotent cleanup paths.
        let _ = err == rustix::io::Errno::NOENT;
    }
}

fn remove_dir_if_empty(dir: &Path) -> Result<(), VaultError> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty | ErrorKind::AlreadyExists
            ) =>
        {
            Ok(())
        }
        Err(_) => Err(VaultError::new(
            VaultErrorCode::VaultFailed,
            "failed to remove empty key directory",
        )),
    }
}

fn is_staged_key_file(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(STAGED_FILE_PREFIX) else {
        return false;
    };
    rest.len() == 12 && rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn clear_staged_sibling_dirs(parent: &Path, dir: &Path) {
    let Some(base) = dir.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let prefix = format!("{base}{STAGED_FOLDER_SUFFIX}");
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(suffix) = name.strip_prefix(&prefix) else {
            continue;
        };
        if suffix.len() != 6 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let folder = entry.path();
        if let Ok(st) = lstat(&folder)
            && (st.st_mode & S_IFMT) == S_IFDIR
        {
            let key_file = folder.join(KEY_FILE_NAME);
            if let Ok(kst) = lstat(&key_file)
                && (kst.st_mode & S_IFMT) == S_IFREG
            {
                unlink_if_present(&key_file);
            }
            if let Err(err) = fs::remove_dir(&folder) {
                let _ = err.kind();
            }
        }
    }
}

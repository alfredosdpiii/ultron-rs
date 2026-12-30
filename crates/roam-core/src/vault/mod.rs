//! Pure-Rust, zero-`unsafe` AES-256-GCM authenticated secret codec, Crockford Base32 recovery key
//! encoding, and zeroizing bounded `SecretLease` matching upstream `pi.secrets`.

pub mod crypto;
pub mod recovery;

pub use crypto::{
    EncryptedPayload, NONCE_BASE64_LEN, NONCE_BYTES, SealedPayload, TAG_BASE64_LEN, TAG_BYTES, ValueBinding,
    decrypt_row, encrypt_row, row_aad, seal_value, sealed_aad, unseal_value,
};
pub use recovery::{recovery_key_bytes, recovery_key_text};

use crate::id::{SecretId, ThingId};
use crate::wire::codec_error::{ChordError, ChordErrorCode, ChordErrorReason};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use zeroize::{Zeroize, Zeroizing};

/// Required size in bytes for AES-256-GCM vault keys.
pub const SECRET_KEY_BYTES: usize = 32;

/// Stable error codes for secret vault custody, cryptography, recovery, and migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VaultErrorCode {
    ItemMissing,
    ItemUnreadable,
    KeyMissing,
    AccessDenied,
    PermissionsChanged,
    VaultFailed,
    RecoveryKeyWrong,
    NoRecoveryKey,
    TooLarge,
    Unavailable,
    Locked,
    InvalidInput,
}

impl VaultErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ItemMissing => "pi.secrets.item-missing",
            Self::ItemUnreadable => "pi.secrets.item-unreadable",
            Self::KeyMissing => "pi.secrets.key-missing",
            Self::AccessDenied => "pi.secrets.access-denied",
            Self::PermissionsChanged => "pi.secrets.permissions-changed",
            Self::VaultFailed => "pi.secrets.vault-failed",
            Self::RecoveryKeyWrong => "pi.secrets.recovery-key-wrong",
            Self::NoRecoveryKey => "pi.secrets.no-recovery-key",
            Self::TooLarge => "pi.secrets.too-large",
            Self::Unavailable => "pi.secrets.unavailable",
            Self::Locked => "pi.secrets.locked",
            Self::InvalidInput => "pi.secrets.invalid-input",
        }
    }
}

/// Sanitized vault error that never carries secret plaintext or raw key bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultError {
    pub code: VaultErrorCode,
    pub message: String,
}

impl VaultError {
    pub fn new(code: VaultErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn into_chord_error(self) -> ChordError {
        let (code, reason) = match self.code {
            VaultErrorCode::ItemMissing => (ChordErrorCode::Gone, None),
            VaultErrorCode::TooLarge => (ChordErrorCode::TooLarge, Some(ChordErrorReason::Part)),
            VaultErrorCode::AccessDenied | VaultErrorCode::PermissionsChanged => (ChordErrorCode::Forbidden, None),
            VaultErrorCode::InvalidInput | VaultErrorCode::RecoveryKeyWrong | VaultErrorCode::NoRecoveryKey => {
                (ChordErrorCode::Invalid, Some(ChordErrorReason::Args))
            }
            VaultErrorCode::ItemUnreadable
            | VaultErrorCode::KeyMissing
            | VaultErrorCode::VaultFailed
            | VaultErrorCode::Unavailable
            | VaultErrorCode::Locked => (ChordErrorCode::Unavailable, None),
        };
        ChordError {
            code,
            reason,
            message: self.to_string(),
            details: None,
        }
    }
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for VaultError {}

/// Owned 256-bit vault key that zeroizes on drop and never leaks bytes via `Debug`.
pub struct SecretKey([u8; SECRET_KEY_BYTES]);

impl SecretKey {
    /// Generates a cryptographically random 256-bit key using the OS CSPRNG.
    pub fn generate() -> Result<Self, VaultError> {
        let mut bytes = [0u8; SECRET_KEY_BYTES];
        getrandom::fill(&mut bytes)
            .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to draw random vault key bytes"))?;
        Ok(Self(bytes))
    }

    pub const fn from_bytes(bytes: [u8; SECRET_KEY_BYTES]) -> Self {
        Self(bytes)
    }

    pub fn from_slice(slice: &[u8]) -> Result<Self, VaultError> {
        if slice.len() != SECRET_KEY_BYTES {
            return Err(VaultError::new(
                VaultErrorCode::VaultFailed,
                "vault key must be exactly 32 bytes",
            ));
        }
        let mut bytes = [0u8; SECRET_KEY_BYTES];
        bytes.copy_from_slice(slice);
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; SECRET_KEY_BYTES] {
        &self.0
    }

    /// Lowercase hex SHA-256 digest identifying this key without exposing key material.
    pub fn fingerprint(&self) -> String {
        vault_sha256_hex(&self.0)
    }

    /// Constant-time comparison against another vault key.
    pub fn ct_eq(&self, other: &Self) -> bool {
        let mut diff = 0u8;
        for (&a, &b) in self.0.iter().zip(other.0.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl Zeroize for SecretKey {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl Drop for SecretKey {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey([REDACTED])")
    }
}

/// Bounded-lifetime RAII handle holding zeroized plaintext for a single authorized consumer.
/// Intentionally does not implement `Serialize`, and redacts all formatting output.
pub struct SecretLease {
    vault: ThingId,
    token: Option<SecretId>,
    plaintext: Zeroizing<Vec<u8>>,
}

impl SecretLease {
    pub fn new(vault: ThingId, token: Option<SecretId>, plaintext: Vec<u8>) -> Self {
        Self {
            vault,
            token,
            plaintext: Zeroizing::new(plaintext),
        }
    }

    pub fn vault(&self) -> &ThingId {
        &self.vault
    }

    pub fn token(&self) -> Option<&SecretId> {
        self.token.as_ref()
    }

    pub fn expose(&self) -> &[u8] {
        self.plaintext.as_slice()
    }

    pub fn expose_str(&self) -> Result<&str, VaultError> {
        std::str::from_utf8(self.plaintext.as_slice())
            .map_err(|_| VaultError::new(VaultErrorCode::ItemUnreadable, "leased secret is not valid UTF-8"))
    }
}

impl fmt::Debug for SecretLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretLease")
            .field("vault", &self.vault.as_str())
            .field("token", &self.token.as_ref().map(SecretId::as_str))
            .field("plaintext", &"[REDACTED]")
            .finish()
    }
}

impl fmt::Display for SecretLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Computes lowercase hex SHA-256 of arbitrary bytes for vault key fingerprints and digests.
pub fn vault_sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in digest.as_slice() {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

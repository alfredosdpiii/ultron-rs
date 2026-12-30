use crate::id::{SecretId, ThingId};
use crate::wire::codec_error::{ChordError, ChordErrorCode, ChordErrorReason};
use serde::{Deserialize, Serialize};

pub const MAX_SECRET_VALUE_BYTES: usize = 64 * 1024;
pub const SECRET_FINGERPRINT_HEX_LEN: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    pub vault: ThingId,
    pub fingerprint: String,
    pub nonce: String,
    pub ciphertext: String,
    pub tag: String,
}

impl Sealed {
    pub fn validate(&self) -> Result<(), ChordError> {
        let valid_fp = self.fingerprint.len() == SECRET_FINGERPRINT_HEX_LEN
            && self.fingerprint.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !valid_fp {
            return Err(ChordError {
                code: ChordErrorCode::Invalid,
                reason: Some(ChordErrorReason::Args),
                message: "sealed secret fingerprint must be 64 lowercase hex characters".to_owned(),
                details: None,
            });
        }
        if self.nonce.is_empty() || self.tag.is_empty() {
            return Err(ChordError {
                code: ChordErrorCode::Invalid,
                reason: Some(ChordErrorReason::Args),
                message: "sealed secret nonce and tag must be non-empty".to_owned(),
                details: None,
            });
        }
        Ok(())
    }
}

pub fn check_secret_value_size(value: &[u8]) -> Result<(), ChordError> {
    if value.len() > MAX_SECRET_VALUE_BYTES {
        return Err(ChordError {
            code: ChordErrorCode::TooLarge,
            reason: Some(ChordErrorReason::Part),
            message: format!(
                "secret value size {} exceeds MAX_SECRET_VALUE_BYTES ({MAX_SECRET_VALUE_BYTES})",
                value.len()
            ),
            details: None,
        });
    }
    Ok(())
}

/// Server-only object-safe secret storage and vault key sealing contract.
pub trait SecretVault: Send + Sync {
    fn put(&self, thing: &ThingId, value: &[u8]) -> Result<SecretId, ChordError>;
    fn get(&self, thing: &ThingId, token: &SecretId) -> Result<Vec<u8>, ChordError>;
    fn delete(&self, thing: &ThingId, token: &SecretId) -> Result<(), ChordError>;
    fn seal(&self, value: &[u8]) -> Result<Sealed, ChordError>;
    fn unseal(&self, sealed: &Sealed) -> Result<Vec<u8>, ChordError>;
    fn fingerprint(&self) -> Result<String, ChordError>;
}

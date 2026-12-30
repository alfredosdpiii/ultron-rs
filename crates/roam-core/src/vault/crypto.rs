use crate::id::{SecretId, ThingId};
use crate::ports::secrets::MAX_SECRET_VALUE_BYTES;
use crate::vault::{SecretKey, SecretLease, VaultError, VaultErrorCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, Tag, UnboundKey};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

pub const NONCE_BYTES: usize = 12;
pub const TAG_BYTES: usize = 16;
pub const NONCE_BASE64_LEN: usize = 16;
pub const TAG_BASE64_LEN: usize = 24;
const MAX_ENCODED_CIPHERTEXT_LEN: usize = 4 * MAX_SECRET_VALUE_BYTES.div_ceil(3);

/// Row identity and vault bound as AEAD associated data on every persisted secret row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValueBinding {
    pub token: String,
    pub thing: ThingId,
    pub vault: ThingId,
}

/// Authenticated AES-256-GCM ciphertext fields encoded as canonical standard base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedPayload {
    pub nonce: String,
    pub ciphertext: String,
    pub tag: String,
}

/// External sealed value bound to its vault ID via `["pi.secrets.sealed.v1", vault]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedPayload {
    pub vault: ThingId,
    pub nonce: String,
    pub ciphertext: String,
    pub tag: String,
}

/// UTF-8 JSON row AAD matching upstream `JSON.stringify(["pi.secrets.v1", token, thing, vault])`.
pub fn row_aad(binding: &ValueBinding) -> Result<Vec<u8>, VaultError> {
    serde_json::to_vec(&(
        "pi.secrets.v1",
        binding.token.as_str(),
        binding.thing.as_str(),
        binding.vault.as_str(),
    ))
    .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to encode row AAD"))
}

/// UTF-8 JSON sealed AAD matching upstream `JSON.stringify(["pi.secrets.sealed.v1", vault])`.
pub fn sealed_aad(vault: &ThingId) -> Result<Vec<u8>, VaultError> {
    serde_json::to_vec(&("pi.secrets.sealed.v1", vault.as_str()))
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to encode sealed AAD"))
}

fn resolve_nonce(fixed_nonce: Option<[u8; NONCE_BYTES]>) -> Result<[u8; NONCE_BYTES], VaultError> {
    if let Some(n) = fixed_nonce {
        return Ok(n);
    }
    let mut n = [0u8; NONCE_BYTES];
    getrandom::fill(&mut n)
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to draw random AES-GCM nonce"))?;
    Ok(n)
}

/// Encrypts `value` bound to `binding` with a fresh random 12-byte nonce (or fixed `nonce` when provided).
pub fn encrypt_row(
    binding: &ValueBinding,
    value: &[u8],
    key: &SecretKey,
    fixed_nonce: Option<[u8; NONCE_BYTES]>,
) -> Result<EncryptedPayload, VaultError> {
    if value.len() > MAX_SECRET_VALUE_BYTES {
        return Err(VaultError::new(
            VaultErrorCode::TooLarge,
            format!(
                "secret value size {} exceeds MAX_SECRET_VALUE_BYTES ({MAX_SECRET_VALUE_BYTES})",
                value.len()
            ),
        ));
    }
    let nonce_bytes = resolve_nonce(fixed_nonce)?;
    let aad = row_aad(binding)?;
    encrypt_bound_with_nonce(&aad, value, key, nonce_bytes)
}

/// Decrypts an authenticated persisted row into a zeroizing `SecretLease`.
pub fn decrypt_row(
    binding: &ValueBinding,
    payload: &EncryptedPayload,
    key: &SecretKey,
) -> Result<SecretLease, VaultError> {
    let aad = row_aad(binding)?;
    let plaintext = decrypt_bound(&aad, payload, key)?;
    let token = SecretId::try_from(binding.token.as_str()).ok();
    Ok(SecretLease::new(binding.vault.clone(), token, plaintext))
}

/// Seals `value` for `vault` outside the secret table with a fresh random 12-byte nonce (or fixed `nonce`).
pub fn seal_value(
    vault: &ThingId,
    value: &[u8],
    key: &SecretKey,
    fixed_nonce: Option<[u8; NONCE_BYTES]>,
) -> Result<SealedPayload, VaultError> {
    if value.len() > MAX_SECRET_VALUE_BYTES {
        return Err(VaultError::new(
            VaultErrorCode::TooLarge,
            format!(
                "secret value size {} exceeds MAX_SECRET_VALUE_BYTES ({MAX_SECRET_VALUE_BYTES})",
                value.len()
            ),
        ));
    }
    let nonce_bytes = resolve_nonce(fixed_nonce)?;
    let aad = sealed_aad(vault)?;
    let enc = encrypt_bound_with_nonce(&aad, value, key, nonce_bytes)?;
    Ok(SealedPayload {
        vault: vault.clone(),
        nonce: enc.nonce,
        ciphertext: enc.ciphertext,
        tag: enc.tag,
    })
}

/// Opens a sealed value with its vault's key into a zeroizing `SecretLease`.
pub fn unseal_value(sealed: &SealedPayload, key: &SecretKey) -> Result<SecretLease, VaultError> {
    let aad = sealed_aad(&sealed.vault)?;
    let payload = EncryptedPayload {
        nonce: sealed.nonce.clone(),
        ciphertext: sealed.ciphertext.clone(),
        tag: sealed.tag.clone(),
    };
    let plaintext = decrypt_bound(&aad, &payload, key)?;
    Ok(SecretLease::new(sealed.vault.clone(), None, plaintext))
}

fn encrypt_bound_with_nonce(
    aad: &[u8],
    value: &[u8],
    key: &SecretKey,
    nonce_bytes: [u8; NONCE_BYTES],
) -> Result<EncryptedPayload, VaultError> {
    let unbound = UnboundKey::new(&AES_256_GCM, key.as_bytes())
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to initialize AES-256-GCM key"))?;
    let less_safe = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let mut in_out = value.to_vec();

    let tag: Tag = match less_safe.seal_in_place_separate_tag(nonce, Aad::from(aad), &mut in_out) {
        Ok(tag) => tag,
        Err(_) => {
            in_out.zeroize();
            return Err(VaultError::new(
                VaultErrorCode::VaultFailed,
                "AES-256-GCM encryption failed",
            ));
        }
    };

    Ok(EncryptedPayload {
        nonce: STANDARD.encode(nonce_bytes),
        ciphertext: STANDARD.encode(&in_out),
        tag: STANDARD.encode(tag.as_ref()),
    })
}

fn decode_canonical_base64(input: &str, max_encoded_len: usize) -> Result<Vec<u8>, VaultError> {
    if input.len() > max_encoded_len || input.len() % 4 != 0 {
        return Err(VaultError::new(VaultErrorCode::ItemUnreadable, "invalid base64 length"));
    }
    let decoded = STANDARD
        .decode(input.as_bytes())
        .map_err(|_| VaultError::new(VaultErrorCode::ItemUnreadable, "invalid base64 encoding"))?;
    if STANDARD.encode(&decoded) != input {
        return Err(VaultError::new(
            VaultErrorCode::ItemUnreadable,
            "non-canonical base64 encoding",
        ));
    }
    Ok(decoded)
}

struct DecodedParts {
    nonce: [u8; NONCE_BYTES],
    ciphertext: Vec<u8>,
    tag: Vec<u8>,
}

fn parse_encrypted_parts(payload: &EncryptedPayload) -> Result<DecodedParts, VaultError> {
    if payload.nonce.len() != NONCE_BASE64_LEN || payload.tag.len() != TAG_BASE64_LEN {
        return Err(VaultError::new(
            VaultErrorCode::ItemUnreadable,
            "invalid nonce or tag encoding length",
        ));
    }
    let nonce_vec = decode_canonical_base64(&payload.nonce, NONCE_BASE64_LEN)?;
    let tag_vec = decode_canonical_base64(&payload.tag, TAG_BASE64_LEN)?;
    let ciphertext = decode_canonical_base64(&payload.ciphertext, MAX_ENCODED_CIPHERTEXT_LEN)?;

    if nonce_vec.len() != NONCE_BYTES || tag_vec.len() != TAG_BYTES {
        return Err(VaultError::new(
            VaultErrorCode::ItemUnreadable,
            "invalid nonce or tag byte length",
        ));
    }
    if ciphertext.len() > MAX_SECRET_VALUE_BYTES {
        return Err(VaultError::new(
            VaultErrorCode::ItemUnreadable,
            "ciphertext exceeds MAX_SECRET_VALUE_BYTES",
        ));
    }
    let mut nonce = [0u8; NONCE_BYTES];
    nonce.copy_from_slice(&nonce_vec);
    Ok(DecodedParts {
        nonce,
        ciphertext,
        tag: tag_vec,
    })
}

fn decrypt_bound(aad: &[u8], payload: &EncryptedPayload, key: &SecretKey) -> Result<Vec<u8>, VaultError> {
    let parts = parse_encrypted_parts(payload)?;
    let unbound = UnboundKey::new(&AES_256_GCM, key.as_bytes())
        .map_err(|_| VaultError::new(VaultErrorCode::VaultFailed, "failed to initialize AES-256-GCM key"))?;
    let less_safe = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(parts.nonce);

    let mut buf = Vec::with_capacity(parts.ciphertext.len() + TAG_BYTES);
    buf.extend_from_slice(&parts.ciphertext);
    buf.extend_from_slice(&parts.tag);

    let plain_len = match less_safe.open_in_place(nonce, Aad::from(aad), &mut buf) {
        Ok(plain) => plain.len(),
        Err(_) => {
            buf.zeroize();
            return Err(VaultError::new(
                VaultErrorCode::ItemUnreadable,
                "AES-256-GCM authentication failed",
            ));
        }
    };
    buf.truncate(plain_len);
    Ok(buf)
}

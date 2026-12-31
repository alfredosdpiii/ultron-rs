//! PKCE (`S256`) and constant-time SHA-256 state verification.

use crate::oauth::RoamOAuthError;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::hmac;
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

/// Random 32-byte PKCE verifier (`S256`) whose plaintext verifier is zeroized on drop.
#[derive(Clone)]
pub struct PkcePair {
    pub verifier: String,
    pub challenge: String,
    pub verifier_hash: [u8; 32],
}

impl Drop for PkcePair {
    fn drop(&mut self) {
        self.verifier.zeroize();
    }
}

impl std::fmt::Debug for PkcePair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PkcePair")
            .field("verifier", &"[REDACTED]")
            .field("challenge", &self.challenge)
            .finish()
    }
}

pub fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn generate_random_token() -> Result<String, RoamOAuthError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| RoamOAuthError::CryptoFailed(format!("getrandom failed: {err}")))?;
    let encoded = URL_SAFE_NO_PAD.encode(bytes);
    bytes.zeroize();
    Ok(encoded)
}

pub fn generate_pkce_s256() -> Result<PkcePair, RoamOAuthError> {
    let verifier = generate_random_token()?;
    let verifier_hash = sha256_bytes(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(verifier_hash);
    Ok(PkcePair {
        verifier,
        challenge,
        verifier_hash,
    })
}

pub fn generate_state_token() -> Result<(String, [u8; 32]), RoamOAuthError> {
    let token = generate_random_token()?;
    let hash = sha256_bytes(token.as_bytes());
    Ok((token, hash))
}

/// Constant-time verification of a candidate state token against a stored SHA-256 digest.
/// Uses `ring::hmac::verify` over a fixed-domain key so comparison never short-circuits.
pub fn verify_state_hash_ct(expected_hash: &[u8; 32], candidate_token: &str) -> bool {
    let candidate_hash = sha256_bytes(candidate_token.as_bytes());
    verify_digest_ct(expected_hash, &candidate_hash)
}

pub fn verify_digest_ct(expected: &[u8; 32], actual: &[u8; 32]) -> bool {
    const DOMAIN_KEY: &[u8] = b"ultron-roam-oauth-ct-compare-v1";
    let key = hmac::Key::new(hmac::HMAC_SHA256, DOMAIN_KEY);
    let tag = hmac::sign(&key, expected);
    hmac::verify(&key, actual, tag.as_ref()).is_ok()
}

//! Token-only `AuthSession`, SQLite-backed `SignInStore` & `InviteStore`, live person binding,
//! constant-time SHA-256 digest verification, and referrer/history/log token scrubbing.

pub mod http;
pub mod invite;
pub mod store;

pub use http::{INVITES_PATH, PEOPLE_UPDATE_PATH, REDEEM_PATH, SIGN_OUT_PATH, register_identity_routes};
pub use invite::{InviteScope, InviteToken, MintedInvite, MintedOwnerLink, RedeemOutcome};
pub use store::{
    AuthSession, IdentityError, IdentityPerson, IdentityStore, IssuedSignIn, PersonRole, SignInRecord, UrlTokenLasts,
};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::hmac;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

/// Idle sign-in lifetime: 400 days unused (matches upstream `sign-ins.ts`).
pub const SIGN_IN_IDLE_MS: u64 = 400 * 24 * 60 * 60 * 1_000;

/// Throttle for updating `last_used_at_ms`: at most once per minute.
pub const SIGN_IN_TOUCH_MS: u64 = 60_000;

/// Single-use URL navigation token lifetime: 60 seconds.
pub const URL_TOKEN_ONCE_MS: u64 = 60_000;

/// Ranged-media URL token lifetime: 1 hour.
pub const URL_TOKEN_HOUR_MS: u64 = 60 * 60 * 1_000;

/// Ranged-media URL token lifetime: 24 hours.
pub const URL_TOKEN_DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// Single-use owner login link lifetime: 10 minutes (matches upstream `owner.ts`).
pub const OWNER_LINK_TTL_MS: u64 = 10 * 60 * 1_000;

/// Default invite token lifetime: 7 days.
pub const DEFAULT_INVITE_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1_000;

/// WebSocket second subprotocol prefix carrying a bearer token (never echoed by server).
pub const TOKEN_PROTOCOL_PREFIX: &str = "pi.token.";

/// Query parameter carrying a short-lived URL navigation/media token.
pub const URL_TOKEN_PARAM: &str = "ultron-roam-token";

/// Random bearer token byte length (256 bits).
pub const TOKEN_RANDOM_BYTES: usize = 32;

pub fn wall_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Generates a 32-byte cryptographically random URL-safe base64 token (43 chars).
pub fn generate_bearer_token() -> Result<Zeroizing<String>, IdentityError> {
    let mut raw = Zeroizing::new([0u8; TOKEN_RANDOM_BYTES]);
    getrandom::fill(raw.as_mut()).map_err(|err| IdentityError::Entropy(err.to_string()))?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(raw.as_ref())))
}

/// Generates a compact random identifier with a caller-specified prefix (e.g. `si_`, `inv_`, `per_`).
pub fn generate_prefixed_id(prefix: &str) -> Result<String, IdentityError> {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).map_err(|err| IdentityError::Entropy(err.to_string()))?;
    let mut out = String::with_capacity(prefix.len() + 32);
    out.push_str(prefix);
    for b in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// Computes the lowercase hex SHA-256 digest of a bearer or invite token.
pub fn token_sha256_hex(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Constant-time comparison between a raw token's SHA-256 hex digest and a stored hex digest.
pub fn verify_token_digest(raw_token: &str, expected_sha256_hex: &str) -> bool {
    let actual = token_sha256_hex(raw_token);
    let key = hmac::Key::new(hmac::HMAC_SHA256, b"ultron-roam-digest-ct");
    let tag = hmac::sign(&key, actual.as_bytes());
    hmac::verify(&key, expected_sha256_hex.as_bytes(), tag.as_ref()).is_ok()
}

/// Extracts a bearer token from a WebSocket `Sec-WebSocket-Protocol` header list (`pi.token.<token>`).
pub fn extract_ws_subprotocol_token(protocol_headers: &[String]) -> Option<String> {
    protocol_headers
        .iter()
        .flat_map(|h| h.split(','))
        .map(str::trim)
        .find_map(|proto| proto.strip_prefix(TOKEN_PROTOCOL_PREFIX))
        .filter(|tok| !tok.is_empty())
        .map(str::to_owned)
}

/// Strips `#token=...`, `?token=...`, `&token=...`, `ultron-roam-token=...`, `Bearer ...`, and
/// `pi.token.<tok>` from URLs, referrers, history strings, and log lines so secrets never leak.
pub fn scrub_secret_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(prefix_len) = match_secret_marker(&input[i..]) {
            out.push_str(&input[i..i + prefix_len]);
            out.push_str("[REDACTED]");
            i += prefix_len;
            while i < bytes.len() && !is_token_delimiter(bytes[i]) {
                i += 1;
            }
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Scrubs any `#token=...` fragment or `?token=...` / `?ultron-roam-token=...` query parameter from a URL.
pub fn scrub_url_for_history(url: &str) -> String {
    let (before_hash, hash_part) = match url.split_once('#') {
        Some((pre, frag)) => (pre, Some(frag)),
        None => (url, None),
    };
    let (path_part, query_part) = match before_hash.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (before_hash, None),
    };

    let mut rebuilt = path_part.to_owned();
    if let Some(q) = query_part {
        let kept: Vec<&str> = q
            .split('&')
            .filter(|pair| {
                let key = pair.split('=').next().unwrap_or("");
                !matches!(key, "token" | "ultron-roam-token")
            })
            .filter(|pair| !pair.is_empty())
            .collect();
        if !kept.is_empty() {
            rebuilt.push('?');
            rebuilt.push_str(&kept.join("&"));
        }
    }
    if let Some(frag) = hash_part {
        let kept: Vec<&str> = frag
            .split('&')
            .filter(|pair| {
                let key = pair.split('=').next().unwrap_or("");
                !matches!(key, "token" | "ultron-roam-token")
            })
            .filter(|pair| !pair.is_empty())
            .collect();
        if !kept.is_empty() {
            rebuilt.push('#');
            rebuilt.push_str(&kept.join("&"));
        }
    }
    rebuilt
}

fn match_secret_marker(slice: &str) -> Option<usize> {
    const MARKERS: [&str; 6] = [
        "ultron-roam-token=",
        "pi.token.",
        "Bearer ",
        "#token=",
        "?token=",
        "&token=",
    ];
    for marker in MARKERS {
        if slice.starts_with(marker) {
            return Some(marker.len());
        }
    }
    None
}

fn is_token_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'&' | b'#' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}'
    )
}

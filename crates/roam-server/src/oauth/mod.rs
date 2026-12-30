//! External OAuth sign-in attempts (`ExternalAuthAttempt`), single-use return registry
//! (`OAuthReturnRegistry`), PKCE (`S256`), redirect allowlisting, code redaction, and HTTP routes.

pub mod exchange;
pub mod http;
pub mod pkce;
pub mod redirect;
pub mod registry;

pub use exchange::{ExchangedCredential, HttpTokenExchanger, TokenExchangeRequest, TokenExchanger};
pub use http::{
    OAUTH_ATTEMPT_CANCEL_PATH, OAUTH_ATTEMPT_STATUS_PATH, OAUTH_ATTEMPTS_PATH, OAUTH_CALLBACK_PATH, ReturnPageOutcome,
    register_oauth_routes, return_page_html,
};
pub use pkce::{
    PkcePair, generate_pkce_s256, generate_random_token, generate_state_token, sha256_bytes, verify_digest_ct,
    verify_state_hash_ct,
};
pub use redirect::{
    ParsedRedirectUri, RedirectAccepts, RedirectAllowlist, is_valid_oauth_error_text, parse_strict_query,
    percent_decode, percent_encode,
};
pub use registry::{
    AttemptSnapshot, AttemptState, CallbackOutcome, DEFAULT_ATTEMPT_TTL_MS, ExternalAuthAttempt, OAuthProviderConfig,
    OAuthReturnRegistry, StartAttemptParams, StartedAttempt, bind_callback_listener,
};

use regex::Regex;
use std::fmt;
use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoamOAuthError {
    InvalidRequest(String),
    UnknownProvider(String),
    RedirectNotAllowed(String),
    OriginMismatch { expected: String, actual: String },
    CallbackPortConflict { host: String, port: u16 },
    AttemptNotFound(String),
    Forbidden(String),
    AlreadyTerminal { attempt_id: String, state: &'static str },
    Expired(String),
    SignInRevoked(String),
    ExchangeFailed(String),
    VaultFailed(String),
    CryptoFailed(String),
    Internal(String),
}

impl fmt::Display for RoamOAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(msg) => write!(f, "invalid oauth request: {}", scrub_oauth_code(msg)),
            Self::UnknownProvider(id) => write!(f, "unknown oauth provider `{id}`"),
            Self::RedirectNotAllowed(msg) => write!(f, "redirect URI not allowed: {}", scrub_oauth_code(msg)),
            Self::OriginMismatch { expected, actual } => {
                write!(f, "oauth origin mismatch: expected `{expected}`, got `{actual}`")
            }
            Self::CallbackPortConflict { host, port } => {
                write!(f, "oauth callback port conflict on {host}:{port}")
            }
            Self::AttemptNotFound(id) => write!(f, "oauth attempt `{id}` not found"),
            Self::Forbidden(msg) => write!(f, "forbidden: {}", scrub_oauth_code(msg)),
            Self::AlreadyTerminal { attempt_id, state } => {
                write!(f, "oauth attempt `{attempt_id}` already in terminal state `{state}`")
            }
            Self::Expired(id) => write!(f, "oauth attempt `{id}` expired"),
            Self::SignInRevoked(id) => write!(f, "sign-in `{id}` was revoked"),
            Self::ExchangeFailed(msg) => write!(f, "oauth token exchange failed: {}", scrub_oauth_code(msg)),
            Self::VaultFailed(msg) => write!(f, "oauth vault error: {}", scrub_oauth_code(msg)),
            Self::CryptoFailed(msg) => write!(f, "oauth crypto error: {msg}"),
            Self::Internal(msg) => write!(f, "oauth internal error: {}", scrub_oauth_code(msg)),
        }
    }
}

impl std::error::Error for RoamOAuthError {}

/// Redacts OAuth authorization codes, PKCE verifiers, and token parameters from
/// URLs, query strings, JSON payloads, and log/error strings.
pub fn scrub_oauth_code(input: &str) -> String {
    static QUERY_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static JSON_RE: OnceLock<Option<Regex>> = OnceLock::new();

    let query_re = QUERY_RE.get_or_init(|| {
        Regex::new(r"(?i)([?&;,\s]|^)(code|code_verifier|access_token|refresh_token|id_token|client_secret)=([^&#\s]+)")
            .ok()
    });
    let json_re = JSON_RE.get_or_init(|| {
        Regex::new(
            r#"(?i)("(?:code|code_verifier|access_token|refresh_token|id_token|client_secret)"\s*:\s*")([^"]*)(")"#,
        )
        .ok()
    });

    let step1 = match query_re {
        Some(re) => re.replace_all(input, "${1}${2}=[REDACTED]").into_owned(),
        None => input.to_owned(),
    };
    match json_re {
        Some(re) => re.replace_all(&step1, "${1}[REDACTED]${3}").into_owned(),
        None => step1,
    }
}

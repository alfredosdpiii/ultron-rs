//! `ExternalAuthAttempt` and `OAuthReturnRegistry`: strict `(attempt_id, person_id, provider_id, sign_in_id)`
//! binding, single terminal transition, PKCE `S256`, constant-time state lookup, sign-in revocation
//! cascade, timeout/expiry purge, and `SecretVault` credential sealing.

use crate::oauth::exchange::{ExchangedCredential, HttpTokenExchanger, TokenExchangeRequest, TokenExchanger};
use crate::oauth::pkce::{
    PkcePair, generate_pkce_s256, generate_random_token, generate_state_token, sha256_bytes, verify_state_hash_ct,
};
use crate::oauth::redirect::{
    ParsedRedirectUri, RedirectAccepts, RedirectAllowlist, percent_encode, validate_callback_query,
};
use crate::oauth::{RoamOAuthError, scrub_oauth_code};
use crate::origin::{SharedHostPolicy, SignInLinkToken};
use crate::vault::SecretVault;
use roam_core::id::{SecretId, ThingId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::sync::watch;
use zeroize::Zeroize;

pub const DEFAULT_ATTEMPT_TTL_MS: u64 = 300_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttemptState {
    Pending {
        state_hash: [u8; 32],
        pkce_verifier_hash: Option<[u8; 32]>,
        pkce_challenge: Option<String>,
        redirect_uri: String,
        redirect_origin: String,
        redirect_path: String,
        expires_at_ms: u64,
    },
    Completed {
        secret_ref_id: SecretId,
    },
    Cancelled,
    Expired,
    Denied {
        reason: String,
    },
}

impl AttemptState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending { .. } => "pending",
            Self::Completed { .. } => "completed",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::Denied { .. } => "denied",
        }
    }

    pub fn is_terminal(&self) -> bool {
        !matches!(self, Self::Pending { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalAuthAttempt {
    pub attempt_id: String,
    pub person_id: String,
    pub provider_id: String,
    pub sign_in_id: String,
    pub created_at_ms: u64,
    pub state: AttemptState,
}

/// Public snapshot of an attempt. Exposes ONLY `secret_ref_id`, never plaintext tokens,
/// OAuth authorization codes, state tokens, or PKCE verifiers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptSnapshot {
    pub attempt_id: String,
    pub person_id: String,
    pub provider_id: String,
    pub sign_in_id: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_ref_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_thing_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthProviderConfig {
    pub provider_id: String,
    pub authorize_url: String,
    pub token_url: String,
    pub client_id: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub pkce_required: bool,
    pub redirect_accepts: RedirectAccepts,
}

#[derive(Clone, Debug)]
pub struct StartAttemptParams {
    pub person_id: String,
    pub provider_id: String,
    pub sign_in_id: String,
    pub redirect_uri: String,
    pub admitted_origin: String,
    pub ttl_ms: Option<u64>,
    pub now_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedAttempt {
    pub attempt_id: String,
    pub provider_id: String,
    pub authorize_url: String,
    pub redirect_uri: String,
    pub expires_at_ms: u64,
    pub pkce_challenge: Option<String>,
    pub state: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallbackOutcome {
    Completed(AttemptSnapshot),
    Denied(AttemptSnapshot),
    Replay {
        status: u16,
        attempt_id: String,
        reason: String,
    },
    Expired {
        attempt_id: String,
    },
    Invalid(String),
}

struct AttemptEntry {
    attempt: ExternalAuthAttempt,
    state_hash: [u8; 32],
    redirect_origin: String,
    redirect_path: String,
    redirect_uri: String,
    pkce_verifier: Option<String>,
    credential_thing_id: ThingId,
    claimed: bool,
    link_token: Option<SignInLinkToken>,
    watcher: watch::Sender<Option<AttemptSnapshot>>,
}

struct PendingSpec {
    attempt_id: String,
    params: StartAttemptParams,
    parsed_redirect: ParsedRedirectUri,
    state_hash: [u8; 32],
    pkce: Option<PkcePair>,
    credential_thing_id: ThingId,
    expires_at_ms: u64,
    link_token: SignInLinkToken,
}

impl AttemptEntry {
    fn from_pending(spec: PendingSpec) -> Self {
        let (watcher, _rx) = watch::channel(None);
        let pkce_challenge = spec.pkce.as_ref().map(|p| p.challenge.clone());
        let pkce_verifier_hash = spec.pkce.as_ref().map(|p| p.verifier_hash);
        let pkce_verifier = spec.pkce.map(|p| p.verifier.clone());
        let state = AttemptState::Pending {
            state_hash: spec.state_hash,
            pkce_verifier_hash,
            pkce_challenge,
            redirect_uri: spec.parsed_redirect.raw.clone(),
            redirect_origin: spec.parsed_redirect.origin.clone(),
            redirect_path: spec.parsed_redirect.path.clone(),
            expires_at_ms: spec.expires_at_ms,
        };
        Self {
            attempt: ExternalAuthAttempt {
                attempt_id: spec.attempt_id,
                person_id: spec.params.person_id,
                provider_id: spec.params.provider_id,
                sign_in_id: spec.params.sign_in_id,
                created_at_ms: spec.params.now_ms,
                state,
            },
            state_hash: spec.state_hash,
            redirect_origin: spec.parsed_redirect.origin,
            redirect_path: spec.parsed_redirect.path,
            redirect_uri: spec.parsed_redirect.raw,
            pkce_verifier,
            credential_thing_id: spec.credential_thing_id,
            claimed: false,
            link_token: Some(spec.link_token),
            watcher,
        }
    }

    fn snapshot(&self) -> AttemptSnapshot {
        let (secret_ref_id, credential_thing_id, error, expires_at_ms) = match &self.attempt.state {
            AttemptState::Pending { expires_at_ms, .. } => (None, None, None, Some(*expires_at_ms)),
            AttemptState::Completed { secret_ref_id } => (
                Some(secret_ref_id.as_str().to_owned()),
                Some(self.credential_thing_id.as_str().to_owned()),
                None,
                None,
            ),
            AttemptState::Cancelled => (None, None, Some("cancelled".to_owned()), None),
            AttemptState::Expired => (None, None, Some("expired".to_owned()), None),
            AttemptState::Denied { reason } => (None, None, Some(reason.clone()), None),
        };
        AttemptSnapshot {
            attempt_id: self.attempt.attempt_id.clone(),
            person_id: self.attempt.person_id.clone(),
            provider_id: self.attempt.provider_id.clone(),
            sign_in_id: self.attempt.sign_in_id.clone(),
            status: self.attempt.state.as_str().to_owned(),
            secret_ref_id,
            credential_thing_id,
            error,
            expires_at_ms,
        }
    }

    fn clear_ephemeral(&mut self, host_policy: &SharedHostPolicy) {
        if let Some(mut verifier) = self.pkce_verifier.take() {
            verifier.zeroize();
        }
        if let Some(tok) = self.link_token.take() {
            host_policy.links().remove(&tok);
        }
    }

    fn transition_terminal(&mut self, new_state: AttemptState, host_policy: &SharedHostPolicy) -> bool {
        if self.attempt.state.is_terminal() {
            return false;
        }
        self.attempt.state = new_state;
        self.clear_ephemeral(host_policy);
        // Safe to drop send error: watcher may have zero active subscribers.
        drop(self.watcher.send(Some(self.snapshot())));
        true
    }
}

struct RegistryInner {
    providers: BTreeMap<String, OAuthProviderConfig>,
    allowlist: RedirectAllowlist,
    attempts: BTreeMap<String, AttemptEntry>,
    next_seq: u64,
}

enum ClaimDecision {
    Exchange {
        attempt_id: String,
        thing_id: ThingId,
        req: TokenExchangeRequest,
    },
    Outcome(CallbackOutcome),
}

/// Manages concurrent external sign-in attempts with strict single-terminal transitions,
/// person/provider/sign-in binding, PKCE, and `SecretVault` credential sealing.
pub struct OAuthReturnRegistry {
    inner: Mutex<RegistryInner>,
    vault: Arc<SecretVault>,
    host_policy: SharedHostPolicy,
    exchanger: Arc<dyn TokenExchanger>,
}

impl OAuthReturnRegistry {
    pub fn new(vault: Arc<SecretVault>, host_policy: SharedHostPolicy) -> Arc<Self> {
        Self::with_exchanger(vault, host_policy, Arc::new(HttpTokenExchanger::default()))
    }

    /// Opens the default file-backed `SecretVault` under `data_dir` and returns a bound registry.
    pub fn open_with_file_vault(
        data_dir: &std::path::Path,
        host_policy: SharedHostPolicy,
    ) -> Result<Arc<Self>, RoamOAuthError> {
        let vault_id = ThingId::try_from("vlt_primary")
            .map_err(|err| RoamOAuthError::VaultFailed(format!("invalid primary vault id: {err}")))?;
        let backend = Arc::new(crate::vault::FileVaultBackend::new(data_dir));
        let vault = Arc::new(
            SecretVault::open(&data_dir.join("secrets.sqlite3"), backend, &vault_id)
                .map_err(|err| RoamOAuthError::VaultFailed(format!("open secret vault failed: {err}")))?,
        );
        Ok(Self::new(vault, host_policy))
    }

    pub fn with_exchanger(
        vault: Arc<SecretVault>,
        host_policy: SharedHostPolicy,
        exchanger: Arc<dyn TokenExchanger>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RegistryInner {
                providers: BTreeMap::new(),
                allowlist: RedirectAllowlist::new(),
                attempts: BTreeMap::new(),
                next_seq: 0,
            }),
            vault,
            host_policy,
            exchanger,
        })
    }

    pub fn vault(&self) -> &Arc<SecretVault> {
        &self.vault
    }

    pub fn register_provider(&self, config: OAuthProviderConfig) -> Result<(), RoamOAuthError> {
        if config.provider_id.trim().is_empty() {
            return Err(RoamOAuthError::InvalidRequest(
                "provider_id must not be empty".to_owned(),
            ));
        }
        let mut guard = self.lock_inner()?;
        guard.providers.insert(config.provider_id.clone(), config);
        Ok(())
    }

    pub fn allow_redirect_uri(&self, uri: impl Into<String>) -> Result<(), RoamOAuthError> {
        let mut guard = self.lock_inner()?;
        guard.allowlist.allow_exact_uri(uri);
        Ok(())
    }

    pub fn start_attempt(self: &Arc<Self>, params: StartAttemptParams) -> Result<StartedAttempt, RoamOAuthError> {
        validate_start_params(&params, &self.host_policy)?;
        let mut guard = self.lock_inner()?;
        purge_expired_locked(&mut guard, &self.host_policy, params.now_ms);
        let provider = guard
            .providers
            .get(&params.provider_id)
            .cloned()
            .ok_or_else(|| RoamOAuthError::UnknownProvider(params.provider_id.clone()))?;
        let parsed_redirect = guard.allowlist.validate(
            &params.redirect_uri,
            &provider.redirect_accepts,
            &params.admitted_origin,
            &self.host_policy,
        )?;
        let (state_token, state_hash) = generate_state_token()?;
        let pkce = if provider.pkce_required {
            Some(generate_pkce_s256()?)
        } else {
            None
        };
        guard.next_seq = guard.next_seq.saturating_add(1);
        let attempt_id = {
            let suffix = generate_random_token()?;
            format!("att_{}_{}", guard.next_seq, &suffix[..12.min(suffix.len())])
        };
        let expires_at_ms = params
            .now_ms
            .saturating_add(params.ttl_ms.unwrap_or(DEFAULT_ATTEMPT_TTL_MS).max(1));
        let authorize_url = build_authorize_url(&provider, &parsed_redirect.raw, &state_token, pkce.as_ref());
        let started = StartedAttempt {
            attempt_id: attempt_id.clone(),
            provider_id: params.provider_id.clone(),
            authorize_url,
            redirect_uri: parsed_redirect.raw.clone(),
            expires_at_ms,
            pkce_challenge: pkce.as_ref().map(|p| p.challenge.clone()),
            state: state_token,
        };
        let spec = PendingSpec {
            credential_thing_id: credential_thing_id(&params.person_id, &params.provider_id, guard.next_seq)?,
            link_token: self.register_revocation_link(&params.sign_in_id),
            attempt_id: attempt_id.clone(),
            params,
            parsed_redirect,
            state_hash,
            pkce,
            expires_at_ms,
        };
        guard.attempts.insert(attempt_id, AttemptEntry::from_pending(spec));
        Ok(started)
    }

    pub async fn receive_callback(
        &self,
        origin: &str,
        path: &str,
        query: Option<&str>,
        now_ms: u64,
    ) -> CallbackOutcome {
        let decision = match self.claim_callback(origin, path, query, now_ms) {
            Ok(d) => d,
            Err(err) => return CallbackOutcome::Invalid(scrub_oauth_code(&err.to_string())),
        };
        match decision {
            ClaimDecision::Outcome(outcome) => outcome,
            ClaimDecision::Exchange {
                attempt_id,
                thing_id,
                req,
            } => match self.exchanger.exchange(&req).await {
                Err(err) => self.fail_claimed_attempt(&attempt_id, &err.to_string()),
                Ok(cred) => self.complete_claimed_attempt(&attempt_id, &thing_id, cred),
            },
        }
    }

    fn claim_callback(
        &self,
        origin: &str,
        path: &str,
        query: Option<&str>,
        now_ms: u64,
    ) -> Result<ClaimDecision, RoamOAuthError> {
        let validated = validate_callback_query(query)?;
        let mut guard = self.lock_inner()?;
        purge_expired_locked(&mut guard, &self.host_policy, now_ms);
        let Some(attempt_id) = find_attempt_by_state(&guard.attempts, &validated.state) else {
            return Ok(ClaimDecision::Outcome(CallbackOutcome::Invalid(
                "unknown oauth state".to_owned(),
            )));
        };
        let provider = guard
            .attempts
            .get(&attempt_id)
            .and_then(|e| guard.providers.get(&e.attempt.provider_id).cloned());
        let Some(entry) = guard.attempts.get_mut(&attempt_id) else {
            return Ok(ClaimDecision::Outcome(CallbackOutcome::Invalid(
                "attempt missing".to_owned(),
            )));
        };
        if !origin.eq_ignore_ascii_case(&entry.redirect_origin) || path != entry.redirect_path {
            return Ok(ClaimDecision::Outcome(CallbackOutcome::Invalid(
                "callback origin or path mismatch".to_owned(),
            )));
        }
        if let Some(early) = check_terminal_or_revoked(entry, &self.host_policy) {
            return Ok(ClaimDecision::Outcome(early));
        }
        claim_pending_entry(entry, provider, validated.code, validated.error, &self.host_policy)
    }

    fn fail_claimed_attempt(&self, attempt_id: &str, reason: &str) -> CallbackOutcome {
        let Ok(mut guard) = self.lock_inner() else {
            return CallbackOutcome::Invalid("registry lock poisoned".to_owned());
        };
        let Some(entry) = guard.attempts.get_mut(attempt_id) else {
            return CallbackOutcome::Invalid("attempt missing".to_owned());
        };
        if entry.attempt.state.is_terminal() {
            return CallbackOutcome::Replay {
                status: 409,
                attempt_id: attempt_id.to_owned(),
                reason: format!("attempt already {}", entry.attempt.state.as_str()),
            };
        }
        entry.transition_terminal(
            AttemptState::Denied {
                reason: scrub_oauth_code(reason),
            },
            &self.host_policy,
        );
        CallbackOutcome::Denied(entry.snapshot())
    }

    fn complete_claimed_attempt(
        &self,
        attempt_id: &str,
        thing_id: &ThingId,
        cred: ExchangedCredential,
    ) -> CallbackOutcome {
        if !self.is_attempt_still_pending(attempt_id) {
            return CallbackOutcome::Replay {
                status: 409,
                attempt_id: attempt_id.to_owned(),
                reason: "attempt cancelled or revoked during exchange".to_owned(),
            };
        }
        let mut payload = match serde_json::to_vec(&cred) {
            Ok(bytes) => bytes,
            Err(_) => return self.fail_claimed_attempt(attempt_id, "credential serialization failed"),
        };
        let put_res = self.vault.put(thing_id, &payload);
        payload.zeroize();
        let secret_ref_id = match put_res {
            Ok(id) => id,
            Err(err) => return self.fail_claimed_attempt(attempt_id, &format!("vault seal failed: {err}")),
        };
        self.finalize_completed(attempt_id, thing_id, secret_ref_id)
    }

    fn is_attempt_still_pending(&self, attempt_id: &str) -> bool {
        self.lock_inner().ok().is_some_and(|guard| {
            guard.attempts.get(attempt_id).is_some_and(|e| {
                !e.attempt.state.is_terminal() && !self.host_policy.snapshot().is_sign_in_revoked(&e.attempt.sign_in_id)
            })
        })
    }

    fn finalize_completed(&self, attempt_id: &str, thing_id: &ThingId, secret_ref_id: SecretId) -> CallbackOutcome {
        let Ok(mut guard) = self.lock_inner() else {
            drop(self.vault.delete(thing_id, &secret_ref_id));
            return CallbackOutcome::Invalid("registry lock poisoned".to_owned());
        };
        let Some(entry) = guard.attempts.get_mut(attempt_id) else {
            drop(self.vault.delete(thing_id, &secret_ref_id));
            return CallbackOutcome::Invalid("attempt missing".to_owned());
        };
        if entry.attempt.state.is_terminal()
            || self
                .host_policy
                .snapshot()
                .is_sign_in_revoked(&entry.attempt.sign_in_id)
        {
            drop(self.vault.delete(thing_id, &secret_ref_id));
            return CallbackOutcome::Replay {
                status: 409,
                attempt_id: attempt_id.to_owned(),
                reason: "attempt closed before sealing".to_owned(),
            };
        }
        entry.transition_terminal(AttemptState::Completed { secret_ref_id }, &self.host_policy);
        CallbackOutcome::Completed(entry.snapshot())
    }

    fn register_revocation_link(self: &Arc<Self>, sign_in_id: &str) -> SignInLinkToken {
        let weak_self = Arc::downgrade(self);
        let sign_in_for_cb = sign_in_id.to_owned();
        self.host_policy.links().record(
            sign_in_id.to_owned(),
            Arc::new(move || {
                if let Some(reg) = weak_self.upgrade() {
                    let _ = reg.revoke_sign_in(&sign_in_for_cb);
                }
            }),
        )
    }

    pub fn get_attempt(
        &self,
        attempt_id: &str,
        caller_person_id: &str,
        is_owner: bool,
        now_ms: u64,
    ) -> Result<AttemptSnapshot, RoamOAuthError> {
        let mut guard = self.lock_inner()?;
        purge_expired_locked(&mut guard, &self.host_policy, now_ms);
        let entry = guard
            .attempts
            .get(attempt_id)
            .ok_or_else(|| RoamOAuthError::AttemptNotFound(attempt_id.to_owned()))?;
        if !is_owner && entry.attempt.person_id != caller_person_id {
            return Err(RoamOAuthError::Forbidden(
                "cannot inspect another person's sign-in attempt".to_owned(),
            ));
        }
        Ok(entry.snapshot())
    }

    pub fn subscribe_attempt(
        &self,
        attempt_id: &str,
        caller_person_id: &str,
        caller_sign_in_id: &str,
    ) -> Result<watch::Receiver<Option<AttemptSnapshot>>, RoamOAuthError> {
        let guard = self.lock_inner()?;
        let entry = guard
            .attempts
            .get(attempt_id)
            .ok_or_else(|| RoamOAuthError::AttemptNotFound(attempt_id.to_owned()))?;
        if entry.attempt.person_id != caller_person_id || entry.attempt.sign_in_id != caller_sign_in_id {
            return Err(RoamOAuthError::Forbidden(
                "only the originating person and sign-in may watch this attempt".to_owned(),
            ));
        }
        Ok(entry.watcher.subscribe())
    }

    pub fn cancel_attempt(
        &self,
        attempt_id: &str,
        caller_person_id: &str,
        is_owner: bool,
        now_ms: u64,
    ) -> Result<AttemptSnapshot, RoamOAuthError> {
        let mut guard = self.lock_inner()?;
        purge_expired_locked(&mut guard, &self.host_policy, now_ms);
        let entry = guard
            .attempts
            .get_mut(attempt_id)
            .ok_or_else(|| RoamOAuthError::AttemptNotFound(attempt_id.to_owned()))?;
        if !is_owner && entry.attempt.person_id != caller_person_id {
            return Err(RoamOAuthError::Forbidden(
                "cannot cancel another person's sign-in attempt".to_owned(),
            ));
        }
        if entry.attempt.state.is_terminal() {
            return Err(RoamOAuthError::AlreadyTerminal {
                attempt_id: attempt_id.to_owned(),
                state: entry.attempt.state.as_str(),
            });
        }
        entry.transition_terminal(AttemptState::Cancelled, &self.host_policy);
        Ok(entry.snapshot())
    }

    pub fn revoke_sign_in(&self, sign_in_id: &str) -> usize {
        let Ok(mut guard) = self.lock_inner() else {
            return 0;
        };
        let mut cancelled = 0;
        for entry in guard.attempts.values_mut() {
            if entry.attempt.sign_in_id == sign_in_id
                && entry.transition_terminal(AttemptState::Cancelled, &self.host_policy)
            {
                cancelled += 1;
            }
        }
        cancelled
    }

    pub fn purge_expired(&self, now_ms: u64) -> usize {
        let Ok(mut guard) = self.lock_inner() else {
            return 0;
        };
        purge_expired_locked(&mut guard, &self.host_policy, now_ms)
    }

    pub fn shutdown(&self) -> usize {
        let Ok(mut guard) = self.lock_inner() else {
            return 0;
        };
        let mut cancelled = 0;
        for entry in guard.attempts.values_mut() {
            if entry.transition_terminal(AttemptState::Cancelled, &self.host_policy) {
                cancelled += 1;
            }
        }
        cancelled
    }

    pub fn pending_count(&self, now_ms: u64) -> usize {
        let Ok(mut guard) = self.lock_inner() else {
            return 0;
        };
        purge_expired_locked(&mut guard, &self.host_policy, now_ms);
        guard
            .attempts
            .values()
            .filter(|e| !e.attempt.state.is_terminal())
            .count()
    }

    fn lock_inner(&self) -> Result<std::sync::MutexGuard<'_, RegistryInner>, RoamOAuthError> {
        self.inner
            .lock()
            .map_err(|_| RoamOAuthError::Internal("oauth registry lock poisoned".to_owned()))
    }
}

/// Binds an OAuth callback TCP listener, mapping port collisions to `RoamOAuthError::CallbackPortConflict`.
pub async fn bind_callback_listener(host: &str, port: u16) -> Result<TcpListener, RoamOAuthError> {
    TcpListener::bind((host, port)).await.map_err(|err| {
        if err.kind() == ErrorKind::AddrInUse {
            RoamOAuthError::CallbackPortConflict {
                host: host.to_owned(),
                port,
            }
        } else {
            RoamOAuthError::Internal(format!("failed to bind callback listener on {host}:{port}: {err}"))
        }
    })
}

fn validate_start_params(params: &StartAttemptParams, host_policy: &SharedHostPolicy) -> Result<(), RoamOAuthError> {
    if host_policy.snapshot().is_sign_in_revoked(&params.sign_in_id) {
        return Err(RoamOAuthError::SignInRevoked(params.sign_in_id.clone()));
    }
    if params.person_id.trim().is_empty() || params.sign_in_id.trim().is_empty() {
        return Err(RoamOAuthError::InvalidRequest(
            "person_id and sign_in_id must not be empty".to_owned(),
        ));
    }
    Ok(())
}

fn find_attempt_by_state(attempts: &BTreeMap<String, AttemptEntry>, candidate_state: &str) -> Option<String> {
    attempts
        .iter()
        .find(|(_, entry)| verify_state_hash_ct(&entry.state_hash, candidate_state))
        .map(|(id, _)| id.clone())
}

fn claim_pending_entry(
    entry: &mut AttemptEntry,
    provider: Option<OAuthProviderConfig>,
    code: Option<String>,
    error: Option<String>,
    host_policy: &SharedHostPolicy,
) -> Result<ClaimDecision, RoamOAuthError> {
    if let Some(err_code) = error {
        entry.transition_terminal(
            AttemptState::Denied {
                reason: scrub_oauth_code(&err_code),
            },
            host_policy,
        );
        return Ok(ClaimDecision::Outcome(CallbackOutcome::Denied(entry.snapshot())));
    }
    let Some(code) = code else {
        return Ok(ClaimDecision::Outcome(CallbackOutcome::Invalid(
            "missing authorization code".to_owned(),
        )));
    };
    let Some(provider) = provider else {
        entry.transition_terminal(
            AttemptState::Denied {
                reason: "provider_unavailable".to_owned(),
            },
            host_policy,
        );
        return Ok(ClaimDecision::Outcome(CallbackOutcome::Denied(entry.snapshot())));
    };
    entry.claimed = true;
    let req = TokenExchangeRequest {
        token_url: provider.token_url,
        client_id: provider.client_id,
        code,
        redirect_uri: entry.redirect_uri.clone(),
        pkce_verifier: entry.pkce_verifier.take(),
        provider_id: entry.attempt.provider_id.clone(),
        person_id: entry.attempt.person_id.clone(),
        attempt_id: entry.attempt.attempt_id.clone(),
    };
    Ok(ClaimDecision::Exchange {
        attempt_id: entry.attempt.attempt_id.clone(),
        thing_id: entry.credential_thing_id.clone(),
        req,
    })
}

fn check_terminal_or_revoked(entry: &mut AttemptEntry, host_policy: &SharedHostPolicy) -> Option<CallbackOutcome> {
    match &entry.attempt.state {
        AttemptState::Expired => Some(CallbackOutcome::Expired {
            attempt_id: entry.attempt.attempt_id.clone(),
        }),
        AttemptState::Completed { .. } | AttemptState::Cancelled | AttemptState::Denied { .. } => {
            Some(CallbackOutcome::Replay {
                status: 409,
                attempt_id: entry.attempt.attempt_id.clone(),
                reason: format!("attempt already {}", entry.attempt.state.as_str()),
            })
        }
        AttemptState::Pending { .. } if entry.claimed => Some(CallbackOutcome::Replay {
            status: 409,
            attempt_id: entry.attempt.attempt_id.clone(),
            reason: "attempt callback already claimed".to_owned(),
        }),
        AttemptState::Pending { .. } if host_policy.snapshot().is_sign_in_revoked(&entry.attempt.sign_in_id) => {
            entry.transition_terminal(AttemptState::Cancelled, host_policy);
            Some(CallbackOutcome::Replay {
                status: 409,
                attempt_id: entry.attempt.attempt_id.clone(),
                reason: "sign-in revoked".to_owned(),
            })
        }
        AttemptState::Pending { .. } => None,
    }
}

fn purge_expired_locked(guard: &mut RegistryInner, host_policy: &SharedHostPolicy, now_ms: u64) -> usize {
    let mut expired = 0;
    for entry in guard.attempts.values_mut() {
        let is_expired = matches!(
            entry.attempt.state,
            AttemptState::Pending { expires_at_ms, .. } if now_ms >= expires_at_ms
        );
        if is_expired && entry.transition_terminal(AttemptState::Expired, host_policy) {
            expired += 1;
        }
    }
    expired
}

fn build_authorize_url(
    provider: &OAuthProviderConfig,
    redirect_uri: &str,
    state: &str,
    pkce: Option<&PkcePair>,
) -> String {
    let sep = if provider.authorize_url.contains('?') { '&' } else { '?' };
    let mut url = format!(
        "{}{sep}response_type=code&client_id={}&redirect_uri={}&state={}",
        provider.authorize_url,
        percent_encode(&provider.client_id),
        percent_encode(redirect_uri),
        percent_encode(state),
    );
    if !provider.scopes.is_empty() {
        url.push_str("&scope=");
        url.push_str(&percent_encode(&provider.scopes.join(" ")));
    }
    if let Some(pair) = pkce {
        url.push_str("&code_challenge=");
        url.push_str(&percent_encode(&pair.challenge));
        url.push_str("&code_challenge_method=S256");
    }
    url
}

fn credential_thing_id(person_id: &str, provider_id: &str, seq: u64) -> Result<ThingId, RoamOAuthError> {
    const HEX: [char; 16] = [
        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
    ];
    let digest = sha256_bytes(format!("{person_id}:{provider_id}:{seq}").as_bytes());
    let mut hex = String::with_capacity(16);
    for &b in &digest[..8] {
        hex.push(HEX[usize::from(b >> 4)]);
        hex.push(HEX[usize::from(b & 0x0F)]);
    }
    let raw = format!("thg_oauth_{hex}");
    ThingId::try_from(raw.as_str())
        .map_err(|err| RoamOAuthError::Internal(format!("failed to construct credential thing id: {err}")))
}

//! Radius account state machine, PKCE/nonce callback binding, installation selection,
//! allowed-address enforcement, remote browser identity binding, and invite admission.

use crate::oauth::pkce::{PkcePair, generate_pkce_s256, generate_state_token, sha256_bytes, verify_state_hash_ct};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub const DEFAULT_RADIUS_GATEWAY: &str = "https://radius.earendil.works";
pub const RADIUS_SIGN_IN_PROVIDER: &str = "radius";
pub const ADMISSION_PROVIDER: &str = "pi.radius.admission";
pub const DEFAULT_RADIUS_ATTEMPT_TTL_MS: u64 = 10 * 60 * 1000;
pub const OPTIONAL_SERVICE_OFFERS: &[&str] = &["pi.mcp", "pi.model-tools", "pi.terminals", "pi.ports"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum RadiusState {
    SignedOut,
    PendingCallback {
        nonce: String,
        device_id: String,
    },
    Connected {
        account_id: String,
        installation_id: String,
        relay_epoch: u64,
    },
    Reconnecting {
        attempts: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadiusInstallation {
    pub id: String,
    pub name: String,
    pub origin: String,
    #[serde(default)]
    pub allowed_addresses: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwardOriginTemplates {
    pub forward: Option<String>,
    pub public_forward: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemotePrincipal {
    Owner {
        id: String,
    },
    User {
        id: String,
        organization_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        email: Option<String>,
        #[serde(default)]
        joining: bool,
    },
    ServiceAccount {
        id: String,
        organization_id: String,
    },
    Guest {
        id: String,
    },
    Joining {
        id: String,
    },
}

impl RemotePrincipal {
    pub fn identity_key(&self, gateway: &str) -> (String, String) {
        let roster = roster_provider(gateway);
        match self {
            Self::Owner { id } => ("pi.radius.remote-owner".to_owned(), id.clone()),
            Self::User { id, .. } | Self::ServiceAccount { id, .. } => (roster, id.clone()),
            Self::Guest { id } | Self::Joining { id } => (ADMISSION_PROVIDER.to_owned(), id.clone()),
        }
    }

    pub fn is_owner(&self) -> bool {
        matches!(self, Self::Owner { .. })
    }
}

pub fn roster_provider(gateway: &str) -> String {
    if gateway.trim_end_matches('/') == DEFAULT_RADIUS_GATEWAY {
        RADIUS_SIGN_IN_PROVIDER.to_owned()
    } else {
        format!("{RADIUS_SIGN_IN_PROVIDER}:{gateway}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShareMode {
    DirectInvite,
    RosterMember,
    Unsupported(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadiusInvite {
    pub invite_id: String,
    pub token: String,
    pub installation_id: String,
    pub share_mode: ShareMode,
    pub revoked: bool,
    pub redeemed_by: Option<String>,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdmittedRemoteIdentity {
    pub provider: String,
    pub subject: String,
    pub installation_id: String,
    pub invite_token: Option<String>,
    pub is_owner: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartLoginResponse {
    pub attempt_id: String,
    pub authorize_url: String,
    pub nonce: String,
    pub code_challenge: String,
    pub device_id: String,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallbackCompletion {
    pub nonce: String,
    pub device_id: String,
    pub code_verifier: Option<String>,
    pub account_id: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub installations: Vec<RadiusInstallation>,
    pub selected_installation_id: Option<String>,
    pub origin: Option<String>,
    pub join_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogoutReport {
    pub ok: bool,
    pub relay_disabled: bool,
    pub local_sessions_revoked: bool,
    pub previous_account_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshFailure {
    Transient,
    Permanent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetrySchedule {
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for RetrySchedule {
    fn default() -> Self {
        Self {
            base_delay_ms: 1_000,
            max_delay_ms: 30_000,
        }
    }
}

impl RetrySchedule {
    pub fn delay_for_attempt(&self, attempt: u32) -> u64 {
        let shift = attempt.saturating_sub(1).min(16);
        let factor = 1_u64.checked_shl(shift).unwrap_or(u64::MAX);
        self.base_delay_ms.saturating_mul(factor).min(self.max_delay_ms)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RadiusError {
    NotSignedIn,
    InvalidState(String),
    InvalidNonce,
    DeviceMismatch,
    PkceMismatch,
    AttemptExpired,
    WrongInstallation { expected: String, actual: String },
    AddressNotAllowed { address: String },
    DuplicateIdentity { provider: String, subject: String },
    RevokedInvite,
    InvalidInvite(String),
    UnsupportedSharing(String),
    RefreshFailed(String),
    RelayClosed,
    CryptoFailed(String),
}

impl RadiusError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::NotSignedIn
            | Self::InvalidNonce
            | Self::DeviceMismatch
            | Self::PkceMismatch
            | Self::RefreshFailed(_) => 401,
            Self::WrongInstallation { .. } | Self::AddressNotAllowed { .. } | Self::RevokedInvite => 403,
            Self::DuplicateIdentity { .. } => 409,
            Self::AttemptExpired | Self::InvalidInvite(_) | Self::InvalidState(_) | Self::UnsupportedSharing(_) => 400,
            Self::RelayClosed => 503,
            Self::CryptoFailed(_) => 500,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::NotSignedIn => "not_signed_in",
            Self::InvalidState(_) => "invalid_state",
            Self::InvalidNonce => "invalid_nonce",
            Self::DeviceMismatch => "device_mismatch",
            Self::PkceMismatch => "pkce_mismatch",
            Self::AttemptExpired => "attempt_expired",
            Self::WrongInstallation { .. } => "wrong_installation",
            Self::AddressNotAllowed { .. } => "address_not_allowed",
            Self::DuplicateIdentity { .. } => "duplicate_identity",
            Self::RevokedInvite => "revoked_invite",
            Self::InvalidInvite(_) => "invalid_invite",
            Self::UnsupportedSharing(_) => "unsupported_sharing",
            Self::RefreshFailed(_) => "refresh_failed",
            Self::RelayClosed => "relay_closed",
            Self::CryptoFailed(_) => "crypto_failed",
        }
    }
}

impl fmt::Display for RadiusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSignedIn => write!(f, "installation is not signed in to Radius"),
            Self::InvalidState(msg) => write!(f, "invalid Radius state: {msg}"),
            Self::InvalidNonce => write!(f, "callback nonce verification failed"),
            Self::DeviceMismatch => write!(f, "callback device binding mismatch"),
            Self::PkceMismatch => write!(f, "PKCE verifier mismatch"),
            Self::AttemptExpired => write!(f, "login attempt expired"),
            Self::WrongInstallation { expected, actual } => {
                write!(
                    f,
                    "request targets installation `{actual}`, but selected installation is `{expected}`"
                )
            }
            Self::AddressNotAllowed { address } => write!(f, "remote address `{address}` is not allowed"),
            Self::DuplicateIdentity { provider, subject } => {
                write!(f, "remote identity `{provider}:{subject}` is already admitted")
            }
            Self::RevokedInvite => write!(f, "invite link has been revoked"),
            Self::InvalidInvite(msg) => write!(f, "invalid invite: {msg}"),
            Self::UnsupportedSharing(mode) => write!(f, "unsupported sharing mode: {mode}"),
            Self::RefreshFailed(msg) => write!(f, "Radius token refresh failed: {msg}"),
            Self::RelayClosed => write!(f, "Radius relay is not connected"),
            Self::CryptoFailed(msg) => write!(f, "cryptographic failure: {msg}"),
        }
    }
}

impl std::error::Error for RadiusError {}

#[derive(Clone, Debug)]
struct PendingAttempt {
    gateway_url: String,
    device_id: String,
    nonce_hash: [u8; 32],
    pkce: PkcePair,
    expires_at_ms: u64,
}

#[derive(Clone, Debug)]
pub struct RadiusAccountSession {
    pub account_id: String,
    pub gateway_url: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub selected_installation_id: String,
    pub installations: Vec<RadiusInstallation>,
    pub custom_allowed_addresses: Vec<String>,
    pub origin: Option<String>,
    pub join_url: Option<String>,
    pub forward_origins: ForwardOriginTemplates,
}

impl RadiusAccountSession {
    pub fn selected_installation(&self) -> Option<&RadiusInstallation> {
        self.installations
            .iter()
            .find(|inst| inst.id == self.selected_installation_id)
    }

    pub fn effective_allowed_addresses(&self) -> Vec<String> {
        let mut out = BTreeSet::new();
        if let Some(inst) = self.selected_installation() {
            if !inst.origin.is_empty() {
                out.insert(normalize_address(&inst.origin));
            }
            for addr in &inst.allowed_addresses {
                if !addr.is_empty() {
                    out.insert(normalize_address(addr));
                }
            }
        }
        if let Some(origin) = &self.origin
            && !origin.is_empty()
        {
            out.insert(normalize_address(origin));
        }
        for addr in &self.custom_allowed_addresses {
            if !addr.is_empty() {
                out.insert(normalize_address(addr));
            }
        }
        out.into_iter().collect()
    }
}

#[derive(Clone, Debug)]
pub struct RadiusAccountState {
    state: RadiusState,
    pending: Option<PendingAttempt>,
    session: Option<RadiusAccountSession>,
    relay_active: bool,
    relay_epoch: u64,
    invites: BTreeMap<String, RadiusInvite>,
    revoked_invite_tokens: BTreeSet<String>,
    admitted: BTreeMap<(String, String), AdmittedRemoteIdentity>,
    present_optional_offers: BTreeSet<String>,
    retry_schedule: RetrySchedule,
}

impl Default for RadiusAccountState {
    fn default() -> Self {
        Self::new(RetrySchedule::default())
    }
}

impl RadiusAccountState {
    pub fn new(retry_schedule: RetrySchedule) -> Self {
        Self {
            state: RadiusState::SignedOut,
            pending: None,
            session: None,
            relay_active: false,
            relay_epoch: 0,
            invites: BTreeMap::new(),
            revoked_invite_tokens: BTreeSet::new(),
            admitted: BTreeMap::new(),
            present_optional_offers: BTreeSet::new(),
            retry_schedule,
        }
    }

    pub fn state(&self) -> &RadiusState {
        &self.state
    }

    pub fn relay_active(&self) -> bool {
        self.relay_active
    }

    pub fn relay_epoch(&self) -> u64 {
        self.relay_epoch
    }

    pub fn session(&self) -> Option<&RadiusAccountSession> {
        self.session.as_ref()
    }

    pub fn retry_schedule(&self) -> RetrySchedule {
        self.retry_schedule
    }

    pub fn set_retry_schedule(&mut self, schedule: RetrySchedule) {
        self.retry_schedule = schedule;
    }

    pub fn set_present_optional_offers(&mut self, offers: impl IntoIterator<Item = String>) {
        self.present_optional_offers = offers.into_iter().collect();
    }

    pub fn optional_offers_status(&self) -> Value {
        let available: Vec<&str> = OPTIONAL_SERVICE_OFFERS
            .iter()
            .copied()
            .filter(|c| self.present_optional_offers.contains(*c))
            .collect();
        let absent: Vec<&str> = OPTIONAL_SERVICE_OFFERS
            .iter()
            .copied()
            .filter(|c| !self.present_optional_offers.contains(*c))
            .collect();
        json!({
            "optionalOffers": OPTIONAL_SERVICE_OFFERS,
            "available": available,
            "absent": absent,
            "degraded": !absent.is_empty(),
            "activation": "ok",
        })
    }

    pub fn start_login(
        &mut self,
        gateway_url: Option<&str>,
        device_id: &str,
        now_ms: u64,
    ) -> Result<StartLoginResponse, RadiusError> {
        if device_id.trim().is_empty() {
            return Err(RadiusError::InvalidState("device_id must not be empty".to_owned()));
        }
        let gateway = resolve_gateway_url(gateway_url);
        let (nonce, nonce_hash) = generate_state_token().map_err(|e| RadiusError::CryptoFailed(e.to_string()))?;
        let pkce = generate_pkce_s256().map_err(|e| RadiusError::CryptoFailed(e.to_string()))?;
        let response = build_start_response(&gateway, &nonce, &pkce.challenge, device_id, now_ms)?;
        self.pending = Some(PendingAttempt {
            gateway_url: gateway,
            device_id: device_id.to_owned(),
            nonce_hash,
            pkce,
            expires_at_ms: response.expires_at_ms,
        });
        if self.session.is_none() {
            self.state = RadiusState::PendingCallback {
                nonce,
                device_id: device_id.to_owned(),
            };
        }
        Ok(response)
    }

    pub fn complete_callback(&mut self, input: CallbackCompletion, now_ms: u64) -> Result<RadiusState, RadiusError> {
        let pending = self
            .pending
            .as_ref()
            .ok_or_else(|| RadiusError::InvalidState("no pending login attempt".to_owned()))?;
        if now_ms > pending.expires_at_ms {
            self.pending = None;
            if self.session.is_none() {
                self.state = RadiusState::SignedOut;
            }
            return Err(RadiusError::AttemptExpired);
        }
        verify_pending_binding(pending, &input)?;
        let selected_id =
            resolve_selected_installation(&input.installations, input.selected_installation_id.as_deref())?;
        let gateway_url = pending.gateway_url.clone();
        self.pending = None;
        self.relay_epoch = self.relay_epoch.saturating_add(1);
        self.relay_active = true;
        self.session = Some(RadiusAccountSession {
            account_id: input.account_id.clone(),
            gateway_url,
            access_token: input.access_token,
            refresh_token: input.refresh_token,
            selected_installation_id: selected_id.clone(),
            installations: input.installations,
            custom_allowed_addresses: Vec::new(),
            origin: input.origin,
            join_url: input.join_url,
            forward_origins: ForwardOriginTemplates {
                forward: None,
                public_forward: None,
            },
        });
        self.state = RadiusState::Connected {
            account_id: input.account_id,
            installation_id: selected_id,
            relay_epoch: self.relay_epoch,
        };
        Ok(self.state.clone())
    }

    pub fn select_installation(&mut self, installation_id: &str) -> Result<RadiusState, RadiusError> {
        let session = self.session.as_mut().ok_or(RadiusError::NotSignedIn)?;
        if !session.installations.iter().any(|inst| inst.id == installation_id) {
            return Err(RadiusError::WrongInstallation {
                expected: session.selected_installation_id.clone(),
                actual: installation_id.to_owned(),
            });
        }
        session.selected_installation_id = installation_id.to_owned();
        if let RadiusState::Connected {
            account_id,
            relay_epoch,
            ..
        } = &self.state
        {
            self.state = RadiusState::Connected {
                account_id: account_id.clone(),
                installation_id: installation_id.to_owned(),
                relay_epoch: *relay_epoch,
            };
        }
        Ok(self.state.clone())
    }

    pub fn set_allowed_addresses(&mut self, addresses: Vec<String>) -> Result<Vec<String>, RadiusError> {
        let session = self.session.as_mut().ok_or(RadiusError::NotSignedIn)?;
        session.custom_allowed_addresses = addresses.into_iter().map(|a| normalize_address(&a)).collect();
        Ok(session.effective_allowed_addresses())
    }

    pub fn update_relay_metadata(
        &mut self,
        origin: Option<String>,
        join_url: Option<String>,
        forward_origins: ForwardOriginTemplates,
    ) {
        if let Some(session) = self.session.as_mut() {
            if origin.is_some() {
                session.origin = origin;
            }
            if join_url.is_some() {
                session.join_url = join_url;
            }
            session.forward_origins = forward_origins;
        }
    }

    pub fn authorize_remote_request(
        &self,
        installation_id: &str,
        address: &str,
        principal: &RemotePrincipal,
    ) -> Result<AdmittedRemoteIdentity, RadiusError> {
        if !self.relay_active || !matches!(self.state, RadiusState::Connected { .. }) {
            return Err(RadiusError::RelayClosed);
        }
        let session = self.session.as_ref().ok_or(RadiusError::NotSignedIn)?;
        ensure_selected_installation(session, installation_id)?;
        let normalized = normalize_address(address);
        if !session.effective_allowed_addresses().iter().any(|c| c == &normalized) {
            return Err(RadiusError::AddressNotAllowed {
                address: address.to_owned(),
            });
        }
        let (provider, subject) = principal.identity_key(&session.gateway_url);
        if let Some(admitted) = self.admitted.get(&(provider.clone(), subject.clone())) {
            if let Some(tok) = &admitted.invite_token
                && self.revoked_invite_tokens.contains(tok)
            {
                return Err(RadiusError::RevokedInvite);
            }
            if admitted.installation_id != installation_id {
                return Err(RadiusError::WrongInstallation {
                    expected: admitted.installation_id.clone(),
                    actual: installation_id.to_owned(),
                });
            }
            return Ok(admitted.clone());
        }
        Ok(AdmittedRemoteIdentity {
            provider,
            subject,
            installation_id: installation_id.to_owned(),
            invite_token: None,
            is_owner: principal.is_owner(),
        })
    }

    pub fn register_invite(
        &mut self,
        invite_id: String,
        token: String,
        installation_id: String,
        share_mode: ShareMode,
        expires_at_ms: u64,
    ) -> Result<RadiusInvite, RadiusError> {
        if let ShareMode::Unsupported(mode) = &share_mode {
            return Err(RadiusError::UnsupportedSharing(mode.clone()));
        }
        let session = self.session.as_ref().ok_or(RadiusError::NotSignedIn)?;
        ensure_selected_installation(session, &installation_id)?;
        let invite = RadiusInvite {
            invite_id,
            token: token.clone(),
            installation_id,
            share_mode,
            revoked: false,
            redeemed_by: None,
            expires_at_ms,
        };
        self.invites.insert(token, invite.clone());
        Ok(invite)
    }

    pub fn admit_invite(
        &mut self,
        token: &str,
        installation_id: &str,
        principal: &RemotePrincipal,
        now_ms: u64,
    ) -> Result<AdmittedRemoteIdentity, RadiusError> {
        if self.revoked_invite_tokens.contains(token) {
            return Err(RadiusError::RevokedInvite);
        }
        let session = self.session.as_ref().ok_or(RadiusError::NotSignedIn)?;
        ensure_selected_installation(session, installation_id)?;
        let (provider, subject) = principal.identity_key(&session.gateway_url);
        let invite = self
            .invites
            .get_mut(token)
            .ok_or_else(|| RadiusError::InvalidInvite("unknown invite token".to_owned()))?;
        validate_invite_redeemable(invite, installation_id, now_ms)?;
        if self.admitted.contains_key(&(provider.clone(), subject.clone())) {
            return Err(RadiusError::DuplicateIdentity { provider, subject });
        }
        invite.redeemed_by = Some(format!("{provider}:{subject}"));
        let identity = AdmittedRemoteIdentity {
            provider: provider.clone(),
            subject: subject.clone(),
            installation_id: installation_id.to_owned(),
            invite_token: Some(token.to_owned()),
            is_owner: principal.is_owner(),
        };
        self.admitted.insert((provider, subject), identity.clone());
        Ok(identity)
    }

    pub fn revoke_invite(&mut self, token: &str) -> bool {
        self.revoked_invite_tokens.insert(token.to_owned());
        let existed = if let Some(invite) = self.invites.get_mut(token) {
            invite.revoked = true;
            true
        } else {
            false
        };
        self.admitted
            .retain(|_, admitted| admitted.invite_token.as_deref() != Some(token));
        existed
    }

    pub fn mark_relay_disconnected(&mut self) -> RadiusState {
        self.relay_active = false;
        let next_attempts = match &self.state {
            RadiusState::Reconnecting { attempts } => attempts.saturating_add(1),
            RadiusState::Connected { .. } => 1,
            other => return other.clone(),
        };
        if self.session.is_some() {
            self.state = RadiusState::Reconnecting {
                attempts: next_attempts,
            };
        } else {
            self.state = RadiusState::SignedOut;
        }
        self.state.clone()
    }

    pub fn apply_token_refresh(
        &mut self,
        result: Result<(String, Option<String>), RefreshFailure>,
    ) -> Result<RadiusState, RadiusError> {
        match result {
            Ok((access_token, refresh_token)) => {
                let session = self.session.as_mut().ok_or(RadiusError::NotSignedIn)?;
                session.access_token = access_token;
                if refresh_token.is_some() {
                    session.refresh_token = refresh_token;
                }
                Ok(self.state.clone())
            }
            Err(RefreshFailure::Transient) => Ok(self.mark_relay_disconnected()),
            Err(RefreshFailure::Permanent) => {
                self.relay_active = false;
                self.session = None;
                self.pending = None;
                self.state = RadiusState::SignedOut;
                Err(RadiusError::RefreshFailed("permanent token refresh failure".to_owned()))
            }
        }
    }

    pub fn mark_relay_reconnected(&mut self) -> Result<RadiusState, RadiusError> {
        let session = self.session.as_ref().ok_or(RadiusError::NotSignedIn)?;
        self.relay_epoch = self.relay_epoch.saturating_add(1);
        self.relay_active = true;
        self.state = RadiusState::Connected {
            account_id: session.account_id.clone(),
            installation_id: session.selected_installation_id.clone(),
            relay_epoch: self.relay_epoch,
        };
        Ok(self.state.clone())
    }

    pub fn logout(&mut self) -> LogoutReport {
        let previous_account_id = self.session.take().map(|s| s.account_id);
        self.pending = None;
        self.relay_active = false;
        self.state = RadiusState::SignedOut;
        LogoutReport {
            ok: true,
            relay_disabled: true,
            local_sessions_revoked: false,
            previous_account_id,
        }
    }

    pub fn status_payload(&self, local_owner_sessions_active: usize) -> Value {
        let session = self.session.as_ref();
        json!({
            "state": self.state,
            "relayActive": self.relay_active,
            "relayEpoch": self.relay_epoch,
            "accountId": session.map(|s| s.account_id.as_str()),
            "gatewayUrl": session.map(|s| s.gateway_url.as_str()),
            "selectedInstallationId": session.map(|s| s.selected_installation_id.as_str()),
            "installations": session.map(|s| &s.installations),
            "allowedAddresses": session.map_or_default(RadiusAccountSession::effective_allowed_addresses),
            "origin": session.and_then(|s| s.origin.as_deref()),
            "joinUrl": session.and_then(|s| s.join_url.as_deref()),
            "admittedCount": self.admitted.len(),
            "revokedInviteCount": self.revoked_invite_tokens.len(),
            "localOwnerSessionsActive": local_owner_sessions_active,
            "optionalOffers": self.optional_offers_status(),
        })
    }
}

fn resolve_gateway_url(gateway_url: Option<&str>) -> String {
    gateway_url
        .filter(|u| !u.trim().is_empty())
        .unwrap_or(DEFAULT_RADIUS_GATEWAY)
        .trim_end_matches('/')
        .to_owned()
}

fn build_start_response(
    gateway: &str,
    nonce: &str,
    challenge: &str,
    device_id: &str,
    now_ms: u64,
) -> Result<StartLoginResponse, RadiusError> {
    let (attempt_id, _) = generate_state_token().map_err(|e| RadiusError::CryptoFailed(e.to_string()))?;
    Ok(StartLoginResponse {
        attempt_id,
        authorize_url: format!(
            "{gateway}/oauth/authorize?device_id={device_id}&state={nonce}&code_challenge={challenge}&code_challenge_method=S256"
        ),
        nonce: nonce.to_owned(),
        code_challenge: challenge.to_owned(),
        device_id: device_id.to_owned(),
        expires_at_ms: now_ms.saturating_add(DEFAULT_RADIUS_ATTEMPT_TTL_MS),
    })
}

fn verify_pending_binding(pending: &PendingAttempt, input: &CallbackCompletion) -> Result<(), RadiusError> {
    if !verify_state_hash_ct(&pending.nonce_hash, &input.nonce) {
        return Err(RadiusError::InvalidNonce);
    }
    if pending.device_id != input.device_id {
        return Err(RadiusError::DeviceMismatch);
    }
    if let Some(verifier) = &input.code_verifier {
        let computed = URL_SAFE_NO_PAD.encode(sha256_bytes(verifier.as_bytes()));
        if computed != pending.pkce.challenge {
            return Err(RadiusError::PkceMismatch);
        }
    }
    Ok(())
}

fn ensure_selected_installation(session: &RadiusAccountSession, installation_id: &str) -> Result<(), RadiusError> {
    if session.selected_installation_id != installation_id {
        return Err(RadiusError::WrongInstallation {
            expected: session.selected_installation_id.clone(),
            actual: installation_id.to_owned(),
        });
    }
    Ok(())
}

fn validate_invite_redeemable(invite: &RadiusInvite, installation_id: &str, now_ms: u64) -> Result<(), RadiusError> {
    if invite.revoked {
        return Err(RadiusError::RevokedInvite);
    }
    if let ShareMode::Unsupported(mode) = &invite.share_mode {
        return Err(RadiusError::UnsupportedSharing(mode.clone()));
    }
    if invite.installation_id != installation_id {
        return Err(RadiusError::WrongInstallation {
            expected: invite.installation_id.clone(),
            actual: installation_id.to_owned(),
        });
    }
    if now_ms > invite.expires_at_ms {
        return Err(RadiusError::InvalidInvite("invite expired".to_owned()));
    }
    if invite.redeemed_by.is_some() {
        return Err(RadiusError::InvalidInvite("invite already redeemed".to_owned()));
    }
    Ok(())
}

fn resolve_selected_installation(
    installations: &[RadiusInstallation],
    requested: Option<&str>,
) -> Result<String, RadiusError> {
    if installations.is_empty() {
        return Err(RadiusError::InvalidState(
            "callback returned no installations".to_owned(),
        ));
    }
    match requested {
        Some(id) => {
            if installations.iter().any(|inst| inst.id == id) {
                Ok(id.to_owned())
            } else {
                Err(RadiusError::WrongInstallation {
                    expected: installations[0].id.clone(),
                    actual: id.to_owned(),
                })
            }
        }
        None => Ok(installations[0].id.clone()),
    }
}

pub fn normalize_address(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_ascii_lowercase()
}

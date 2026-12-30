//! Core data shapes, policies, quota/billing visibility, execution context, and errors.

use crate::radius::account::RadiusError;
use roam_core::wire::codec_error::{ChordError, ChordErrorCode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

pub const RADIUS_CARRIER_ID: &str = "radius-gateway";
pub const RADIUS_MACHINE_KIND: &str = "pi.radius.machine";
pub const DEFAULT_MAX_ACTIVE_LEASES: usize = 4;
pub const DEFAULT_LEASE_TTL_MS: u64 = 15 * 60 * 1000;
pub const DEFAULT_REQUEST_QUOTA_LIMIT: u64 = 1_000;
pub const DEFAULT_TOKEN_QUOTA_LIMIT: u64 = 1_000_000;
pub const DEFAULT_COST_CAP_MICROS: u64 = 10_000_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExecutionTarget {
    ThisDevice,
    Radius {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine_id: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionExecutionContext {
    pub session_id: String,
    pub principal_id: String,
    pub permissions: BTreeSet<String>,
    pub target: ExecutionTarget,
}

impl SessionExecutionContext {
    pub fn radius(
        session_id: impl Into<String>,
        principal_id: impl Into<String>,
        permissions: impl IntoIterator<Item = String>,
        machine_id: Option<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            principal_id: principal_id.into(),
            permissions: permissions.into_iter().collect(),
            target: ExecutionTarget::Radius { machine_id },
        }
    }

    pub fn has_permission(&self, perm: &str) -> bool {
        self.permissions.contains(perm) || self.permissions.contains("*")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadiusAuthGate {
    SignedOut,
    Active,
    Expired,
    Revoked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteAccessPolicy {
    pub allow_models: bool,
    pub allow_mcp: bool,
    pub allow_machines: bool,
    pub allow_terminals: bool,
    pub allow_private_forwards: bool,
    pub allow_public_forwards: bool,
    pub require_public_exposure_confirmation: bool,
    pub max_active_leases: usize,
    pub lease_ttl_ms: u64,
    pub allocation_denied: bool,
}

impl Default for RemoteAccessPolicy {
    fn default() -> Self {
        Self {
            allow_models: true,
            allow_mcp: true,
            allow_machines: true,
            allow_terminals: true,
            allow_private_forwards: true,
            allow_public_forwards: false,
            require_public_exposure_confirmation: true,
            max_active_leases: DEFAULT_MAX_ACTIVE_LEASES,
            lease_ttl_ms: DEFAULT_LEASE_TTL_MS,
            allocation_denied: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaSnapshot {
    pub requests_used: u64,
    pub requests_limit: u64,
    pub tokens_used: u64,
    pub tokens_limit: u64,
    pub active_leases: usize,
    pub max_leases: usize,
    pub cost_micros_used: u64,
    pub cost_cap_micros: u64,
    pub period_reset_at_ms: u64,
}

impl Default for QuotaSnapshot {
    fn default() -> Self {
        Self {
            requests_used: 0,
            requests_limit: DEFAULT_REQUEST_QUOTA_LIMIT,
            tokens_used: 0,
            tokens_limit: DEFAULT_TOKEN_QUOTA_LIMIT,
            active_leases: 0,
            max_leases: DEFAULT_MAX_ACTIVE_LEASES,
            cost_micros_used: 0,
            cost_cap_micros: DEFAULT_COST_CAP_MICROS,
            period_reset_at_ms: 0,
        }
    }
}

impl QuotaSnapshot {
    pub fn has_request_headroom(&self, additional_tokens: u64, additional_cost_micros: u64) -> bool {
        self.requests_used.saturating_add(1) <= self.requests_limit
            && self.tokens_used.saturating_add(additional_tokens) <= self.tokens_limit
            && self.cost_micros_used.saturating_add(additional_cost_micros) <= self.cost_cap_micros
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BillingVisibility {
    pub plan_name: String,
    pub currency: String,
    pub estimated_cost_micros: u64,
    pub cost_cap_micros: u64,
    pub remaining_budget_micros: u64,
    pub quota_utilization_bps: u32,
    pub billable_events: u64,
    pub no_charge_mode: bool,
}

impl Default for BillingVisibility {
    fn default() -> Self {
        Self {
            plan_name: "radius-standard".to_owned(),
            currency: "USD".to_owned(),
            estimated_cost_micros: 0,
            cost_cap_micros: DEFAULT_COST_CAP_MICROS,
            remaining_budget_micros: DEFAULT_COST_CAP_MICROS,
            quota_utilization_bps: 0,
            billable_events: 0,
            no_charge_mode: false,
        }
    }
}

impl BillingVisibility {
    pub fn sync_from_quota(&mut self, quota: &QuotaSnapshot) {
        self.estimated_cost_micros = quota.cost_micros_used;
        self.cost_cap_micros = quota.cost_cap_micros;
        self.remaining_budget_micros = quota.cost_cap_micros.saturating_sub(quota.cost_micros_used);
        let scaled = quota
            .requests_used
            .saturating_mul(10_000)
            .checked_div(quota.requests_limit)
            .unwrap_or(10_000);
        self.quota_utilization_bps = u32::try_from(scaled.min(10_000)).unwrap_or(10_000);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadiusMachineLifecycleState {
    Allocated,
    Attached,
    Suspended,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineLease {
    pub lease_id: String,
    pub machine_id: String,
    pub session_id: String,
    pub principal_id: String,
    pub allocated_at_ms: u64,
    pub expires_at_ms: u64,
    pub last_heartbeat_ms: u64,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadiusMachineRecord {
    pub machine_id: String,
    pub name: String,
    pub state: RadiusMachineLifecycleState,
    pub home_dir: String,
    pub lease: Option<MachineLease>,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayModelDescriptor {
    pub id: String,
    pub provider_kind: String,
    pub available: bool,
    pub cost_per_call_micros: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayMcpToolDescriptor {
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayMcpServerDescriptor {
    pub server_id: String,
    pub endpoint_url: String,
    pub available: bool,
    pub tools: Vec<GatewayMcpToolDescriptor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayServiceCatalog {
    pub available: bool,
    pub auth_gate: RadiusAuthGate,
    pub gateway_connected: bool,
    pub selected_machine_id: Option<String>,
    pub models: Vec<GatewayModelDescriptor>,
    pub mcp_servers: Vec<GatewayMcpServerDescriptor>,
    pub machines: Vec<RadiusMachineRecord>,
    pub active_streams: usize,
    pub active_terminals: usize,
    pub active_forwards: usize,
    pub quota: QuotaSnapshot,
    pub billing: BillingVisibility,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSpan {
    pub span_id: String,
    pub service: String,
    pub operation: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    pub gateway_rtt_ms: u64,
    pub total_ms: u64,
    pub overhead_ms: u64,
    pub ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveStreamHandle {
    pub stream_id: String,
    pub service: String,
    pub session_id: String,
    pub machine_id: Option<String>,
    pub auth_epoch: u64,
    pub started_at_ms: u64,
    pub closed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeardownReport {
    pub reason: String,
    pub closed_streams: usize,
    pub closed_terminals: usize,
    pub withdrawn_forwards: usize,
    pub released_leases: usize,
    pub fallback_to_this_device: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RadiusServiceError {
    NotAuthorized(String),
    CredentialExpired(String),
    AccountRevoked(String),
    GatewayDisconnected(String),
    NoSelectedMachine,
    AllocationDenied(String),
    QuotaExceeded(String),
    ProviderUnavailable(String),
    McpUnavailable(String),
    PermissionDenied { session_id: String, permission: String },
    PublicExposureDenied(String),
    FallbackForbidden,
    GatewayHttp(String),
    InvalidRequest(String),
    NotFound(String),
    LockPoisoned,
}

impl RadiusServiceError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotAuthorized(_) => "radius_not_authorized",
            Self::CredentialExpired(_) => "radius_credential_expired",
            Self::AccountRevoked(_) => "radius_account_revoked",
            Self::GatewayDisconnected(_) => "radius_gateway_disconnected",
            Self::NoSelectedMachine => "radius_no_selected_machine",
            Self::AllocationDenied(_) => "radius_allocation_denied",
            Self::QuotaExceeded(_) => "radius_quota_exceeded",
            Self::ProviderUnavailable(_) => "radius_provider_unavailable",
            Self::McpUnavailable(_) => "radius_mcp_unavailable",
            Self::PermissionDenied { .. } => "radius_permission_denied",
            Self::PublicExposureDenied(_) => "radius_public_exposure_denied",
            Self::FallbackForbidden => "radius_fallback_forbidden",
            Self::GatewayHttp(_) => "radius_gateway_http_error",
            Self::InvalidRequest(_) => "radius_invalid_request",
            Self::NotFound(_) => "radius_not_found",
            Self::LockPoisoned => "radius_lock_poisoned",
        }
    }

    pub fn status_code(&self) -> u16 {
        match self {
            Self::NotAuthorized(_) | Self::CredentialExpired(_) | Self::AccountRevoked(_) => 401,
            Self::PermissionDenied { .. }
            | Self::AllocationDenied(_)
            | Self::PublicExposureDenied(_)
            | Self::FallbackForbidden => 403,
            Self::NotFound(_) => 404,
            Self::NoSelectedMachine => 412,
            Self::QuotaExceeded(_) => 429,
            Self::InvalidRequest(_) => 400,
            Self::GatewayDisconnected(_) | Self::ProviderUnavailable(_) | Self::McpUnavailable(_) => 503,
            Self::GatewayHttp(_) => 502,
            Self::LockPoisoned => 500,
        }
    }

    pub fn to_chord_error(&self) -> ChordError {
        let code = match self {
            Self::NotAuthorized(_)
            | Self::CredentialExpired(_)
            | Self::AccountRevoked(_)
            | Self::PermissionDenied { .. }
            | Self::AllocationDenied(_)
            | Self::PublicExposureDenied(_)
            | Self::FallbackForbidden => ChordErrorCode::Forbidden,
            Self::NotFound(_) => ChordErrorCode::Gone,
            Self::NoSelectedMachine => ChordErrorCode::NotReady,
            Self::InvalidRequest(_) => ChordErrorCode::Invalid,
            Self::QuotaExceeded(_) => ChordErrorCode::TooLarge,
            Self::GatewayDisconnected(_)
            | Self::ProviderUnavailable(_)
            | Self::McpUnavailable(_)
            | Self::GatewayHttp(_)
            | Self::LockPoisoned => ChordErrorCode::Unavailable,
        };
        ChordError {
            code,
            reason: None,
            message: self.to_string(),
            details: None,
        }
    }
}

impl fmt::Display for RadiusServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAuthorized(msg) => write!(f, "radius not authorized: {msg}"),
            Self::CredentialExpired(msg) => write!(f, "radius credential expired: {msg}"),
            Self::AccountRevoked(msg) => write!(f, "radius account revoked: {msg}"),
            Self::GatewayDisconnected(msg) => write!(f, "radius gateway disconnected: {msg}"),
            Self::NoSelectedMachine => f.write_str("no Radius machine selected"),
            Self::AllocationDenied(msg) => write!(f, "radius allocation denied: {msg}"),
            Self::QuotaExceeded(msg) => write!(f, "radius quota exceeded: {msg}"),
            Self::ProviderUnavailable(msg) => write!(f, "radius model provider unavailable: {msg}"),
            Self::McpUnavailable(msg) => write!(f, "radius MCP server unavailable: {msg}"),
            Self::PermissionDenied { session_id, permission } => {
                write!(f, "session `{session_id}` lacks required permission `{permission}`")
            }
            Self::PublicExposureDenied(msg) => write!(f, "radius public exposure denied: {msg}"),
            Self::FallbackForbidden => {
                f.write_str("Radius execution failed closed; fallback to This device is forbidden")
            }
            Self::GatewayHttp(msg) => write!(f, "radius gateway http error: {msg}"),
            Self::InvalidRequest(msg) => write!(f, "invalid radius service request: {msg}"),
            Self::NotFound(msg) => write!(f, "radius service resource not found: {msg}"),
            Self::LockPoisoned => f.write_str("radius service lock poisoned"),
        }
    }
}

impl std::error::Error for RadiusServiceError {}

impl From<RadiusServiceError> for RadiusError {
    fn from(err: RadiusServiceError) -> Self {
        match err {
            RadiusServiceError::NotAuthorized(_)
            | RadiusServiceError::CredentialExpired(_)
            | RadiusServiceError::AccountRevoked(_) => RadiusError::NotSignedIn,
            other => RadiusError::InvalidState(other.to_string()),
        }
    }
}

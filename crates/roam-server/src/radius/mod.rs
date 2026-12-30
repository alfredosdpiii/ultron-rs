//! Radius account binding, relay v6 adapter, remote browser identity admission, and HTTP/local routes.

pub mod account;
pub mod relay;
pub mod routes;
pub mod services;
pub mod ws_client;

pub use account::{
    ADMISSION_PROVIDER, AdmittedRemoteIdentity, CallbackCompletion, DEFAULT_RADIUS_ATTEMPT_TTL_MS,
    DEFAULT_RADIUS_GATEWAY, ForwardOriginTemplates, LogoutReport, OPTIONAL_SERVICE_OFFERS, RADIUS_SIGN_IN_PROVIDER,
    RadiusAccountSession, RadiusAccountState, RadiusError, RadiusInstallation, RadiusInvite, RadiusState,
    RefreshFailure, RemotePrincipal, RetrySchedule, ShareMode, StartLoginResponse, normalize_address, roster_provider,
};
pub use relay::{
    HostControlV6, RADIUS_CHANNEL_SUBPROTOCOL, RADIUS_HOST_SUBPROTOCOL, RelayAddresses, RelayLoopHandle,
    encode_host_control_v6, parse_forward_origins, parse_host_control_v6, parse_relay_addresses, relay_ws_url,
    spawn_relay_loop,
};
pub use routes::{
    RADIUS_ADDRESSES_PATH, RADIUS_INSTALLATION_PATH, RADIUS_INVITE_ADMIT_PATH, RADIUS_INVITE_REVOKE_PATH,
    RADIUS_LOGIN_CALLBACK_PATH, RADIUS_LOGIN_START_PATH, RADIUS_LOGOUT_PATH, RADIUS_RELAY_CONNECT_PATH,
    RADIUS_RELAY_DISCONNECT_PATH, RADIUS_REMOTE_AUTHORIZE_PATH, RADIUS_STATUS_PATH, dispatch_radius_local_command,
    register_radius_routes,
};
pub use services::{
    ActiveStreamHandle, BillingVisibility, ExecutionTarget, GatewayMcpCallRequest, GatewayMcpCallResponse,
    GatewayMcpServerDescriptor, GatewayMcpToolDescriptor, GatewayModelCallRequest, GatewayModelCallResponse,
    GatewayModelDescriptor, GatewayServiceCatalog, MachineLease, QuotaSnapshot, RADIUS_CARRIER_ID, RADIUS_MACHINE_KIND,
    RadiusAuthGate, RadiusForwardCarrier, RadiusForwardRecord, RadiusMachine, RadiusMachineConnector,
    RadiusMachineLifecycleState, RadiusMachineRecord, RadiusServiceError, RadiusServicesManager, RadiusTerminalSession,
    RemoteAccessPolicy, RemoteFileOp, RemoteFileOpResult, ServiceSpan, SessionExecutionContext, TeardownReport,
};

use crate::identity::{IdentityStore, wall_now_ms};
use serde_json::Value;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

pub struct RadiusService {
    account: RwLock<RadiusAccountState>,
    relay: RwLock<Option<Arc<RelayLoopHandle>>>,
    identity: Option<Arc<IdentityStore>>,
    services: Arc<RadiusServicesManager>,
}

impl Default for RadiusService {
    fn default() -> Self {
        Self::new(None, RetrySchedule::default())
    }
}

impl RadiusService {
    pub fn new(identity: Option<Arc<IdentityStore>>, retry_schedule: RetrySchedule) -> Self {
        Self {
            account: RwLock::new(RadiusAccountState::new(retry_schedule)),
            relay: RwLock::new(None),
            identity,
            services: Arc::new(RadiusServicesManager::new()),
        }
    }

    fn read_account(&self) -> Result<RwLockReadGuard<'_, RadiusAccountState>, RadiusError> {
        self.account
            .read()
            .map_err(|_| RadiusError::InvalidState("radius account lock poisoned".to_owned()))
    }

    fn write_account(&self) -> Result<RwLockWriteGuard<'_, RadiusAccountState>, RadiusError> {
        self.account
            .write()
            .map_err(|_| RadiusError::InvalidState("radius account lock poisoned".to_owned()))
    }

    pub fn services(&self) -> &Arc<RadiusServicesManager> {
        &self.services
    }

    pub fn state(&self) -> RadiusState {
        self.read_account()
            .map_or(RadiusState::SignedOut, |g| g.state().clone())
    }

    pub fn relay_active(&self) -> bool {
        self.read_account().is_ok_and(|g| g.relay_active())
    }

    pub fn relay_epoch(&self) -> u64 {
        self.read_account().map_or(0, |g| g.relay_epoch())
    }

    pub fn set_present_optional_offers(&self, offers: impl IntoIterator<Item = String>) {
        if let Ok(mut guard) = self.write_account() {
            guard.set_present_optional_offers(offers);
        }
    }

    pub fn set_retry_schedule(&self, schedule: RetrySchedule) {
        if let Ok(mut guard) = self.write_account() {
            guard.set_retry_schedule(schedule);
        }
    }

    pub fn optional_offers_status(&self) -> Value {
        self.read_account().map_or(Value::Null, |g| g.optional_offers_status())
    }

    pub fn start_login(
        &self,
        gateway_url: Option<&str>,
        device_id: &str,
        now_ms: u64,
    ) -> Result<StartLoginResponse, RadiusError> {
        self.write_account()?.start_login(gateway_url, device_id, now_ms)
    }

    pub fn complete_callback(&self, input: CallbackCompletion, now_ms: u64) -> Result<RadiusState, RadiusError> {
        let state = self.write_account()?.complete_callback(input, now_ms)?;
        if let Ok(guard) = self.read_account()
            && let Some(session) = guard.session()
        {
            let _ = self.services.authorize_gateway(
                Some(session.gateway_url.clone()),
                session.access_token.clone(),
                now_ms.saturating_add(60 * 60 * 1000),
                false,
            );
        }
        Ok(state)
    }

    pub fn select_installation(&self, installation_id: &str) -> Result<RadiusState, RadiusError> {
        self.write_account()?.select_installation(installation_id)
    }

    pub fn set_allowed_addresses(&self, addresses: Vec<String>) -> Result<Vec<String>, RadiusError> {
        self.write_account()?.set_allowed_addresses(addresses)
    }

    pub fn allowed_addresses(&self) -> Vec<String> {
        self.read_account()
            .ok()
            .and_then(|g| g.session().map(RadiusAccountSession::effective_allowed_addresses))
            .unwrap_or_default()
    }

    pub fn update_relay_metadata(
        &self,
        origin: Option<String>,
        join_url: Option<String>,
        forward_origins: ForwardOriginTemplates,
    ) {
        if let Ok(mut guard) = self.write_account() {
            guard.update_relay_metadata(origin, join_url, forward_origins);
        }
    }

    pub fn authorize_remote_request(
        &self,
        installation_id: &str,
        address: &str,
        principal: &RemotePrincipal,
    ) -> Result<AdmittedRemoteIdentity, RadiusError> {
        self.read_account()?
            .authorize_remote_request(installation_id, address, principal)
    }

    pub fn register_invite(
        &self,
        invite_id: String,
        token: String,
        installation_id: String,
        share_mode: ShareMode,
        expires_at_ms: u64,
    ) -> Result<RadiusInvite, RadiusError> {
        self.write_account()?
            .register_invite(invite_id, token, installation_id, share_mode, expires_at_ms)
    }

    pub fn admit_invite(
        &self,
        token: &str,
        installation_id: &str,
        principal: &RemotePrincipal,
        now_ms: u64,
    ) -> Result<AdmittedRemoteIdentity, RadiusError> {
        self.write_account()?
            .admit_invite(token, installation_id, principal, now_ms)
    }

    pub fn revoke_invite(&self, token: &str) -> bool {
        self.write_account().is_ok_and(|mut g| g.revoke_invite(token))
    }

    pub fn apply_token_refresh(
        &self,
        result: Result<(String, Option<String>), RefreshFailure>,
    ) -> Result<RadiusState, RadiusError> {
        let out = self.write_account()?.apply_token_refresh(result);
        if matches!(out, Err(RadiusError::RefreshFailed(_))) {
            self.stop_relay_task();
            let _ = self.services.on_credential_expired(wall_now_ms());
        }
        out
    }

    pub fn mark_relay_disconnected(&self) -> RadiusState {
        let _ = self.services.on_gateway_disconnected(wall_now_ms());
        self.write_account()
            .map_or(RadiusState::SignedOut, |mut g| g.mark_relay_disconnected())
    }

    pub fn mark_relay_reconnected_epoch(&self) -> u64 {
        if let Ok(mut guard) = self.write_account() {
            let _ = guard.mark_relay_reconnected();
            guard.relay_epoch()
        } else {
            0
        }
    }

    pub fn current_relay_target(&self) -> Option<(String, String, String)> {
        let guard = self.read_account().ok()?;
        let session = guard.session()?;
        let ws_url = relay_ws_url(&session.gateway_url, &session.selected_installation_id).ok()?;
        Some((
            ws_url,
            session.access_token.clone(),
            session.selected_installation_id.clone(),
        ))
    }

    pub fn connect_relay(self: &Arc<Self>) -> Result<Arc<RelayLoopHandle>, RadiusError> {
        let retry = {
            let guard = self.read_account()?;
            if guard.session().is_none() {
                return Err(RadiusError::NotSignedIn);
            }
            guard.retry_schedule()
        };
        self.stop_relay_task();
        let handle = spawn_relay_loop(Arc::clone(self), retry);
        if let Ok(mut slot) = self.relay.write() {
            *slot = Some(Arc::clone(&handle));
        }
        Ok(handle)
    }

    pub fn disconnect_relay(&self) -> RadiusState {
        self.stop_relay_task();
        self.mark_relay_disconnected()
    }

    pub fn active_relay_handle(&self) -> Option<Arc<RelayLoopHandle>> {
        self.relay.read().ok().and_then(|g| g.clone())
    }

    fn stop_relay_task(&self) {
        if let Ok(mut slot) = self.relay.write()
            && let Some(handle) = slot.take()
        {
            handle.stop();
        }
    }

    pub fn logout(&self) -> LogoutReport {
        self.stop_relay_task();
        let _ = self.services.on_account_revoked(wall_now_ms());
        self.write_account().map_or(
            LogoutReport {
                ok: true,
                relay_disabled: true,
                local_sessions_revoked: false,
                previous_account_id: None,
            },
            |mut g| g.logout(),
        )
    }

    pub fn status_payload(&self) -> Value {
        let local_active = self
            .identity
            .as_ref()
            .and_then(|store| store.active_sign_in_count().ok())
            .unwrap_or(0);
        self.read_account()
            .map_or(Value::Null, |g| g.status_payload(local_active))
    }
}

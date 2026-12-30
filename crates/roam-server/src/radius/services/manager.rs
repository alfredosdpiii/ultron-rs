//! Central `RadiusServicesManager` orchestrating machine leases, gateway model & MCP calls,
//! terminal reconnects, port forwards, billing/quota enforcement, and fail-closed teardown.

use super::forward_terminal::{
    RadiusForwardCarrier, RadiusForwardPool, RadiusForwardRecord, RadiusTerminalPool, RadiusTerminalSession,
};
use super::gateway::gateway_http_json;
use super::machine::{RadiusMachine, RadiusMachineConnector, RadiusMachinePool, RemoteFileOp, RemoteFileOpResult};
use super::provider_mcp::{
    GatewayMcpCallRequest, GatewayMcpCallResponse, GatewayModelCallRequest, GatewayModelCallResponse, RadiusMcpCatalog,
    RadiusProviderCatalog,
};
use super::types::{
    ActiveStreamHandle, BillingVisibility, ExecutionTarget, GatewayMcpServerDescriptor, GatewayModelDescriptor,
    GatewayServiceCatalog, QuotaSnapshot, RadiusAuthGate, RadiusMachineRecord, RadiusServiceError, RemoteAccessPolicy,
    ServiceSpan, SessionExecutionContext, TeardownReport,
};
use crate::forward::types::ForwardVisibility;
use crate::mcp::types::{McpOrigin, McpTransportConfig};
use roam_core::id::MachineId;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Instant;

const MAX_RECORDED_SPANS: usize = 2_048;

struct ServicesCoreState {
    auth_gate: RadiusAuthGate,
    gateway_connected: bool,
    gateway_origin: Option<String>,
    access_token: Option<String>,
    credential_expires_at_ms: u64,
    auth_epoch: u64,
    quota: QuotaSnapshot,
    billing: BillingVisibility,
    providers: RadiusProviderCatalog,
    mcp: RadiusMcpCatalog,
    active_streams: BTreeMap<String, ActiveStreamHandle>,
    spans: Vec<ServiceSpan>,
    stream_seq: u64,
    span_seq: u64,
    fallback_attempts_blocked: u64,
}

impl Default for ServicesCoreState {
    fn default() -> Self {
        let quota = QuotaSnapshot::default();
        let mut billing = BillingVisibility::default();
        billing.sync_from_quota(&quota);
        Self {
            auth_gate: RadiusAuthGate::SignedOut,
            gateway_connected: false,
            gateway_origin: None,
            access_token: None,
            credential_expires_at_ms: 0,
            auth_epoch: 0,
            quota,
            billing,
            providers: RadiusProviderCatalog::default(),
            mcp: RadiusMcpCatalog::default(),
            active_streams: BTreeMap::new(),
            spans: Vec::new(),
            stream_seq: 0,
            span_seq: 0,
            fallback_attempts_blocked: 0,
        }
    }
}

pub struct RadiusServicesManager {
    core: RwLock<ServicesCoreState>,
    policy: Arc<RwLock<RemoteAccessPolicy>>,
    machines: Arc<RwLock<RadiusMachinePool>>,
    terminals: RwLock<RadiusTerminalPool>,
    forwards: Arc<RwLock<RadiusForwardPool>>,
    online_flag: Arc<RwLock<bool>>,
    access_flag: Arc<RwLock<bool>>,
}

impl Default for RadiusServicesManager {
    fn default() -> Self {
        Self::new()
    }
}

impl RadiusServicesManager {
    pub fn new() -> Self {
        Self {
            core: RwLock::new(ServicesCoreState::default()),
            policy: Arc::new(RwLock::new(RemoteAccessPolicy::default())),
            machines: Arc::new(RwLock::new(RadiusMachinePool::default())),
            terminals: RwLock::new(RadiusTerminalPool::default()),
            forwards: Arc::new(RwLock::new(RadiusForwardPool::default())),
            online_flag: Arc::new(RwLock::new(false)),
            access_flag: Arc::new(RwLock::new(false)),
        }
    }

    fn sync_flags(&self, auth_gate: RadiusAuthGate, gateway_connected: bool) {
        let ok = auth_gate == RadiusAuthGate::Active && gateway_connected;
        if let Ok(mut g) = self.online_flag.write() {
            *g = ok;
        }
        if let Ok(mut g) = self.access_flag.write() {
            *g = ok;
        }
    }

    pub fn authorize_gateway(
        &self,
        gateway_origin: Option<String>,
        access_token: impl Into<String>,
        credential_expires_at_ms: u64,
        no_charge_mode: bool,
    ) -> Result<u64, RadiusServiceError> {
        let mut core = self.core.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        core.auth_gate = RadiusAuthGate::Active;
        core.gateway_connected = true;
        core.gateway_origin = gateway_origin;
        core.access_token = Some(access_token.into());
        core.credential_expires_at_ms = credential_expires_at_ms;
        core.auth_epoch = core.auth_epoch.saturating_add(1);
        core.billing.no_charge_mode = no_charge_mode;
        let epoch = core.auth_epoch;
        drop(core);
        self.sync_flags(RadiusAuthGate::Active, true);
        Ok(epoch)
    }

    pub fn set_policy(&self, policy: RemoteAccessPolicy) -> Result<(), RadiusServiceError> {
        let max_leases = policy.max_active_leases;
        {
            let mut p = self.policy.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
            *p = policy;
        }
        let mut core = self.core.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        core.quota.max_leases = max_leases;
        Ok(())
    }

    pub fn policy(&self) -> Result<RemoteAccessPolicy, RadiusServiceError> {
        self.policy
            .read()
            .map(|g| g.clone())
            .map_err(|_| RadiusServiceError::LockPoisoned)
    }

    pub fn set_quota_limits(
        &self,
        requests_limit: u64,
        tokens_limit: u64,
        cost_cap_micros: u64,
    ) -> Result<QuotaSnapshot, RadiusServiceError> {
        let mut core = self.core.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        core.quota.requests_limit = requests_limit;
        core.quota.tokens_limit = tokens_limit;
        core.quota.cost_cap_micros = cost_cap_micros;
        let snapshot = core.quota.clone();
        core.billing.sync_from_quota(&snapshot);
        Ok(snapshot)
    }

    pub fn set_model_available(&self, model_id: &str, available: bool) -> Result<bool, RadiusServiceError> {
        let mut core = self.core.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        Ok(core.providers.set_model_available(model_id, available))
    }

    pub fn upsert_model(&self, model: GatewayModelDescriptor) -> Result<(), RadiusServiceError> {
        let mut core = self.core.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        core.providers.upsert_model(model);
        Ok(())
    }

    pub fn set_mcp_server_available(&self, server_id: &str, available: bool) -> Result<bool, RadiusServiceError> {
        let mut core = self.core.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        Ok(core.mcp.set_server_available(server_id, available))
    }

    pub fn upsert_mcp_server(&self, server: GatewayMcpServerDescriptor) -> Result<(), RadiusServiceError> {
        let mut core = self.core.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        core.mcp.upsert_server(server);
        Ok(())
    }

    pub fn build_mcp_port_binding(
        &self,
        machine_id: &str,
        server_id: &str,
        now_ms: u64,
    ) -> Result<(McpOrigin, McpTransportConfig), RadiusServiceError> {
        let core = self.core.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
        self.check_core_online(&core, now_ms)?;
        let origin = core
            .gateway_origin
            .as_deref()
            .unwrap_or("https://radius.earendil.works");
        let token = core
            .access_token
            .as_deref()
            .ok_or_else(|| RadiusServiceError::NotAuthorized("missing radius access token".to_owned()))?;
        core.mcp.build_mcp_port_binding(origin, machine_id, server_id, token)
    }

    pub fn machine_adapter(&self, machine_id: &str) -> Result<RadiusMachine, RadiusServiceError> {
        let id = MachineId::try_from(machine_id)
            .map_err(|e| RadiusServiceError::InvalidRequest(format!("invalid machine id `{machine_id}`: {e}")))?;
        let home = {
            let guard = self.machines.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
            guard.get_machine(machine_id).map_or_else(
                || PathBuf::from(format!("/radius/machines/{machine_id}")),
                |r| PathBuf::from(&r.home_dir),
            )
        };
        Ok(RadiusMachine::new(
            id,
            home,
            Arc::clone(&self.online_flag),
            Arc::clone(&self.access_flag),
        ))
    }

    pub fn machine_connector(&self) -> Result<RadiusMachineConnector, RadiusServiceError> {
        RadiusMachineConnector::new(Arc::clone(&self.machines), Arc::clone(&self.online_flag))
    }

    pub fn forward_carrier(&self) -> Result<RadiusForwardCarrier, RadiusServiceError> {
        RadiusForwardCarrier::new(
            Arc::clone(&self.forwards),
            Arc::clone(&self.policy),
            Arc::clone(&self.online_flag),
        )
    }

    fn check_core_online(&self, core: &ServicesCoreState, now_ms: u64) -> Result<(), RadiusServiceError> {
        match core.auth_gate {
            RadiusAuthGate::SignedOut => {
                return Err(RadiusServiceError::NotAuthorized(
                    "radius account is signed out".to_owned(),
                ));
            }
            RadiusAuthGate::Expired => {
                return Err(RadiusServiceError::CredentialExpired(
                    "radius credential expired".to_owned(),
                ));
            }
            RadiusAuthGate::Revoked => {
                return Err(RadiusServiceError::AccountRevoked("radius account revoked".to_owned()));
            }
            RadiusAuthGate::Active => {}
        }
        if core.credential_expires_at_ms > 0 && now_ms >= core.credential_expires_at_ms {
            return Err(RadiusServiceError::CredentialExpired(
                "radius credential ttl elapsed".to_owned(),
            ));
        }
        if !core.gateway_connected {
            return Err(RadiusServiceError::GatewayDisconnected(
                "radius gateway is disconnected".to_owned(),
            ));
        }
        Ok(())
    }

    fn validate_context(
        &self,
        ctx: &SessionExecutionContext,
        required_permission: &str,
        now_ms: u64,
    ) -> Result<(Option<String>, Option<String>, u64), RadiusServiceError> {
        if ctx.session_id.trim().is_empty() {
            return Err(RadiusServiceError::InvalidRequest(
                "session_id must not be empty".to_owned(),
            ));
        }
        if !ctx.has_permission(required_permission) {
            return Err(RadiusServiceError::PermissionDenied {
                session_id: ctx.session_id.clone(),
                permission: required_permission.to_owned(),
            });
        }
        if matches!(ctx.target, ExecutionTarget::ThisDevice) {
            return Err(RadiusServiceError::FallbackForbidden);
        }

        let expiry_triggered = {
            let core = self.core.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
            core.auth_gate == RadiusAuthGate::Active
                && core.credential_expires_at_ms > 0
                && now_ms >= core.credential_expires_at_ms
        };
        if expiry_triggered {
            let _ = self.on_credential_expired(now_ms);
        }

        let mut core = self.core.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        if let Err(err) = self.check_core_online(&core, now_ms) {
            // Fail closed: record blocked fallback attempt and never route to This device.
            core.fallback_attempts_blocked = core.fallback_attempts_blocked.saturating_add(1);
            return Err(err);
        }
        Ok((core.gateway_origin.clone(), core.access_token.clone(), core.auth_epoch))
    }

    fn start_stream(
        &self,
        service: &str,
        ctx: &SessionExecutionContext,
        machine_id: Option<String>,
        auth_epoch: u64,
        now_ms: u64,
    ) -> Result<String, RadiusServiceError> {
        let mut core = self.core.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        core.stream_seq = core.stream_seq.saturating_add(1);
        let stream_id = format!("rstream-{}-{}", service, core.stream_seq);
        core.active_streams.insert(
            stream_id.clone(),
            ActiveStreamHandle {
                stream_id: stream_id.clone(),
                service: service.to_owned(),
                session_id: ctx.session_id.clone(),
                machine_id,
                auth_epoch,
                started_at_ms: now_ms,
                closed: false,
            },
        );
        Ok(stream_id)
    }

    fn finish_stream(&self, stream_id: &str) {
        if let Ok(mut core) = self.core.write()
            && let Some(handle) = core.active_streams.get_mut(stream_id)
        {
            handle.closed = true;
        }
    }

    pub fn open_tracked_stream(
        &self,
        service: &str,
        ctx: &SessionExecutionContext,
        machine_id: Option<String>,
        now_ms: u64,
    ) -> Result<ActiveStreamHandle, RadiusServiceError> {
        let (_, _, epoch) = self.validate_context(ctx, "radius.stream", now_ms)?;
        let id = self.start_stream(service, ctx, machine_id, epoch, now_ms)?;
        let core = self.core.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
        core.active_streams
            .get(&id)
            .cloned()
            .ok_or(RadiusServiceError::LockPoisoned)
    }

    pub fn is_stream_active(&self, stream_id: &str) -> bool {
        self.core
            .read()
            .ok()
            .and_then(|c| c.active_streams.get(stream_id).map(|s| !s.closed))
            .unwrap_or(false)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "explicit service parameters keep call sites clear"
    )]
    fn record_span(
        &self,
        service: &str,
        operation: &str,
        session_id: &str,
        machine_id: Option<String>,
        gateway_rtt_ms: u64,
        total_ms: u64,
        overhead_ms: u64,
        ok: bool,
    ) {
        if let Ok(mut core) = self.core.write() {
            core.span_seq = core.span_seq.saturating_add(1);
            let span_id = format!("rspan-{}", core.span_seq);
            if core.spans.len() >= MAX_RECORDED_SPANS {
                core.spans.remove(0);
            }
            core.spans.push(ServiceSpan {
                span_id,
                service: service.to_owned(),
                operation: operation.to_owned(),
                session_id: session_id.to_owned(),
                machine_id,
                gateway_rtt_ms,
                total_ms,
                overhead_ms,
                ok,
            });
        }
    }

    fn next_span_id(&self) -> String {
        if let Ok(mut core) = self.core.write() {
            core.span_seq = core.span_seq.saturating_add(1);
            format!("rspan-{}", core.span_seq)
        } else {
            "rspan-0".to_owned()
        }
    }

    pub fn recorded_spans(&self) -> Vec<ServiceSpan> {
        self.core.read().map_or_else(|_| Vec::new(), |c| c.spans.clone())
    }

    pub fn active_stream_count(&self) -> usize {
        self.core
            .read()
            .map_or(0, |c| c.active_streams.values().filter(|s| !s.closed).count())
    }

    pub fn active_lease_count(&self) -> usize {
        self.machines.read().map_or(0, |m| m.active_lease_count())
    }

    pub fn active_terminal_count(&self) -> usize {
        self.terminals.read().map_or(0, |t| t.active_count())
    }

    pub fn active_forward_count(&self) -> usize {
        self.forwards.read().map_or(0, |f| f.active_count())
    }

    pub fn fallback_attempts_blocked(&self) -> u64 {
        self.core.read().map_or(0, |c| c.fallback_attempts_blocked)
    }

    pub fn catalog(&self, now_ms: u64) -> Result<GatewayServiceCatalog, RadiusServiceError> {
        let expired = {
            let core = self.core.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
            core.auth_gate == RadiusAuthGate::Active
                && core.credential_expires_at_ms > 0
                && now_ms >= core.credential_expires_at_ms
        };
        if expired {
            let _ = self.on_credential_expired(now_ms);
        }

        let core = self.core.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
        let machines_guard = self.machines.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
        let terminals_guard = self.terminals.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
        let forwards_guard = self.forwards.read().map_err(|_| RadiusServiceError::LockPoisoned)?;

        let available = core.auth_gate == RadiusAuthGate::Active && core.gateway_connected;
        let mut quota = core.quota.clone();
        quota.active_leases = machines_guard.active_lease_count();
        let mut billing = core.billing.clone();
        billing.sync_from_quota(&quota);

        Ok(GatewayServiceCatalog {
            available,
            auth_gate: core.auth_gate,
            gateway_connected: core.gateway_connected,
            selected_machine_id: machines_guard.selected_machine_id().map(str::to_owned),
            models: core.providers.list(available),
            mcp_servers: core.mcp.list(available),
            machines: machines_guard.list_machines(),
            active_streams: core.active_streams.values().filter(|s| !s.closed).count(),
            active_terminals: terminals_guard.active_count(),
            active_forwards: forwards_guard.active_count(),
            quota,
            billing,
        })
    }

    pub fn billing_visibility(&self, now_ms: u64) -> Result<(QuotaSnapshot, BillingVisibility), RadiusServiceError> {
        let cat = self.catalog(now_ms)?;
        Ok((cat.quota, cat.billing))
    }

    pub fn select_machine(
        &self,
        ctx: &SessionExecutionContext,
        machine_id: &str,
        now_ms: u64,
    ) -> Result<RadiusMachineRecord, RadiusServiceError> {
        let _ = self.validate_context(ctx, "machines.select", now_ms)?;
        let mut pool = self.machines.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        pool.select_machine(machine_id)
    }

    pub fn allocate_machine(
        &self,
        ctx: &SessionExecutionContext,
        machine_id: &str,
        name: Option<&str>,
        now_ms: u64,
    ) -> Result<RadiusMachineRecord, RadiusServiceError> {
        let _ = self.validate_context(ctx, "machines.allocate", now_ms)?;
        let policy = self.policy()?;
        let mut pool = self.machines.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        let rec = pool.allocate(machine_id, name, ctx, &policy, now_ms)?;
        let lease_count = pool.active_lease_count();
        drop(pool);
        if let Ok(mut core) = self.core.write() {
            core.quota.active_leases = lease_count;
        }
        Ok(rec)
    }

    pub fn attach_machine(
        &self,
        ctx: &SessionExecutionContext,
        machine_id: &str,
        now_ms: u64,
    ) -> Result<RadiusMachineRecord, RadiusServiceError> {
        let _ = self.validate_context(ctx, "machines.attach", now_ms)?;
        let mut pool = self.machines.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        pool.attach(machine_id, now_ms)
    }

    pub fn suspend_machine(
        &self,
        ctx: &SessionExecutionContext,
        machine_id: &str,
        now_ms: u64,
    ) -> Result<RadiusMachineRecord, RadiusServiceError> {
        let _ = self.validate_context(ctx, "machines.suspend", now_ms)?;
        let mut pool = self.machines.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        pool.suspend(machine_id, now_ms)
    }

    pub fn delete_machine(
        &self,
        ctx: &SessionExecutionContext,
        machine_id: &str,
        now_ms: u64,
    ) -> Result<RadiusMachineRecord, RadiusServiceError> {
        let _ = self.validate_context(ctx, "machines.delete", now_ms)?;
        let rec = {
            let mut pool = self.machines.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
            pool.delete(machine_id, now_ms)?
        };
        if let Ok(mut terms) = self.terminals.write() {
            terms.close_for_machine(machine_id, now_ms);
        }
        if let Ok(mut fwds) = self.forwards.write() {
            fwds.withdraw_for_machine(machine_id);
        }
        let lease_count = self.active_lease_count();
        if let Ok(mut core) = self.core.write() {
            core.quota.active_leases = lease_count;
        }
        Ok(rec)
    }

    pub fn reap_orphan_leases(&self, now_ms: u64) -> Result<usize, RadiusServiceError> {
        let reaped = {
            let mut pool = self.machines.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
            pool.reap_orphan_leases(now_ms)
        };
        let lease_count = self.active_lease_count();
        if let Ok(mut core) = self.core.write() {
            core.quota.active_leases = lease_count;
        }
        Ok(reaped)
    }

    pub async fn call_model(
        &self,
        ctx: &SessionExecutionContext,
        req: &GatewayModelCallRequest,
        now_ms: u64,
    ) -> Result<GatewayModelCallResponse, RadiusServiceError> {
        let started = Instant::now();
        let (gateway_origin, token, auth_epoch) = self.validate_context(ctx, "models.call", now_ms)?;
        let policy = self.policy()?;
        if !policy.allow_models {
            return Err(RadiusServiceError::PermissionDenied {
                session_id: ctx.session_id.clone(),
                permission: "radius.policy.allow_models".to_owned(),
            });
        }
        let estimated_tokens = req.max_tokens.max(16);
        let (provider_kind, cost_micros, no_charge) = {
            let core = self.core.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
            let model = core.providers.resolve_model(&req.model_id)?;
            let charge = if core.billing.no_charge_mode {
                0
            } else {
                model.cost_per_call_micros
            };
            if !core.quota.has_request_headroom(estimated_tokens, charge) {
                return Err(RadiusServiceError::QuotaExceeded(format!(
                    "quota exceeded (requests {}/{}, cost {}/{})",
                    core.quota.requests_used,
                    core.quota.requests_limit,
                    core.quota.cost_micros_used,
                    core.quota.cost_cap_micros
                )));
            }
            (model.provider_kind.clone(), charge, core.billing.no_charge_mode)
        };

        let stream_id = self.start_stream("model", ctx, None, auth_epoch, now_ms)?;
        let span_id = self.next_span_id();
        let result = if let (Some(origin), Some(bearer)) = (gateway_origin.as_deref(), token.as_deref())
            && origin.starts_with("http://")
        {
            let body = json!({
                "modelId": req.model_id,
                "prompt": req.prompt,
                "maxTokens": estimated_tokens,
                "sessionId": ctx.session_id,
            });
            match gateway_http_json(
                origin,
                "POST",
                "/v1/models/call",
                bearer,
                &ctx.session_id,
                &span_id,
                Some(&body),
            )
            .await
            {
                Ok(resp) => {
                    let output_text = resp
                        .body
                        .get("outputText")
                        .and_then(Value::as_str)
                        .unwrap_or("ok")
                        .to_owned();
                    let tokens = resp
                        .body
                        .get("tokensUsed")
                        .and_then(Value::as_u64)
                        .unwrap_or(estimated_tokens);
                    let charge = if no_charge {
                        0
                    } else {
                        resp.body
                            .get("costMicros")
                            .and_then(Value::as_u64)
                            .unwrap_or(cost_micros)
                    };
                    Ok((
                        output_text,
                        tokens,
                        charge,
                        resp.gateway_rtt_ms,
                        resp.total_ms,
                        resp.overhead_ms,
                    ))
                }
                Err(err) => Err(err),
            }
        } else {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            Ok((
                format!("radius-model:{}:{}", req.model_id, req.prompt),
                estimated_tokens,
                cost_micros,
                0,
                elapsed_ms,
                elapsed_ms,
            ))
        };

        self.finish_stream(&stream_id);
        match result {
            Ok((output_text, tokens_used, actual_cost, rtt_ms, total_ms, overhead_ms)) => {
                if let Ok(mut core) = self.core.write() {
                    // Reject completion if credential was revoked/expired mid-stream.
                    if core.auth_gate != RadiusAuthGate::Active
                        || !core.gateway_connected
                        || core.auth_epoch != auth_epoch
                    {
                        return Err(RadiusServiceError::AccountRevoked(
                            "account revoked or disconnected mid-stream".to_owned(),
                        ));
                    }
                    core.quota.requests_used = core.quota.requests_used.saturating_add(1);
                    core.quota.tokens_used = core.quota.tokens_used.saturating_add(tokens_used);
                    core.quota.cost_micros_used = core.quota.cost_micros_used.saturating_add(actual_cost);
                    let snap = core.quota.clone();
                    core.billing.sync_from_quota(&snap);
                    if !core.billing.no_charge_mode {
                        core.billing.billable_events = core.billing.billable_events.saturating_add(1);
                    }
                }
                self.record_span(
                    "model",
                    "call",
                    &ctx.session_id,
                    None,
                    rtt_ms,
                    total_ms,
                    overhead_ms,
                    true,
                );
                Ok(GatewayModelCallResponse {
                    model_id: req.model_id.clone(),
                    provider_kind,
                    session_id: ctx.session_id.clone(),
                    output_text,
                    tokens_used,
                    cost_micros: actual_cost,
                    gateway_rtt_ms: rtt_ms,
                    overhead_ms,
                })
            }
            Err(err) => {
                let total_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                self.record_span("model", "call", &ctx.session_id, None, 0, total_ms, total_ms, false);
                Err(err)
            }
        }
    }

    pub async fn call_mcp_tool(
        &self,
        ctx: &SessionExecutionContext,
        req: &GatewayMcpCallRequest,
        now_ms: u64,
    ) -> Result<GatewayMcpCallResponse, RadiusServiceError> {
        let started = Instant::now();
        let (gateway_origin, token, auth_epoch) = self.validate_context(ctx, "mcp.call", now_ms)?;
        let policy = self.policy()?;
        if !policy.allow_mcp {
            return Err(RadiusServiceError::PermissionDenied {
                session_id: ctx.session_id.clone(),
                permission: "radius.policy.allow_mcp".to_owned(),
            });
        }
        {
            let core = self.core.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
            let _ = core.mcp.resolve_tool(&req.server_id, &req.tool_name)?;
            if !core.quota.has_request_headroom(0, 0) {
                return Err(RadiusServiceError::QuotaExceeded(
                    "request quota exceeded for MCP call".to_owned(),
                ));
            }
        }

        let stream_id = self.start_stream("mcp", ctx, None, auth_epoch, now_ms)?;
        let span_id = self.next_span_id();
        let result = if let (Some(origin), Some(bearer)) = (gateway_origin.as_deref(), token.as_deref())
            && origin.starts_with("http://")
        {
            let body = json!({
                "serverId": req.server_id,
                "toolName": req.tool_name,
                "arguments": req.arguments,
                "sessionId": ctx.session_id,
            });
            match gateway_http_json(
                origin,
                "POST",
                "/v1/mcp/call",
                bearer,
                &ctx.session_id,
                &span_id,
                Some(&body),
            )
            .await
            {
                Ok(resp) => Ok((
                    resp.body.get("result").cloned().unwrap_or(resp.body),
                    resp.gateway_rtt_ms,
                    resp.total_ms,
                    resp.overhead_ms,
                )),
                Err(err) => Err(err),
            }
        } else {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            Ok((
                json!({
                    "serverId": req.server_id,
                    "toolName": req.tool_name,
                    "echo": req.arguments,
                }),
                0,
                elapsed_ms,
                elapsed_ms,
            ))
        };

        self.finish_stream(&stream_id);
        match result {
            Ok((val, rtt_ms, total_ms, overhead_ms)) => {
                if let Ok(mut core) = self.core.write() {
                    if core.auth_gate != RadiusAuthGate::Active
                        || !core.gateway_connected
                        || core.auth_epoch != auth_epoch
                    {
                        return Err(RadiusServiceError::AccountRevoked(
                            "account revoked or disconnected mid-stream".to_owned(),
                        ));
                    }
                    core.quota.requests_used = core.quota.requests_used.saturating_add(1);
                    let snap = core.quota.clone();
                    core.billing.sync_from_quota(&snap);
                }
                self.record_span(
                    "mcp",
                    "call",
                    &ctx.session_id,
                    None,
                    rtt_ms,
                    total_ms,
                    overhead_ms,
                    true,
                );
                Ok(GatewayMcpCallResponse {
                    server_id: req.server_id.clone(),
                    tool_name: req.tool_name.clone(),
                    session_id: ctx.session_id.clone(),
                    result: val,
                    gateway_rtt_ms: rtt_ms,
                    overhead_ms,
                })
            }
            Err(err) => {
                let total_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                self.record_span("mcp", "call", &ctx.session_id, None, 0, total_ms, total_ms, false);
                Err(err)
            }
        }
    }

    pub async fn remote_file_op(
        &self,
        ctx: &SessionExecutionContext,
        machine_id: Option<&str>,
        op: &RemoteFileOp,
        now_ms: u64,
    ) -> Result<RemoteFileOpResult, RadiusServiceError> {
        let started = Instant::now();
        let (gateway_origin, token, auth_epoch) = self.validate_context(ctx, "files.op", now_ms)?;
        let target_machine_id = match &ctx.target {
            ExecutionTarget::Radius { machine_id: ctx_mid } => machine_id.or(ctx_mid.as_deref()),
            ExecutionTarget::ThisDevice => return Err(RadiusServiceError::FallbackForbidden),
        };
        let resolved_id = {
            let pool = self.machines.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
            pool.resolve_selected_machine(target_machine_id, now_ms)?
                .machine_id
                .clone()
        };

        let stream_id = self.start_stream("files", ctx, Some(resolved_id.clone()), auth_epoch, now_ms)?;
        let span_id = self.next_span_id();
        let (rtt_ms, total_ms, overhead_ms) = if let (Some(origin), Some(bearer)) =
            (gateway_origin.as_deref(), token.as_deref())
            && origin.starts_with("http://")
        {
            let body = json!({
                "machineId": resolved_id,
                "sessionId": ctx.session_id,
                "op": op,
            });
            match gateway_http_json(
                origin,
                "POST",
                "/v1/files/op",
                bearer,
                &ctx.session_id,
                &span_id,
                Some(&body),
            )
            .await
            {
                Ok(resp) => (resp.gateway_rtt_ms, resp.total_ms, resp.overhead_ms),
                Err(err) => {
                    self.finish_stream(&stream_id);
                    return Err(err);
                }
            }
        } else {
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            (0, elapsed, elapsed)
        };

        let res = {
            let mut pool = self.machines.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
            pool.apply_file_op(&resolved_id, &ctx.session_id, op, now_ms)
        };
        self.finish_stream(&stream_id);
        match res {
            Ok(out) => {
                self.record_span(
                    "files",
                    "op",
                    &ctx.session_id,
                    Some(resolved_id),
                    rtt_ms,
                    total_ms,
                    overhead_ms,
                    true,
                );
                Ok(out)
            }
            Err(err) => {
                self.record_span(
                    "files",
                    "op",
                    &ctx.session_id,
                    Some(resolved_id),
                    rtt_ms,
                    total_ms,
                    overhead_ms,
                    false,
                );
                Err(err)
            }
        }
    }

    pub async fn reconnect_terminal(
        &self,
        ctx: &SessionExecutionContext,
        terminal_id: Option<&str>,
        machine_id: Option<&str>,
        command: Option<&str>,
        cwd: Option<&str>,
        now_ms: u64,
    ) -> Result<RadiusTerminalSession, RadiusServiceError> {
        let started = Instant::now();
        let (gateway_origin, token, auth_epoch) = self.validate_context(ctx, "terminals.attach", now_ms)?;
        let policy = self.policy()?;
        if !policy.allow_terminals {
            return Err(RadiusServiceError::PermissionDenied {
                session_id: ctx.session_id.clone(),
                permission: "radius.policy.allow_terminals".to_owned(),
            });
        }
        let target_machine_id = match &ctx.target {
            ExecutionTarget::Radius { machine_id: ctx_mid } => machine_id.or(ctx_mid.as_deref()),
            ExecutionTarget::ThisDevice => return Err(RadiusServiceError::FallbackForbidden),
        };
        let resolved_id = {
            let pool = self.machines.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
            pool.resolve_selected_machine(target_machine_id, now_ms)?
                .machine_id
                .clone()
        };

        let span_id = self.next_span_id();
        let (rtt_ms, total_ms, overhead_ms) = if let (Some(origin), Some(bearer)) =
            (gateway_origin.as_deref(), token.as_deref())
            && origin.starts_with("http://")
        {
            let body = json!({
                "machineId": resolved_id,
                "terminalId": terminal_id,
                "sessionId": ctx.session_id,
            });
            let resp = gateway_http_json(
                origin,
                "POST",
                "/v1/terminals/reconnect",
                bearer,
                &ctx.session_id,
                &span_id,
                Some(&body),
            )
            .await?;
            (resp.gateway_rtt_ms, resp.total_ms, resp.overhead_ms)
        } else {
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            (0, elapsed, elapsed)
        };

        let session = {
            let mut terms = self.terminals.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
            terms.open_or_reconnect(terminal_id, &resolved_id, command, cwd, ctx, auth_epoch, now_ms)
        };
        self.record_span(
            "terminal",
            "reconnect",
            &ctx.session_id,
            Some(resolved_id),
            rtt_ms,
            total_ms,
            overhead_ms,
            true,
        );
        Ok(session)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "explicit service parameters keep call sites clear"
    )]
    pub async fn open_forward(
        &self,
        ctx: &SessionExecutionContext,
        machine_id: Option<&str>,
        target_host: &str,
        target_port: u16,
        visibility: ForwardVisibility,
        public_exposure_confirmed: bool,
        name: Option<String>,
        now_ms: u64,
    ) -> Result<RadiusForwardRecord, RadiusServiceError> {
        let started = Instant::now();
        let (gateway_origin, token, auth_epoch) = self.validate_context(ctx, "forwards.open", now_ms)?;
        let policy = self.policy()?;
        let target_machine_id = match &ctx.target {
            ExecutionTarget::Radius { machine_id: ctx_mid } => machine_id.or(ctx_mid.as_deref()),
            ExecutionTarget::ThisDevice => return Err(RadiusServiceError::FallbackForbidden),
        };
        let resolved_id = {
            let pool = self.machines.read().map_err(|_| RadiusServiceError::LockPoisoned)?;
            pool.resolve_selected_machine(target_machine_id, now_ms)?
                .machine_id
                .clone()
        };

        let rec = {
            let mut fwds = self.forwards.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
            fwds.open_forward(
                &resolved_id,
                target_host,
                target_port,
                visibility,
                public_exposure_confirmed,
                name,
                ctx,
                &policy,
                auth_epoch,
            )?
        };

        let span_id = self.next_span_id();
        let (rtt_ms, total_ms, overhead_ms) = if let (Some(origin), Some(bearer)) =
            (gateway_origin.as_deref(), token.as_deref())
            && origin.starts_with("http://")
        {
            let body = json!({
                "forwardId": rec.forward_id,
                "machineId": resolved_id,
                "targetHost": rec.target_host,
                "targetPort": rec.target_port,
                "visibility": rec.visibility,
                "sessionId": ctx.session_id,
            });
            match gateway_http_json(
                origin,
                "POST",
                "/v1/forwards/open",
                bearer,
                &ctx.session_id,
                &span_id,
                Some(&body),
            )
            .await
            {
                Ok(resp) => (resp.gateway_rtt_ms, resp.total_ms, resp.overhead_ms),
                Err(err) => {
                    if let Ok(mut fwds) = self.forwards.write() {
                        let _ = fwds.withdraw(&rec.forward_id);
                    }
                    return Err(err);
                }
            }
        } else {
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            (0, elapsed, elapsed)
        };

        self.record_span(
            "forward",
            "open",
            &ctx.session_id,
            Some(resolved_id),
            rtt_ms,
            total_ms,
            overhead_ms,
            true,
        );
        Ok(rec)
    }

    pub fn withdraw_forward(
        &self,
        ctx: &SessionExecutionContext,
        forward_id: &str,
        now_ms: u64,
    ) -> Result<RadiusForwardRecord, RadiusServiceError> {
        let _ = self.validate_context(ctx, "forwards.withdraw", now_ms)?;
        let mut fwds = self.forwards.write().map_err(|_| RadiusServiceError::LockPoisoned)?;
        fwds.withdraw(forward_id)
    }

    pub fn list_terminals(&self) -> Vec<RadiusTerminalSession> {
        self.terminals.read().map_or_else(|_| Vec::new(), |t| t.list())
    }

    pub fn list_forwards(&self) -> Vec<RadiusForwardRecord> {
        self.forwards.read().map_or_else(|_| Vec::new(), |f| f.list())
    }

    fn teardown_all(
        &self,
        reason: &str,
        new_gate: Option<RadiusAuthGate>,
        connected: Option<bool>,
        now_ms: u64,
    ) -> TeardownReport {
        let closed_streams = if let Ok(mut core) = self.core.write() {
            if let Some(gate) = new_gate {
                core.auth_gate = gate;
            }
            if let Some(conn) = connected {
                core.gateway_connected = conn;
            }
            let mut count = 0;
            for stream in core.active_streams.values_mut() {
                if !stream.closed {
                    stream.closed = true;
                    count += 1;
                }
            }
            count
        } else {
            0
        };

        let closed_terminals = self.terminals.write().map_or(0, |mut t| t.close_all(now_ms));
        let withdrawn_forwards = self.forwards.write().map_or(0, |mut f| f.withdraw_all());
        let released_leases = self.machines.write().map_or(0, |mut m| m.release_all_leases(now_ms));

        if let Ok(mut core) = self.core.write() {
            core.quota.active_leases = 0;
            let snap = core.quota.clone();
            core.billing.sync_from_quota(&snap);
            let gate = core.auth_gate;
            let conn = core.gateway_connected;
            drop(core);
            self.sync_flags(gate, conn);
        }

        TeardownReport {
            reason: reason.to_owned(),
            closed_streams,
            closed_terminals,
            withdrawn_forwards,
            released_leases,
            fallback_to_this_device: false,
        }
    }

    pub fn on_credential_expired(&self, now_ms: u64) -> TeardownReport {
        self.teardown_all("credential_expired", Some(RadiusAuthGate::Expired), None, now_ms)
    }

    pub fn on_account_revoked(&self, now_ms: u64) -> TeardownReport {
        self.teardown_all("account_revoked", Some(RadiusAuthGate::Revoked), Some(false), now_ms)
    }

    pub fn on_gateway_disconnected(&self, now_ms: u64) -> TeardownReport {
        self.teardown_all("gateway_disconnected", None, Some(false), now_ms)
    }
}

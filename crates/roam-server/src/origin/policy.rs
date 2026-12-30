//! Unified HTTP & `/chord` WebSocket `HostPolicy`, temporary start hosts, revocations, and `SignInLinks`.

use crate::origin::host_name::{HOSTS_MAX, NormalizedAuthority, NormalizedOrigin, public_host_of};
use roam_core::ports::security::{AdmittedOrigin, HttpAdmissionDecision, HttpAdmissionPolicy, HttpAdmissionRequest};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

static PROCESS_EPOCH: OnceLock<Instant> = OnceLock::new();

pub fn monotonic_now_ms() -> u64 {
    let origin = PROCESS_EPOCH.get_or_init(Instant::now);
    u64::try_from(origin.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostPolicyError {
    InvalidHost(String),
    TooManyHosts { max: usize },
}

impl fmt::Display for HostPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHost(raw) => write!(f, "invalid public host `{raw}`"),
            Self::TooManyHosts { max } => write!(f, "at most {max} public host names are allowed"),
        }
    }
}

impl std::error::Error for HostPolicyError {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemporaryHost {
    pub host: String,
    pub expires_at_ms: Option<u64>,
}

impl TemporaryHost {
    pub fn is_active_at(&self, now_ms: u64) -> bool {
        self.expires_at_ms.is_none_or(|exp| now_ms < exp)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignInLinkToken {
    key: String,
    id: u64,
}

type CloseCallback = Arc<dyn Fn() + Send + Sync>;

/// Tracks open `/chord` links per sign-in (and per admitted host) for immediate revocation teardown.
#[derive(Default)]
pub struct SignInLinks {
    next_id: AtomicU64,
    entries: Mutex<HashMap<String, Vec<(u64, CloseCallback)>>>,
}

impl SignInLinks {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, sign_in: impl Into<String>, close: CloseCallback) -> SignInLinkToken {
        let key = sign_in.into();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        if let Ok(mut guard) = self.entries.lock() {
            guard.entry(key.clone()).or_default().push((id, close));
        }
        SignInLinkToken { key, id }
    }

    pub fn remove(&self, token: &SignInLinkToken) {
        if let Ok(mut guard) = self.entries.lock()
            && let Some(list) = guard.get_mut(&token.key)
        {
            list.retain(|(id, _)| *id != token.id);
            if list.is_empty() {
                guard.remove(&token.key);
            }
        }
    }

    pub fn close(&self, sign_in: &str) -> usize {
        let callbacks = match self.entries.lock() {
            Ok(mut guard) => guard.remove(sign_in).unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let count = callbacks.len();
        for (_, close) in callbacks {
            close();
        }
        count
    }

    pub fn close_all(&self) -> usize {
        let all: Vec<CloseCallback> = match self.entries.lock() {
            Ok(mut guard) => guard
                .drain()
                .flat_map(|(_, list)| list.into_iter().map(|(_, cb)| cb))
                .collect(),
            Err(_) => Vec::new(),
        };
        let count = all.len();
        for close in all {
            close();
        }
        count
    }

    pub fn size(&self) -> usize {
        self.entries.lock().map_or(0, |guard| guard.len())
    }
}

pub fn host_link_key(host: &str) -> String {
    format!("host:{host}")
}

/// Single-normalization HTTP/WS admission policy unifying loopback, `Public address`,
/// temporary `--public-host` bootstrap names (`pi.start-hosts`), and revocations.
#[derive(Clone, Debug, Default)]
pub struct HostPolicy {
    configured_public_hosts: Vec<String>,
    temp_hosts: Vec<TemporaryHost>,
    revoked_hosts: BTreeSet<String>,
    revoked_sign_ins: BTreeSet<String>,
    combined_hosts: Vec<String>,
}

impl HostPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_public_hosts(hosts: impl IntoIterator<Item = String>) -> Result<Self, HostPolicyError> {
        let mut policy = Self::new();
        for raw in hosts {
            policy.add_public_host(&raw)?;
        }
        Ok(policy)
    }

    pub fn add_public_host(&mut self, raw: &str) -> Result<String, HostPolicyError> {
        let normalized = public_host_of(raw).ok_or_else(|| HostPolicyError::InvalidHost(raw.to_owned()))?;
        if !self.configured_public_hosts.iter().any(|h| h == &normalized) {
            if self.configured_public_hosts.len() >= HOSTS_MAX {
                return Err(HostPolicyError::TooManyHosts { max: HOSTS_MAX });
            }
            self.configured_public_hosts.push(normalized.clone());
        }
        self.revoked_hosts.remove(&normalized);
        self.rebuild_combined();
        Ok(normalized)
    }

    pub fn remove_public_host(&mut self, raw: &str) -> bool {
        let target = public_host_of(raw).unwrap_or_else(|| raw.to_ascii_lowercase());
        let before = self.configured_public_hosts.len();
        self.configured_public_hosts.retain(|h| h != &target);
        let removed = self.configured_public_hosts.len() != before;
        if removed {
            self.rebuild_combined();
        }
        removed
    }

    pub fn set_public_hosts(&mut self, hosts: &[String]) -> Result<(), HostPolicyError> {
        let mut next = Vec::with_capacity(hosts.len());
        for raw in hosts {
            let normalized = public_host_of(raw).ok_or_else(|| HostPolicyError::InvalidHost(raw.clone()))?;
            if !next.iter().any(|h| h == &normalized) {
                if next.len() >= HOSTS_MAX {
                    return Err(HostPolicyError::TooManyHosts { max: HOSTS_MAX });
                }
                next.push(normalized);
            }
        }
        for host in &next {
            self.revoked_hosts.remove(host);
        }
        self.configured_public_hosts = next;
        self.rebuild_combined();
        Ok(())
    }

    pub fn add_temp_host(&mut self, raw: &str, expires_at_ms: Option<u64>) -> Result<String, HostPolicyError> {
        let normalized = public_host_of(raw).ok_or_else(|| HostPolicyError::InvalidHost(raw.to_owned()))?;
        if let Some(existing) = self.temp_hosts.iter_mut().find(|h| h.host == normalized) {
            existing.expires_at_ms = expires_at_ms;
        } else {
            self.temp_hosts.push(TemporaryHost {
                host: normalized.clone(),
                expires_at_ms,
            });
        }
        self.revoked_hosts.remove(&normalized);
        self.rebuild_combined();
        Ok(normalized)
    }

    pub fn clear_temp_hosts(&mut self) {
        self.temp_hosts.clear();
        self.rebuild_combined();
    }

    pub fn expire_temp_hosts(&mut self, now_ms: u64) -> usize {
        let before = self.temp_hosts.len();
        self.temp_hosts.retain(|entry| entry.is_active_at(now_ms));
        let removed = before.saturating_sub(self.temp_hosts.len());
        if removed > 0 {
            self.rebuild_combined();
        }
        removed
    }

    pub fn revoke_host(&mut self, raw: &str, links: Option<&SignInLinks>) -> Option<String> {
        let normalized = public_host_of(raw)?;
        self.configured_public_hosts.retain(|h| h != &normalized);
        self.temp_hosts.retain(|h| h.host != normalized);
        self.revoked_hosts.insert(normalized.clone());
        self.rebuild_combined();
        if let Some(links) = links {
            let _ = links.close(&host_link_key(&normalized));
        }
        Some(normalized)
    }

    pub fn revoke_sign_in(&mut self, sign_in: &str, links: Option<&SignInLinks>) -> usize {
        self.revoked_sign_ins.insert(sign_in.to_owned());
        links.map_or(0, |l| l.close(sign_in))
    }

    pub fn is_sign_in_revoked(&self, sign_in: &str) -> bool {
        self.revoked_sign_ins.contains(sign_in)
    }

    pub fn is_host_revoked(&self, host: &str) -> bool {
        self.revoked_hosts.contains(host)
    }

    pub fn configured_public_hosts(&self) -> &[String] {
        &self.configured_public_hosts
    }

    pub fn temporary_hosts(&self) -> &[TemporaryHost] {
        &self.temp_hosts
    }

    pub fn active_hosts_at(&self, now_ms: u64) -> Vec<String> {
        self.collect_hosts(Some(now_ms))
    }

    pub fn is_host_admitted_at(&self, host: &str, now_ms: u64) -> bool {
        if self.revoked_hosts.contains(host) {
            return false;
        }
        self.configured_public_hosts.iter().any(|h| h == host)
            || self
                .temp_hosts
                .iter()
                .any(|entry| entry.host == host && entry.is_active_at(now_ms))
    }

    pub fn admit_request_at(&self, req: &HttpAdmissionRequest, now_ms: u64) -> HttpAdmissionDecision {
        self.admit_extended(req, &[], None, None, false, now_ms)
    }

    pub fn admit_extended(
        &self,
        req: &HttpAdmissionRequest,
        origin_headers: &[String],
        forwarded_host: Option<&str>,
        sign_in_id: Option<&str>,
        require_origin_if_present: bool,
        now_ms: u64,
    ) -> HttpAdmissionDecision {
        let auth = match NormalizedAuthority::from_host_headers(&req.host_headers) {
            Ok(auth) => auth,
            Err(reason) => return reject(400, reason),
        };
        let parsed_origin = match NormalizedOrigin::from_headers(origin_headers, req.origin_header.as_deref()) {
            Ok(origin) => origin,
            Err(reason) => return reject(403, reason),
        };
        if sign_in_id.is_some_and(|id| self.revoked_sign_ins.contains(id)) {
            return reject(403, "sign-in admission revoked");
        }
        if let Err(reason) = auth.validate_forwarded_host(forwarded_host, req.verified_relay) {
            return reject(403, reason);
        }
        if auth.is_loopback {
            return evaluate_loopback(req, &auth, parsed_origin.as_ref(), require_origin_if_present);
        }
        let canonical = auth.canonical_public();
        if self.revoked_hosts.contains(&canonical) {
            return reject(403, "host admission revoked");
        }
        if !self.is_host_admitted_at(&canonical, now_ms) {
            return reject(403, "unlisted or expired Host");
        }
        if let Err(reason) = check_origin(
            req.is_chord_websocket,
            require_origin_if_present,
            parsed_origin.as_ref(),
            |origin| origin.matches_public(&canonical),
        ) {
            return reject(403, reason);
        }
        HttpAdmissionDecision::Admit(AdmittedOrigin {
            origin: format!("https://{canonical}"),
            host: canonical,
        })
    }

    fn collect_hosts(&self, now_ms: Option<u64>) -> Vec<String> {
        let mut out = Vec::new();
        for host in &self.configured_public_hosts {
            if !self.revoked_hosts.contains(host) && !out.iter().any(|h| h == host) {
                out.push(host.clone());
            }
        }
        for entry in &self.temp_hosts {
            let active = now_ms.is_none_or(|now| entry.is_active_at(now));
            if active && !self.revoked_hosts.contains(&entry.host) && !out.iter().any(|h| h == &entry.host) {
                out.push(entry.host.clone());
            }
        }
        out
    }

    fn rebuild_combined(&mut self) {
        self.combined_hosts = self.collect_hosts(None);
    }
}

impl HttpAdmissionPolicy for HostPolicy {
    fn public_hosts(&self) -> &[String] {
        &self.combined_hosts
    }

    fn admit_request(&self, req: &HttpAdmissionRequest) -> HttpAdmissionDecision {
        self.admit_request_at(req, monotonic_now_ms())
    }
}

/// Thread-safe handle around `HostPolicy` + `SignInLinks` shared by the live HTTP/WS router.
#[derive(Clone)]
pub struct SharedHostPolicy {
    inner: Arc<RwLock<HostPolicy>>,
    links: Arc<SignInLinks>,
}

impl SharedHostPolicy {
    pub fn new(policy: HostPolicy, links: Arc<SignInLinks>) -> Self {
        Self {
            inner: Arc::new(RwLock::new(policy)),
            links,
        }
    }

    pub fn links(&self) -> &Arc<SignInLinks> {
        &self.links
    }

    pub fn snapshot(&self) -> HostPolicy {
        self.inner.read().map_or_else(|_| HostPolicy::new(), |g| g.clone())
    }

    pub fn add_public_host(&self, raw: &str) -> Result<String, HostPolicyError> {
        self.inner
            .write()
            .map_err(|_| HostPolicyError::InvalidHost("policy lock poisoned".to_owned()))?
            .add_public_host(raw)
    }

    pub fn remove_public_host(&self, raw: &str) -> bool {
        self.inner.write().is_ok_and(|mut guard| guard.remove_public_host(raw))
    }

    pub fn set_public_hosts(&self, hosts: &[String]) -> Result<(), HostPolicyError> {
        self.inner
            .write()
            .map_err(|_| HostPolicyError::InvalidHost("policy lock poisoned".to_owned()))?
            .set_public_hosts(hosts)
    }

    pub fn add_temp_host(&self, raw: &str, expires_at_ms: Option<u64>) -> Result<String, HostPolicyError> {
        self.inner
            .write()
            .map_err(|_| HostPolicyError::InvalidHost("policy lock poisoned".to_owned()))?
            .add_temp_host(raw, expires_at_ms)
    }

    pub fn clear_temp_hosts(&self) {
        if let Ok(mut guard) = self.inner.write() {
            guard.clear_temp_hosts();
        }
    }

    pub fn revoke_host(&self, raw: &str) -> Option<String> {
        let revoked = self
            .inner
            .write()
            .ok()
            .and_then(|mut guard| guard.revoke_host(raw, None))?;
        let _ = self.links.close(&host_link_key(&revoked));
        Some(revoked)
    }

    pub fn revoke_sign_in(&self, sign_in: &str) -> usize {
        if let Ok(mut guard) = self.inner.write() {
            let _ = guard.revoke_sign_in(sign_in, None);
        }
        self.links.close(sign_in)
    }

    pub fn is_still_admitted(&self, host: &str, is_loopback_host: bool, sign_in_id: Option<&str>) -> bool {
        let now_ms = monotonic_now_ms();
        let Ok(guard) = self.inner.read() else {
            return false;
        };
        if let Some(sign_in) = sign_in_id
            && guard.is_sign_in_revoked(sign_in)
        {
            return false;
        }
        is_loopback_host || guard.is_host_admitted_at(host, now_ms)
    }

    pub fn admit_request(&self, req: &HttpAdmissionRequest) -> HttpAdmissionDecision {
        match self.inner.read() {
            Ok(guard) => HttpAdmissionPolicy::admit_request(&*guard, req),
            Err(_) => reject(500, "host policy lock poisoned"),
        }
    }

    pub fn admit_extended(
        &self,
        req: &HttpAdmissionRequest,
        origin_headers: &[String],
        forwarded_host: Option<&str>,
        sign_in_id: Option<&str>,
        require_origin_if_present: bool,
    ) -> HttpAdmissionDecision {
        let now_ms = monotonic_now_ms();
        match self.inner.read() {
            Ok(guard) => guard.admit_extended(
                req,
                origin_headers,
                forwarded_host,
                sign_in_id,
                require_origin_if_present,
                now_ms,
            ),
            Err(_) => reject(500, "host policy lock poisoned"),
        }
    }
}

pub(crate) fn evaluate_loopback(
    req: &HttpAdmissionRequest,
    auth: &NormalizedAuthority,
    parsed_origin: Option<&NormalizedOrigin>,
    require_origin_if_present: bool,
) -> HttpAdmissionDecision {
    if !req.local_is_loopback {
        return reject(403, "nonlocal connection cannot claim loopback Host");
    }
    if req.forwarded_for.is_some() {
        return reject(403, "forwarded request cannot be admitted as local loopback");
    }
    if auth.effective_port(80) != req.local_port {
        return reject(403, "loopback Host port does not match local listener port");
    }
    if let Err(reason) = check_origin(
        req.is_chord_websocket,
        require_origin_if_present,
        parsed_origin,
        |origin| origin.matches_loopback(&auth.host, req.local_port),
    ) {
        return reject(403, reason);
    }
    let admitted_host = auth.with_port_for_http(80);
    HttpAdmissionDecision::Admit(AdmittedOrigin {
        origin: format!("http://{admitted_host}"),
        host: admitted_host,
    })
}

pub(crate) fn check_origin(
    is_chord_ws: bool,
    require_origin_if_present: bool,
    parsed_origin: Option<&NormalizedOrigin>,
    predicate: impl Fn(&NormalizedOrigin) -> bool,
) -> Result<(), &'static str> {
    if is_chord_ws {
        let Some(origin) = parsed_origin else {
            return Err("missing Origin header on /chord WebSocket upgrade");
        };
        if !predicate(origin) {
            return Err("Origin mismatch on /chord WebSocket upgrade");
        }
    } else if require_origin_if_present
        && let Some(origin) = parsed_origin
        && !predicate(origin)
    {
        return Err("Origin mismatch on HTTP request");
    }
    Ok(())
}

fn reject(status: u16, reason: &str) -> HttpAdmissionDecision {
    HttpAdmissionDecision::Reject {
        status,
        reason: reason.to_owned(),
    }
}

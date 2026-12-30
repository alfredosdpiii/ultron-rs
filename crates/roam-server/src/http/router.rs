//! Admission-gated HTTP/1.1 router: PWA assets, HTML shell, `/_pi-roam/` + `/_p4/` base routes,
//! plugin routes with conflict checks, and `/chord` WebSocket handoff.

use crate::assets::{AssetDisposition, EmbeddedAsset};
use crate::forward::{PortForwardManager, handle_port_proxy_stream, parse_port_proxy_path};
use crate::http::parser::{HttpParseError, ParsedHttpRequest, read_http_request};
use crate::identity::{IdentityStore, register_identity_routes};
use crate::oauth::{OAuthReturnRegistry, register_oauth_routes};
use crate::origin::{NormalizedAuthority, SharedHostPolicy};
use crate::preferences::{PreferencesStore, register_preferences_routes};
use crate::pwa::{INLINE_ASSET_SANDBOX_CSP, INSTALLABLE_PAGE_CSP, pwa_asset, render_shell_html};
use crate::session::{SessionWorkspaceManager, extract_session_ws_id, handle_session_ws_upgrade};
use crate::terminal_attach::{TerminalManager, handle_terminal_ws_upgrade, is_terminal_ws_path};
use crate::turn::{HARNESS_WS_COMPAT_PATH, HARNESS_WS_PATH, ThingHarness, handle_harness_ws_upgrade};
use crate::ws::handle_chord_upgrade;
use roam_core::ports::security::{AdmittedOrigin, HttpAdmissionDecision, HttpAdmissionRequest};
use roam_data::link::WsConfig;
use roam_data::reactor::ChordReactor;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

pub const BASE_PREFIX: &str = "/_pi-roam/";
pub const OLD_BASE_PREFIX: &str = "/_p4/";
pub const SIGNED_IN_PATH: &str = "/_pi-roam/signed-in";
pub const HEALTH_PATH: &str = "/_pi-roam/health";
pub const WEB_BASE_PATH: &str = "/_chord/web/base";
pub const WEB_METRICS_PATH: &str = "/_chord/web/metrics";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebBaseMeta {
    pub base_hash: String,
    pub plugin_bundle_hash: String,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixture_fingerprint: Option<String>,
}

impl Default for WebBaseMeta {
    fn default() -> Self {
        Self {
            base_hash: "embedded-shell-v1".to_owned(),
            plugin_bundle_hash: "builtin-v1".to_owned(),
            generation: 1,
            fixture_fingerprint: None,
        }
    }
}

/// Mirrors every `"<METHOD> /_pi-roam/<rest>"` route under `"<METHOD> /_p4/<rest>"` (`base-routes.ts` parity).
fn route_pattern_matches(pattern: &str, path: &str) -> bool {
    if !pattern.contains("/:") {
        return false;
    }
    let pat_segs: Vec<&str> = pattern.split('/').collect();
    let path_segs: Vec<&str> = path.split('/').collect();
    if pat_segs.len() != path_segs.len() {
        return false;
    }
    pat_segs.into_iter().zip(path_segs).all(|(p, actual)| {
        if p.starts_with(':') {
            !actual.is_empty()
        } else {
            p == actual
        }
    })
}

pub fn base_routes<V: Clone>(routes: BTreeMap<String, V>) -> BTreeMap<String, V> {
    let mut served = routes.clone();
    for (key, route) in routes {
        if let Some((method, path)) = key.split_once(' ')
            && let Some(suffix) = path.strip_prefix(BASE_PREFIX)
        {
            served.insert(format!("{method} {OLD_BASE_PREFIX}{suffix}"), route);
        }
    }
    served
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteConflictError {
    pub method: String,
    pub path: String,
    pub existing_owner: String,
    pub incoming_owner: String,
}

impl fmt::Display for RouteConflictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "route conflict for `{} {}`: already registered by `{}` (incoming `{}`)",
            self.method, self.path, self.existing_owner, self.incoming_owner
        )
    }
}

impl std::error::Error for RouteConflictError {}

#[derive(Clone, Debug)]
pub struct AdmittedHttpRequest {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub admitted: AdmittedOrigin,
    pub peer: SocketAddr,
    pub local: SocketAddr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoamHttpResponse {
    pub status: u16,
    pub reason: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RoamHttpResponse {
    pub fn new(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            reason: status_reason(status),
            headers: Vec::new(),
            body,
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn ok_json(value: &Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"null".to_vec());
        Self::new(200, body)
            .with_header("Content-Type", "application/json; charset=utf-8")
            .with_header("Cache-Control", "no-store")
            .with_header("X-Content-Type-Options", "nosniff")
    }

    pub fn shell_html(title: &str) -> Self {
        Self::new(200, render_shell_html(title).into_bytes())
            .with_header("Content-Type", "text/html; charset=utf-8")
            .with_header("Cache-Control", "no-cache")
            .with_header("Content-Security-Policy", INSTALLABLE_PAGE_CSP)
            .with_header("X-Content-Type-Options", "nosniff")
    }

    pub fn from_asset(asset: &EmbeddedAsset) -> Self {
        let mut resp = Self::new(200, asset.bytes.to_vec())
            .with_header("Content-Type", asset.mime)
            .with_header("Cache-Control", asset.cache_control)
            .with_header("Content-Disposition", asset.disposition.header_value())
            .with_header("X-Content-Type-Options", "nosniff");
        if let Some(scope) = asset.service_worker_allowed {
            resp = resp.with_header("Service-Worker-Allowed", scope);
        } else if asset.disposition == AssetDisposition::Inline {
            resp = resp.with_header("Content-Security-Policy", INLINE_ASSET_SANDBOX_CSP);
        }
        resp
    }

    pub fn error(status: u16, message: &str) -> Self {
        Self::new(status, message.as_bytes().to_vec())
            .with_header("Content-Type", "text/plain; charset=utf-8")
            .with_header("Cache-Control", "no-store")
            .with_header("X-Content-Type-Options", "nosniff")
    }

    pub fn to_http1_bytes(&self, include_body: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(256 + if include_body { self.body.len() } else { 0 });
        out.extend_from_slice(format!("HTTP/1.1 {} {}\r\n", self.status, self.reason).as_bytes());
        out.extend_from_slice(format!("Content-Length: {}\r\n", self.body.len()).as_bytes());
        out.extend_from_slice(b"Connection: close\r\n");
        for (name, value) in &self.headers {
            out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
        }
        out.extend_from_slice(b"\r\n");
        if include_body {
            out.extend_from_slice(&self.body);
        }
        out
    }
}

pub type RouteHandler = Arc<dyn Fn(&AdmittedHttpRequest) -> RoamHttpResponse + Send + Sync>;
pub type AsyncRouteHandler =
    Arc<dyn Fn(AdmittedHttpRequest) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> + Send + Sync>;

#[derive(Clone)]
struct RegisteredRoute {
    owner: String,
    handler: RouteHandler,
}

#[derive(Clone)]
struct RegisteredAsyncRoute {
    owner: String,
    handler: AsyncRouteHandler,
}

pub struct HttpRouter {
    host_policy: SharedHostPolicy,
    chord_reactor: ChordReactor,
    ws_config: WsConfig,
    identity: Option<Arc<IdentityStore>>,
    oauth: RwLock<Option<Arc<OAuthReturnRegistry>>>,
    harness: RwLock<Option<Arc<ThingHarness>>>,
    sessions: RwLock<Option<Arc<SessionWorkspaceManager>>>,
    port_forwards: RwLock<Option<Arc<PortForwardManager>>>,
    terminals: RwLock<Option<Arc<TerminalManager>>>,
    preferences: Option<Arc<PreferencesStore>>,
    require_ws_auth: AtomicBool,
    routes: RwLock<BTreeMap<(String, String), RegisteredRoute>>,
    async_routes: RwLock<BTreeMap<(String, String), RegisteredAsyncRoute>>,
    trusted_relay_peers: RwLock<HashSet<IpAddr>>,
    web_dist_dir: RwLock<Option<PathBuf>>,
    web_base_meta: RwLock<WebBaseMeta>,
}

impl HttpRouter {
    pub fn new(host_policy: SharedHostPolicy, chord_reactor: ChordReactor, ws_config: WsConfig) -> Self {
        let identity = IdentityStore::open_in_memory().ok().map(Arc::new);
        let preferences = PreferencesStore::open_in_memory().ok().map(Arc::new);
        Self::new_with_optional_stores(host_policy, chord_reactor, ws_config, identity, preferences)
    }

    pub fn new_with_identity(
        host_policy: SharedHostPolicy,
        chord_reactor: ChordReactor,
        ws_config: WsConfig,
        identity: Arc<IdentityStore>,
    ) -> Self {
        let preferences = PreferencesStore::open_in_memory().ok().map(Arc::new);
        Self::new_with_optional_stores(host_policy, chord_reactor, ws_config, Some(identity), preferences)
    }

    pub fn new_with_stores(
        host_policy: SharedHostPolicy,
        chord_reactor: ChordReactor,
        ws_config: WsConfig,
        identity: Arc<IdentityStore>,
        preferences: Arc<PreferencesStore>,
    ) -> Self {
        Self::new_with_optional_stores(host_policy, chord_reactor, ws_config, Some(identity), Some(preferences))
    }

    fn new_with_optional_stores(
        host_policy: SharedHostPolicy,
        chord_reactor: ChordReactor,
        ws_config: WsConfig,
        identity: Option<Arc<IdentityStore>>,
        preferences: Option<Arc<PreferencesStore>>,
    ) -> Self {
        let reactor_for_health = chord_reactor.clone();
        let router = Self {
            host_policy: host_policy.clone(),
            chord_reactor,
            ws_config,
            identity: identity.clone(),
            oauth: RwLock::new(None),
            harness: RwLock::new(None),
            sessions: RwLock::new(None),
            port_forwards: RwLock::new(None),
            terminals: RwLock::new(None),
            preferences: preferences.clone(),
            require_ws_auth: AtomicBool::new(false),
            routes: RwLock::new(BTreeMap::new()),
            async_routes: RwLock::new(BTreeMap::new()),
            trusted_relay_peers: RwLock::new(HashSet::new()),
            web_dist_dir: RwLock::new(None),
            web_base_meta: RwLock::new(WebBaseMeta::default()),
        };
        let mut defaults: BTreeMap<String, RouteHandler> = BTreeMap::new();
        defaults.insert(
            format!("GET {HEALTH_PATH}"),
            Arc::new(move |req| {
                RoamHttpResponse::ok_json(&json!({
                    "ok": true,
                    "host": req.admitted.host,
                    "origin": req.admitted.origin,
                    "active_sessions": reactor_for_health.active_sessions(),
                    "active_holds": reactor_for_health.active_holds(),
                }))
            }),
        );
        if let Some(store) = identity {
            let _ = router.register_base_routes("pi.base", defaults);
            let _ = register_identity_routes(&router, Arc::clone(&store), host_policy);
            if let Some(prefs) = preferences {
                let _ = register_preferences_routes(&router, store, prefs);
            }
        } else {
            defaults.insert(
                format!("GET {SIGNED_IN_PATH}"),
                Arc::new(|_req| RoamHttpResponse::ok_json(&Value::Null)),
            );
            let _ = router.register_base_routes("pi.base", defaults);
        }
        router
    }

    pub fn identity(&self) -> Option<&Arc<IdentityStore>> {
        self.identity.as_ref()
    }

    pub fn oauth(&self) -> Option<Arc<OAuthReturnRegistry>> {
        self.oauth.read().ok().and_then(|g| g.clone())
    }

    pub fn attach_oauth(&self, registry: Arc<OAuthReturnRegistry>) -> Result<(), RouteConflictError> {
        if let Ok(mut guard) = self.oauth.write() {
            *guard = Some(Arc::clone(&registry));
        }
        if let Some(identity) = self.identity.as_ref() {
            register_oauth_routes(self, registry, Arc::clone(identity))?;
        }
        Ok(())
    }

    pub fn preferences(&self) -> Option<&Arc<PreferencesStore>> {
        self.preferences.as_ref()
    }

    pub fn set_require_ws_auth(&self, require: bool) {
        self.require_ws_auth.store(require, Ordering::Release);
    }

    pub fn require_ws_auth(&self) -> bool {
        self.require_ws_auth.load(Ordering::Acquire)
    }

    pub fn set_web_dist_dir(&self, dir: Option<PathBuf>) {
        if let Some(ref root) = dir
            && let Ok(bytes) = std::fs::read(root.join("index.html"))
        {
            let hash = hex_sha256_prefix(&bytes);
            if let Ok(mut meta) = self.web_base_meta.write() {
                meta.base_hash = hash;
            }
        }
        if let Ok(mut guard) = self.web_dist_dir.write() {
            *guard = dir;
        }
    }

    pub fn set_web_base_meta(&self, meta: WebBaseMeta) {
        if let Ok(mut guard) = self.web_base_meta.write() {
            *guard = meta;
        }
    }

    pub fn web_base_meta(&self) -> WebBaseMeta {
        self.web_base_meta
            .read()
            .map_or_else(|_| WebBaseMeta::default(), |guard| guard.clone())
    }

    pub fn bump_web_generation(&self, plugin_bundle_hash: impl Into<String>) -> WebBaseMeta {
        if let Ok(mut guard) = self.web_base_meta.write() {
            guard.generation = guard.generation.saturating_add(1);
            guard.plugin_bundle_hash = plugin_bundle_hash.into();
            return guard.clone();
        }
        WebBaseMeta::default()
    }

    pub fn host_policy(&self) -> &SharedHostPolicy {
        &self.host_policy
    }

    pub fn attach_harness(&self, harness: Arc<ThingHarness>) {
        if let Ok(mut guard) = self.harness.write() {
            *guard = Some(harness);
        }
    }

    pub fn harness(&self) -> Option<Arc<ThingHarness>> {
        self.harness.read().ok().and_then(|g| g.clone())
    }

    pub fn attach_sessions(&self, sessions: Arc<SessionWorkspaceManager>) {
        if let Ok(mut guard) = self.sessions.write() {
            *guard = Some(sessions);
        }
    }

    pub fn sessions(&self) -> Option<Arc<SessionWorkspaceManager>> {
        self.sessions.read().ok().and_then(|g| g.clone())
    }

    pub fn attach_port_forwards(&self, port_forwards: Arc<PortForwardManager>) {
        if let Ok(mut guard) = self.port_forwards.write() {
            *guard = Some(port_forwards);
        }
    }

    pub fn port_forwards(&self) -> Option<Arc<PortForwardManager>> {
        self.port_forwards.read().ok().and_then(|g| g.clone())
    }

    pub fn attach_terminals(&self, terminals: Arc<TerminalManager>) {
        if let Ok(mut guard) = self.terminals.write() {
            *guard = Some(terminals);
        }
    }

    pub fn terminals(&self) -> Option<Arc<TerminalManager>> {
        self.terminals.read().ok().and_then(|g| g.clone())
    }

    pub fn chord_reactor(&self) -> &ChordReactor {
        &self.chord_reactor
    }

    pub fn ws_config(&self) -> &WsConfig {
        &self.ws_config
    }

    pub fn allow_trusted_relay_peer(&self, peer: IpAddr) {
        if let Ok(mut guard) = self.trusted_relay_peers.write() {
            guard.insert(peer);
        }
    }

    pub fn is_trusted_relay_peer(&self, peer: IpAddr) -> bool {
        self.trusted_relay_peers.read().is_ok_and(|guard| guard.contains(&peer))
    }

    pub fn register_route(
        &self,
        owner: impl Into<String>,
        method: &str,
        path: &str,
        handler: RouteHandler,
    ) -> Result<(), RouteConflictError> {
        let owner = owner.into();
        let key = (method.to_ascii_uppercase(), path.to_owned());
        let Ok(mut guard) = self.routes.write() else {
            return Err(RouteConflictError {
                method: key.0,
                path: key.1,
                existing_owner: "lock_poisoned".to_owned(),
                incoming_owner: owner,
            });
        };
        if let Some(existing) = guard.get(&key) {
            return Err(RouteConflictError {
                method: key.0,
                path: key.1,
                existing_owner: existing.owner.clone(),
                incoming_owner: owner,
            });
        }
        guard.insert(key, RegisteredRoute { owner, handler });
        Ok(())
    }

    pub fn register_async_route(
        &self,
        owner: impl Into<String>,
        method: &str,
        path: &str,
        handler: AsyncRouteHandler,
    ) -> Result<(), RouteConflictError> {
        let key = (method.to_ascii_uppercase(), path.to_owned());
        let Ok(mut guard) = self.async_routes.write() else {
            return Err(RouteConflictError {
                method: key.0,
                path: key.1,
                existing_owner: "lock_poisoned".to_owned(),
                incoming_owner: owner.into(),
            });
        };
        if let Some(existing) = guard.get(&key) {
            return Err(RouteConflictError {
                method: key.0,
                path: key.1,
                existing_owner: existing.owner.clone(),
                incoming_owner: owner.into(),
            });
        }
        guard.insert(
            key,
            RegisteredAsyncRoute {
                owner: owner.into(),
                handler,
            },
        );
        Ok(())
    }

    fn lookup_sync_route(&self, method: &str, path: &str) -> Option<RouteHandler> {
        let lookup_method = if method == "HEAD" {
            "GET".to_owned()
        } else {
            method.to_owned()
        };
        let guard = self.routes.read().ok()?;
        if let Some(exact) = guard.get(&(lookup_method.clone(), path.to_owned())) {
            return Some(Arc::clone(&exact.handler));
        }
        guard.iter().find_map(|((m, pattern), route)| {
            (m == &lookup_method && route_pattern_matches(pattern, path)).then(|| Arc::clone(&route.handler))
        })
    }

    fn lookup_async_route(&self, method: &str, path: &str) -> Option<AsyncRouteHandler> {
        let lookup_method = if method == "HEAD" {
            "GET".to_owned()
        } else {
            method.to_owned()
        };
        let guard = self.async_routes.read().ok()?;
        if let Some(exact) = guard.get(&(lookup_method.clone(), path.to_owned())) {
            return Some(Arc::clone(&exact.handler));
        }
        guard.iter().find_map(|((m, pattern), route)| {
            (m == &lookup_method && route_pattern_matches(pattern, path)).then(|| Arc::clone(&route.handler))
        })
    }

    pub fn register_base_routes(
        &self,
        owner: &str,
        routes: BTreeMap<String, RouteHandler>,
    ) -> Result<(), RouteConflictError> {
        for (spec, handler) in base_routes(routes) {
            if let Some((method, path)) = spec.split_once(' ') {
                self.register_route(owner, method, path, handler)?;
            }
        }
        Ok(())
    }

    pub fn register_base_async_routes(
        &self,
        owner: &str,
        routes: BTreeMap<String, AsyncRouteHandler>,
    ) -> Result<(), RouteConflictError> {
        for (spec, handler) in base_routes(routes) {
            if let Some((method, path)) = spec.split_once(' ') {
                self.register_async_route(owner, method, path, handler)?;
            }
        }
        Ok(())
    }

    pub fn registered_route_keys(&self) -> Vec<(String, String)> {
        self.routes
            .read()
            .map_or_else(|_| Vec::new(), |guard| guard.keys().cloned().collect())
    }

    pub fn admit_parsed(&self, req: &ParsedHttpRequest, peer: SocketAddr, local: SocketAddr) -> HttpAdmissionDecision {
        let origin_headers = req.header_values("origin");
        let admission_req = HttpAdmissionRequest {
            host_headers: req.header_values("host"),
            origin_header: origin_headers.first().cloned(),
            forwarded_for: req.first_header("x-forwarded-for").map(str::to_owned),
            local_is_loopback: peer.ip().is_loopback() && local.ip().is_loopback(),
            verified_relay: self.is_trusted_relay_peer(peer.ip()),
            is_chord_websocket: req.path == self.ws_config.path
                || req.path == HARNESS_WS_PATH
                || req.path == HARNESS_WS_COMPAT_PATH
                || extract_session_ws_id(&req.path).is_some()
                || is_terminal_ws_path(&req.path)
                || (req.has_upgrade_websocket() && parse_port_proxy_path(&req.path).is_some()),
            local_port: local.port(),
        };
        self.host_policy.admit_extended(
            &admission_req,
            &origin_headers,
            req.first_header("x-forwarded-host"),
            req.first_header("x-roam-sign-in"),
            !matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS"),
        )
    }

    pub async fn handle_connection(self: Arc<Self>, mut stream: TcpStream, peer: SocketAddr, local: SocketAddr) {
        drop(stream.set_nodelay(true));
        let req = match read_http_request(&mut stream).await {
            Ok(req) => req,
            Err(HttpParseError::Closed | HttpParseError::Timeout) => return,
            Err(HttpParseError::TooLarge) => {
                write_response(
                    &mut stream,
                    &RoamHttpResponse::error(431, "request header or body too large"),
                    true,
                )
                .await;
                return;
            }
            Err(HttpParseError::Malformed(msg)) => {
                write_response(&mut stream, &RoamHttpResponse::error(400, &msg), true).await;
                return;
            }
        };

        let admitted = match self.admit_parsed(&req, peer, local) {
            HttpAdmissionDecision::Admit(admitted) => admitted,
            HttpAdmissionDecision::Reject { status, reason } => {
                write_response(
                    &mut stream,
                    &RoamHttpResponse::error(status, &reason),
                    req.method != "HEAD",
                )
                .await;
                return;
            }
        };

        if req.path == self.ws_config.path {
            let is_loopback_host = req
                .first_header("host")
                .and_then(NormalizedAuthority::parse_http_host)
                .is_some_and(|a| a.is_loopback);
            let sign_in_id = req.first_header("x-roam-sign-in").map(str::to_owned);
            handle_chord_upgrade(stream, req, admitted, is_loopback_host, sign_in_id, &self).await;
            return;
        }

        if (req.path == HARNESS_WS_PATH || req.path == HARNESS_WS_COMPAT_PATH)
            && let Some(harness) = self.harness()
        {
            handle_harness_ws_upgrade(stream, req, &self, harness).await;
            return;
        }

        if extract_session_ws_id(&req.path).is_some()
            && let Some(sessions) = self.sessions()
        {
            handle_session_ws_upgrade(stream, req, &self, sessions).await;
            return;
        }

        if is_terminal_ws_path(&req.path)
            && let Some(terminals) = self.terminals()
        {
            handle_terminal_ws_upgrade(stream, req, &self, terminals).await;
            return;
        }

        if let Some((forward_id, upstream_path, proxy_prefix)) = parse_port_proxy_path(&req.path)
            && let Some(port_forwards) = self.port_forwards()
        {
            handle_port_proxy_stream(stream, req, port_forwards, &forward_id, &upstream_path, &proxy_prefix).await;
            return;
        }

        let include_body = req.method != "HEAD";
        let response = if let Some(handler) = self.lookup_async_route(&req.method, &req.path) {
            handler(AdmittedHttpRequest {
                method: req.method,
                path: req.path,
                query: req.query,
                headers: req.headers,
                body: req.body,
                admitted,
                peer,
                local,
            })
            .await
        } else {
            self.dispatch_http(req, admitted, peer, local)
        };
        write_response(&mut stream, &response, include_body).await;
    }

    pub fn dispatch_http(
        &self,
        req: ParsedHttpRequest,
        admitted: AdmittedOrigin,
        peer: SocketAddr,
        local: SocketAddr,
    ) -> RoamHttpResponse {
        let is_read = matches!(req.method.as_str(), "GET" | "HEAD");
        if is_read && let Some(resp) = self.dispatch_static_get(&req.path) {
            return resp;
        }
        let handler = self.lookup_sync_route(&req.method, &req.path);

        match handler {
            Some(handler) => handler(&AdmittedHttpRequest {
                method: req.method,
                path: req.path,
                query: req.query,
                headers: req.headers,
                body: req.body,
                admitted,
                peer,
                local,
            }),
            None => self.dispatch_not_found(is_read, &req.path),
        }
    }

    fn dispatch_static_get(&self, path: &str) -> Option<RoamHttpResponse> {
        if path == WEB_BASE_PATH {
            let meta = self.web_base_meta();
            return Some(RoamHttpResponse::ok_json(&json!({
                "baseHash": meta.base_hash,
                "pluginBundleHash": meta.plugin_bundle_hash,
                "generation": meta.generation,
                "fixtureFingerprint": meta.fixture_fingerprint,
            })));
        }
        if path == WEB_METRICS_PATH {
            let meta = self.web_base_meta();
            return Some(RoamHttpResponse::ok_json(&json!({
                "activeSessions": self.chord_reactor.active_sessions(),
                "activeHolds": self.chord_reactor.active_holds(),
                "generation": meta.generation,
            })));
        }
        if let Some(asset) = pwa_asset(path) {
            return Some(RoamHttpResponse::from_asset(&asset));
        }
        if path.starts_with("/assets/") {
            return self.serve_web_dist_asset(path);
        }
        if path == "/" {
            return Some(
                self.serve_web_dist_index()
                    .unwrap_or_else(|| RoamHttpResponse::shell_html("Pi Roam")),
            );
        }
        None
    }

    fn dispatch_not_found(&self, is_read: bool, path: &str) -> RoamHttpResponse {
        if is_read
            && is_spa_fallback_path(path)
            && let Some(resp) = self.serve_web_dist_index()
        {
            return resp;
        }
        RoamHttpResponse::error(404, "not found")
    }

    fn serve_web_dist_index(&self) -> Option<RoamHttpResponse> {
        let dir = self.web_dist_dir.read().ok()?.clone()?;
        let html = std::fs::read(dir.join("index.html")).ok()?;
        Some(
            RoamHttpResponse::new(200, html)
                .with_header("Content-Type", "text/html; charset=utf-8")
                .with_header("Cache-Control", "no-cache")
                .with_header("Content-Security-Policy", INSTALLABLE_PAGE_CSP)
                .with_header("X-Content-Type-Options", "nosniff"),
        )
    }

    fn serve_web_dist_asset(&self, req_path: &str) -> Option<RoamHttpResponse> {
        let dir = self.web_dist_dir.read().ok()?.clone()?;
        let rel = req_path.strip_prefix("/assets/")?;
        if rel.is_empty() || rel.contains('\\') || rel.contains('\0') {
            return Some(RoamHttpResponse::error(400, "invalid asset path"));
        }
        let rel_path = Path::new(rel);
        for comp in rel_path.components() {
            if !matches!(comp, Component::Normal(_)) {
                return Some(RoamHttpResponse::error(400, "invalid asset path"));
            }
        }
        let assets_root = std::fs::canonicalize(dir.join("assets")).ok()?;
        let candidate = std::fs::canonicalize(assets_root.join(rel_path)).ok()?;
        if !candidate.starts_with(&assets_root) || !candidate.is_file() {
            return Some(RoamHttpResponse::error(404, "asset not found"));
        }
        let bytes = std::fs::read(&candidate).ok()?;
        let mime = asset_mime_for_path(&candidate);
        Some(
            RoamHttpResponse::new(200, bytes)
                .with_header("Content-Type", mime)
                .with_header("Cache-Control", "public, max-age=31536000, immutable")
                .with_header("X-Content-Type-Options", "nosniff"),
        )
    }
}

fn is_spa_fallback_path(path: &str) -> bool {
    !path.starts_with(BASE_PREFIX)
        && !path.starts_with(OLD_BASE_PREFIX)
        && !path.starts_with("/_chord/")
        && !path.starts_with("/assets/")
        && !path.starts_with("/icons/")
}

fn asset_mime_for_path(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn hex_sha256_prefix(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(16);
    for b in digest.iter().take(8) {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(crate) async fn write_response(stream: &mut TcpStream, resp: &RoamHttpResponse, include_body: bool) {
    let bytes = resp.to_http1_bytes(include_body);
    // Best-effort write on a closing HTTP/1.1 connection; peer disconnect is harmless.
    drop(stream.write_all(&bytes).await);
    drop(stream.shutdown().await);
}

fn status_reason(status: u16) -> &'static str {
    match status {
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        426 => "Upgrade Required",
        431 => "Request Header Fields Too Large",
        _ => "Internal Server Error",
    }
}

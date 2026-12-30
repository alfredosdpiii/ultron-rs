//! Radius relay v6 protocol (`pi-server.host.v6`), upgrade header parsing (`relay-origins.ts`
//! parity), and exponential-backoff reconnect loop.

use crate::radius::account::{ForwardOriginTemplates, RadiusError, RemotePrincipal, RetrySchedule};
use crate::radius::ws_client::RelayWsClient;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, watch};

pub const RADIUS_HOST_SUBPROTOCOL: &str = "pi-server.host.v6";
pub const RADIUS_CHANNEL_SUBPROTOCOL: &str = "pi-server.channel.v1";
const PLACEHOLDER: &str = "{forward}";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayAddresses {
    pub origin: String,
    pub join_url: String,
}

pub fn parse_forward_origins(headers: &BTreeMap<String, String>) -> ForwardOriginTemplates {
    let forward = headers
        .get("x-radius-forward-origin")
        .and_then(|v| validate_origin_template(v));
    let public_forward = headers
        .get("x-radius-public-forward-origin")
        .and_then(|v| validate_origin_template(v));
    ForwardOriginTemplates {
        forward,
        public_forward,
    }
}

fn validate_origin_template(raw: &str) -> Option<String> {
    let mut parts = raw.split(PLACEHOLDER);
    let _first = parts.next()?;
    let _second = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let sample = raw.replace(PLACEHOLDER, "a0");
    if is_valid_origin(&sample) {
        Some(raw.to_owned())
    } else {
        None
    }
}

pub fn parse_relay_addresses(headers: &BTreeMap<String, String>) -> Option<RelayAddresses> {
    let origin = headers.get("x-radius-origin")?;
    let join = headers.get("x-radius-join-url")?;
    let join_is_http = join.starts_with("http://") || join.starts_with("https://");
    if !is_valid_origin(origin) || !join_is_http || join.contains('?') || join.contains('#') {
        return None;
    }
    Some(RelayAddresses {
        origin: origin.clone(),
        join_url: join.trim_end_matches('/').to_owned(),
    })
}

fn is_valid_origin(raw: &str) -> bool {
    let rest = raw.strip_prefix("https://").or_else(|| raw.strip_prefix("http://"));
    let Some(authority) = rest else {
        return false;
    };
    !authority.is_empty() && !authority.contains('/') && !authority.contains('?') && !authority.contains('#')
}

pub fn relay_ws_url(gateway: &str, installation_id: &str) -> Result<String, RadiusError> {
    let trimmed = gateway.trim().trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        trimmed.to_owned()
    } else {
        return Err(RadiusError::InvalidState(format!(
            "unsupported Radius gateway URL scheme: {gateway}"
        )));
    };
    Ok(format!("{ws_base}/v1/servers/{installation_id}/connect"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostControlV6 {
    Ping,
    Pong,
    ConnectionOpen {
        connection_id: String,
        kind: String,
        installation_id: Option<String>,
        public_origin: Option<String>,
        principal: Option<RemotePrincipal>,
    },
    ConnectionClose {
        connection_id: String,
        code: Option<u16>,
    },
    Credit {
        connection_id: String,
        bytes: u64,
    },
    Snapshot {
        installation_id: String,
        relay_epoch: u64,
        authorized: bool,
    },
}

pub fn parse_host_control_v6(text: &str) -> Result<HostControlV6, RadiusError> {
    let value: Value =
        serde_json::from_str(text).map_err(|e| RadiusError::InvalidState(format!("invalid v6 control JSON: {e}")))?;
    if value.get("version").and_then(Value::as_u64) != Some(2) {
        return Err(RadiusError::InvalidState(
            "v6 control message must carry version 2".to_owned(),
        ));
    }
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| RadiusError::InvalidState("v6 control message missing type".to_owned()))?;
    match kind {
        "ping" => Ok(HostControlV6::Ping),
        "pong" => Ok(HostControlV6::Pong),
        "connection_open" => parse_connection_open(&value),
        "connection_close" => parse_connection_close(&value),
        "credit" => parse_credit(&value),
        "snapshot" => Ok(HostControlV6::Snapshot {
            installation_id: value
                .get("installation_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            relay_epoch: value.get("relay_epoch").and_then(Value::as_u64).unwrap_or(0),
            authorized: value.get("authorized").and_then(Value::as_bool).unwrap_or(false),
        }),
        other => Err(RadiusError::InvalidState(format!(
            "unknown v6 control message type: {other}"
        ))),
    }
}

fn parse_connection_open(value: &Value) -> Result<HostControlV6, RadiusError> {
    let connection_id = value
        .get("connection_id")
        .and_then(Value::as_str)
        .ok_or_else(|| RadiusError::InvalidState("connection_open missing connection_id".to_owned()))?
        .to_owned();
    let kind = value.get("kind").and_then(Value::as_str).unwrap_or("http").to_owned();
    let installation_id = value
        .get("server_name")
        .or_else(|| value.get("installation_id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let public_origin = value.get("public_origin").and_then(Value::as_str).map(str::to_owned);
    let principal = value
        .get("principal")
        .and_then(|p| serde_json::from_value::<RemotePrincipal>(p.clone()).ok());
    Ok(HostControlV6::ConnectionOpen {
        connection_id,
        kind,
        installation_id,
        public_origin,
        principal,
    })
}

fn parse_connection_close(value: &Value) -> Result<HostControlV6, RadiusError> {
    let connection_id = value
        .get("connection_id")
        .and_then(Value::as_str)
        .ok_or_else(|| RadiusError::InvalidState("connection_close missing connection_id".to_owned()))?
        .to_owned();
    let code = value
        .get("code")
        .and_then(Value::as_u64)
        .and_then(|c| u16::try_from(c).ok());
    Ok(HostControlV6::ConnectionClose { connection_id, code })
}

fn parse_credit(value: &Value) -> Result<HostControlV6, RadiusError> {
    let connection_id = value
        .get("connection_id")
        .and_then(Value::as_str)
        .ok_or_else(|| RadiusError::InvalidState("credit missing connection_id".to_owned()))?
        .to_owned();
    let bytes = value
        .get("bytes")
        .and_then(Value::as_u64)
        .filter(|&b| b > 0)
        .ok_or_else(|| RadiusError::InvalidState("credit missing positive bytes".to_owned()))?;
    Ok(HostControlV6::Credit { connection_id, bytes })
}

pub fn encode_host_control_v6(msg: &HostControlV6) -> String {
    match msg {
        HostControlV6::Ping => json!({"version": 2, "type": "ping"}).to_string(),
        HostControlV6::Pong => json!({"version": 2, "type": "pong"}).to_string(),
        HostControlV6::ConnectionOpen {
            connection_id,
            kind,
            installation_id,
            public_origin,
            principal,
        } => json!({
            "version": 2,
            "type": "connection_open",
            "connection_id": connection_id,
            "kind": kind,
            "server_name": installation_id,
            "public_origin": public_origin,
            "principal": principal,
        })
        .to_string(),
        HostControlV6::ConnectionClose { connection_id, code } => json!({
            "version": 2,
            "type": "connection_close",
            "connection_id": connection_id,
            "code": code,
        })
        .to_string(),
        HostControlV6::Credit { connection_id, bytes } => json!({
            "version": 2,
            "type": "credit",
            "connection_id": connection_id,
            "bytes": bytes,
        })
        .to_string(),
        HostControlV6::Snapshot {
            installation_id,
            relay_epoch,
            authorized,
        } => json!({
            "version": 2,
            "type": "snapshot",
            "installation_id": installation_id,
            "relay_epoch": relay_epoch,
            "authorized": authorized,
        })
        .to_string(),
    }
}

pub struct RelayLoopHandle {
    shutdown_tx: watch::Sender<bool>,
    snapshot_count: Arc<AtomicU64>,
    snapshot_notify: Arc<Notify>,
}

impl RelayLoopHandle {
    pub fn stop(&self) {
        // Shutdown is idempotent even if the relay task already exited.
        let _ = self.shutdown_tx.send(true);
    }

    pub fn snapshot_count(&self) -> u64 {
        self.snapshot_count.load(Ordering::Acquire)
    }

    pub async fn wait_for_snapshot_after(&self, previous: u64, timeout: Duration) -> Result<u64, RadiusError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let current = self.snapshot_count.load(Ordering::Acquire);
            if current > previous {
                return Ok(current);
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(RadiusError::RelayClosed);
            }
            drop(tokio::time::timeout(remaining, self.snapshot_notify.notified()).await);
        }
    }
}

struct RelayDriver {
    service: Arc<crate::radius::RadiusService>,
    retry: RetrySchedule,
    shutdown_rx: watch::Receiver<bool>,
    snapshot_count: Arc<AtomicU64>,
    snapshot_notify: Arc<Notify>,
}

impl RelayDriver {
    async fn run(mut self) {
        let mut attempt: u32 = 0;
        while !*self.shutdown_rx.borrow() {
            let Some((ws_url, token, installation_id)) = self.service.current_relay_target() else {
                break;
            };
            match RelayWsClient::connect(&ws_url, &token).await {
                Ok(client) => {
                    attempt = 0;
                    self.drive_connected(client, &installation_id).await;
                    if *self.shutdown_rx.borrow() {
                        break;
                    }
                    self.service.mark_relay_disconnected();
                }
                Err(_) => {
                    attempt = attempt.saturating_add(1);
                    self.service.mark_relay_disconnected();
                    let delay = Duration::from_millis(self.retry.delay_for_attempt(attempt));
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = self.shutdown_rx.changed() => break,
                    }
                }
            }
        }
    }

    async fn drive_connected(&mut self, mut client: RelayWsClient, installation_id: &str) {
        let addrs = parse_relay_addresses(&client.response_headers);
        let forwards = parse_forward_origins(&client.response_headers);
        self.service.update_relay_metadata(
            addrs.as_ref().map(|a| a.origin.clone()),
            addrs.as_ref().map(|a| a.join_url.clone()),
            forwards,
        );
        let epoch = self.service.mark_relay_reconnected_epoch();
        let initial = encode_host_control_v6(&HostControlV6::Snapshot {
            installation_id: installation_id.to_owned(),
            relay_epoch: epoch,
            authorized: true,
        });
        if client.send_text(&initial).await.is_err() {
            return;
        }
        loop {
            tokio::select! {
                _ = self.shutdown_rx.changed() => {
                    drop(client.send_close().await);
                    return;
                }
                frame = client.recv_frame() => {
                    if !self.process_frame(&mut client, frame).await {
                        return;
                    }
                }
            }
        }
    }

    async fn process_frame(
        &self,
        client: &mut RelayWsClient,
        frame: Result<Option<(u8, Vec<u8>)>, RadiusError>,
    ) -> bool {
        match frame {
            Ok(Some((0x1, payload))) => {
                let text = String::from_utf8_lossy(&payload);
                self.dispatch_text(client, &text).await.is_ok()
            }
            Ok(Some((0x9, payload))) => client.send_pong(&payload).await.is_ok(),
            Ok(Some((0x8, _))) | Ok(None) | Err(_) => false,
            Ok(Some(_)) => true,
        }
    }

    async fn dispatch_text(&self, client: &mut RelayWsClient, text: &str) -> Result<(), RadiusError> {
        match parse_host_control_v6(text) {
            Ok(HostControlV6::Ping) => client.send_text(&encode_host_control_v6(&HostControlV6::Pong)).await,
            Ok(HostControlV6::Snapshot { authorized: true, .. }) => {
                self.record_snapshot();
                Ok(())
            }
            Ok(HostControlV6::ConnectionOpen {
                connection_id,
                installation_id,
                public_origin,
                principal,
                ..
            }) => {
                self.handle_connection_open(client, connection_id, installation_id, public_origin, principal)
                    .await
            }
            Ok(_) | Err(_) => Ok(()),
        }
    }

    async fn handle_connection_open(
        &self,
        client: &mut RelayWsClient,
        connection_id: String,
        installation_id: Option<String>,
        public_origin: Option<String>,
        principal: Option<RemotePrincipal>,
    ) -> Result<(), RadiusError> {
        let inst = installation_id.unwrap_or_default();
        let addr = public_origin.unwrap_or_default();
        let who = principal.unwrap_or(RemotePrincipal::Guest {
            id: "anonymous".to_owned(),
        });
        if self.service.authorize_remote_request(&inst, &addr, &who).is_ok() {
            let ack = encode_host_control_v6(&HostControlV6::Snapshot {
                installation_id: inst,
                relay_epoch: self.service.relay_epoch(),
                authorized: true,
            });
            client.send_text(&ack).await?;
            self.record_snapshot();
            Ok(())
        } else {
            let close = encode_host_control_v6(&HostControlV6::ConnectionClose {
                connection_id,
                code: Some(4003),
            });
            client.send_text(&close).await
        }
    }

    fn record_snapshot(&self) {
        self.snapshot_count.fetch_add(1, Ordering::Release);
        self.snapshot_notify.notify_waiters();
    }
}

pub fn spawn_relay_loop(service: Arc<crate::radius::RadiusService>, retry: RetrySchedule) -> Arc<RelayLoopHandle> {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let snapshot_count = Arc::new(AtomicU64::new(0));
    let snapshot_notify = Arc::new(Notify::new());
    let handle = Arc::new(RelayLoopHandle {
        shutdown_tx,
        snapshot_count: Arc::clone(&snapshot_count),
        snapshot_notify: Arc::clone(&snapshot_notify),
    });
    let driver = RelayDriver {
        service,
        retry,
        shutdown_rx,
        snapshot_count,
        snapshot_notify,
    };
    tokio::spawn(driver.run());
    handle
}

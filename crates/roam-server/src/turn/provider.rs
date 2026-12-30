//! Streaming model provider boundary (`StreamingProvider`), HTTP/1.1 SSE/NDJSON client
//! (`HttpSseProvider`), and deterministic `ScriptedProvider` for tests and fuzzing.

use super::types::{TurnError, TurnUsage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

pub type BoxProviderFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderChunk {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ToolCall {
        call_id: String,
        tool_name: String,
        arguments: Value,
    },
    Usage {
        usage: TurnUsage,
    },
    Stop {
        reason: String,
    },
    Error {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderEvent {
    pub chunk: ProviderChunk,
    pub received_at_ms: i64,
    pub is_first_byte: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRequest {
    pub session_id: String,
    pub turn_id: String,
    pub model: String,
    pub prompt: String,
    pub steering: Vec<String>,
    pub tools: Vec<String>,
}

pub trait StreamingProvider: Send + Sync {
    fn provider_label(&self) -> String;
    fn stream_turn(
        &self,
        req: ProviderRequest,
    ) -> BoxProviderFuture<'_, Result<mpsc::Receiver<ProviderEvent>, TurnError>>;
}

fn wall_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Deterministic scripted provider used in unit tests and stateful fuzzing.
#[derive(Clone, Debug)]
pub struct ScriptedProvider {
    pub label: String,
    pub chunks: Vec<ProviderChunk>,
    pub per_chunk_delay_ms: u64,
}

impl ScriptedProvider {
    pub fn new(label: impl Into<String>, chunks: Vec<ProviderChunk>) -> Self {
        Self {
            label: label.into(),
            chunks,
            per_chunk_delay_ms: 0,
        }
    }

    pub fn with_delay_ms(mut self, delay_ms: u64) -> Self {
        self.per_chunk_delay_ms = delay_ms;
        self
    }
}

impl StreamingProvider for ScriptedProvider {
    fn provider_label(&self) -> String {
        self.label.clone()
    }

    fn stream_turn(
        &self,
        _req: ProviderRequest,
    ) -> BoxProviderFuture<'_, Result<mpsc::Receiver<ProviderEvent>, TurnError>> {
        let chunks = self.chunks.clone();
        let delay_ms = self.per_chunk_delay_ms;
        Box::pin(async move {
            let (tx, rx) = mpsc::channel(64);
            tokio::spawn(async move {
                for (idx, chunk) in chunks.into_iter().enumerate() {
                    if delay_ms > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    }
                    let ev = ProviderEvent {
                        chunk,
                        received_at_ms: wall_now_ms(),
                        is_first_byte: idx == 0,
                    };
                    if tx.send(ev).await.is_err() {
                        break;
                    }
                }
            });
            Ok(rx)
        })
    }
}

/// Minimal HTTP/1.1 streaming SSE / NDJSON provider client over `tokio::net::TcpStream`.
#[derive(Clone, Debug)]
pub struct HttpSseProvider {
    url: String,
    host_port: String,
    path: String,
}

impl HttpSseProvider {
    pub fn parse(url: &str) -> Result<Self, TurnError> {
        let rest = url
            .strip_prefix("http://")
            .ok_or_else(|| TurnError::InvalidRequest("providerUrl must start with http://".to_owned()))?;
        let (host_port, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        if host_port.is_empty() {
            return Err(TurnError::InvalidRequest("providerUrl missing host".to_owned()));
        }
        Ok(Self {
            url: url.to_owned(),
            host_port: host_port.to_owned(),
            path: path.to_owned(),
        })
    }
}

impl StreamingProvider for HttpSseProvider {
    fn provider_label(&self) -> String {
        self.url.clone()
    }

    fn stream_turn(
        &self,
        req: ProviderRequest,
    ) -> BoxProviderFuture<'_, Result<mpsc::Receiver<ProviderEvent>, TurnError>> {
        let host_port = self.host_port.clone();
        let path = self.path.clone();
        Box::pin(async move {
            let mut stream = TcpStream::connect(&host_port)
                .await
                .map_err(|e| TurnError::Provider(format!("connect {host_port} failed: {e}")))?;
            let _ = stream.set_nodelay(true);
            let body = serde_json::to_vec(&req).map_err(|e| TurnError::Provider(e.to_string()))?;
            let http_req = format!(
                "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\nAccept: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            stream
                .write_all(http_req.as_bytes())
                .await
                .map_err(|e| TurnError::Provider(format!("write headers failed: {e}")))?;
            stream
                .write_all(&body)
                .await
                .map_err(|e| TurnError::Provider(format!("write body failed: {e}")))?;
            stream
                .flush()
                .await
                .map_err(|e| TurnError::Provider(format!("flush failed: {e}")))?;

            let (tx, rx) = mpsc::channel(128);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stream);
                let mut status_line = String::new();
                if reader.read_line(&mut status_line).await.is_err() {
                    return;
                }
                let status_ok = status_line.contains(" 200 ");
                let mut is_chunked = false;
                loop {
                    let mut hdr = String::new();
                    match reader.read_line(&mut hdr).await {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {
                            if hdr == "\r\n" || hdr == "\n" {
                                break;
                            }
                            let lower = hdr.to_ascii_lowercase();
                            if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
                                is_chunked = true;
                            }
                        }
                    }
                }
                if !status_ok {
                    let _ = tx
                        .send(ProviderEvent {
                            chunk: ProviderChunk::Error {
                                message: format!("provider returned non-200 status: {}", status_line.trim()),
                            },
                            received_at_ms: wall_now_ms(),
                            is_first_byte: true,
                        })
                        .await;
                    return;
                }

                let mut first_byte_seen = false;
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if is_chunked && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                                continue;
                            }
                            let payload = trimmed.strip_prefix("data:").map_or(trimmed, str::trim);
                            if payload.is_empty() || payload == "[DONE]" {
                                continue;
                            }
                            if let Ok(chunk) = serde_json::from_str::<ProviderChunk>(payload) {
                                let now = wall_now_ms();
                                let is_first = !first_byte_seen;
                                first_byte_seen = true;
                                if tx
                                    .send(ProviderEvent {
                                        chunk,
                                        received_at_ms: now,
                                        is_first_byte: is_first,
                                    })
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        }
                    }
                }
            });
            Ok(rx)
        })
    }
}

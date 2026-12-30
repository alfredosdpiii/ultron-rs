//! Ordered bidirectional binary-frame links, raw-deflate part compression, and loopback `/chord` WebSocket transport.

pub mod compression;
pub mod ws_adapter;

pub use compression::{
    Compression, Inflated, RawDeflateCompression, open_part_bytes, open_part_json, origin_part_text, origin_part_value,
};
pub use ws_adapter::{
    CHORD_SUBPROTOCOL, DEFAULT_WS_MAX_PAYLOAD, WsConfig, accept_ws_stream, connect_ws, upgrade_admitted_ws_stream,
    upgrade_admitted_ws_stream_with_protocol,
};

use roam_core::wire::{ChordFrame, WireCodecError, decode_frame, encode_frame};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Notify, mpsc};

/// Why a link closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkCloseReason {
    Local,
    Peer,
    PayloadTooLarge,
    TextFrameRejected,
    ProtocolError(String),
    Io(String),
}

/// Errors returned by link send, receive, upgrade, or framing operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkError {
    Closed,
    FrameTooLarge { len: usize, max: usize },
    Codec(WireCodecError),
    Protocol(String),
    Io(String),
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("link closed"),
            Self::FrameTooLarge { len, max } => write!(f, "frame length {len} exceeds max payload {max}"),
            Self::Codec(err) => write!(f, "wire codec error: {err}"),
            Self::Protocol(msg) => write!(f, "link protocol error: {msg}"),
            Self::Io(msg) => write!(f, "link I/O error: {msg}"),
        }
    }
}

impl std::error::Error for LinkError {}

/// Outbound half of an ordered binary-frame link.
#[derive(Clone)]
pub struct LinkSender {
    tx: mpsc::Sender<Vec<u8>>,
    closed: Arc<AtomicBool>,
    close_notify: Arc<Notify>,
    max_payload: usize,
}

impl LinkSender {
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire) || self.tx.is_closed()
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.close_notify.notify_waiters();
    }

    pub fn max_payload(&self) -> usize {
        self.max_payload
    }

    pub async fn send_bytes(&self, bytes: Vec<u8>) -> Result<(), LinkError> {
        if self.is_closed() {
            return Err(LinkError::Closed);
        }
        if bytes.len() > self.max_payload {
            return Err(LinkError::FrameTooLarge {
                len: bytes.len(),
                max: self.max_payload,
            });
        }
        self.tx.send(bytes).await.map_err(|_| LinkError::Closed)
    }

    /// Non-blocking enqueue for bounded subscriber backpressure checks; returns `Ok(false)` when full.
    pub fn try_send_bytes(&self, bytes: Vec<u8>) -> Result<bool, LinkError> {
        if self.is_closed() {
            return Err(LinkError::Closed);
        }
        if bytes.len() > self.max_payload {
            return Err(LinkError::FrameTooLarge {
                len: bytes.len(),
                max: self.max_payload,
            });
        }
        match self.tx.try_send(bytes) {
            Ok(()) => Ok(true),
            Err(mpsc::error::TrySendError::Full(_)) => Ok(false),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(LinkError::Closed),
        }
    }

    pub async fn send_frame(&self, frame: &ChordFrame) -> Result<(), LinkError> {
        let bytes = encode_frame(frame).map_err(LinkError::Codec)?;
        self.send_bytes(bytes).await
    }
}

/// Inbound half of an ordered binary-frame link.
pub struct LinkReceiver {
    rx: mpsc::Receiver<Vec<u8>>,
    closed: Arc<AtomicBool>,
    close_notify: Arc<Notify>,
    max_payload: usize,
}

impl LinkReceiver {
    pub async fn recv_bytes(&mut self) -> Option<Vec<u8>> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        tokio::select! {
            biased;
            () = self.close_notify.notified() => None,
            msg = self.rx.recv() => msg,
        }
    }

    pub async fn recv_frame(&mut self) -> Result<Option<ChordFrame>, LinkError> {
        let Some(bytes) = self.recv_bytes().await else {
            return Ok(None);
        };
        if bytes.len() > self.max_payload {
            return Err(LinkError::FrameTooLarge {
                len: bytes.len(),
                max: self.max_payload,
            });
        }
        decode_frame(&bytes).map(Some).map_err(LinkError::Codec)
    }

    pub fn close(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.close_notify.notify_waiters();
        self.rx.close();
    }
}

/// Ordered bidirectional binary-frame channel (in-memory or backed by loopback `/chord` WebSocket).
pub struct Link {
    sender: LinkSender,
    receiver: LinkReceiver,
}

impl Link {
    pub(crate) fn from_channels(
        tx: mpsc::Sender<Vec<u8>>,
        rx: mpsc::Receiver<Vec<u8>>,
        closed: Arc<AtomicBool>,
        close_notify: Arc<Notify>,
        max_payload: usize,
    ) -> Self {
        Self {
            sender: LinkSender {
                tx,
                closed: closed.clone(),
                close_notify: close_notify.clone(),
                max_payload,
            },
            receiver: LinkReceiver {
                rx,
                closed,
                close_notify,
                max_payload,
            },
        }
    }

    pub fn split(self) -> (LinkSender, LinkReceiver) {
        (self.sender, self.receiver)
    }

    pub fn sender(&self) -> LinkSender {
        self.sender.clone()
    }

    pub async fn send_bytes(&self, bytes: Vec<u8>) -> Result<(), LinkError> {
        self.sender.send_bytes(bytes).await
    }

    pub async fn send_frame(&self, frame: &ChordFrame) -> Result<(), LinkError> {
        self.sender.send_frame(frame).await
    }

    pub async fn recv_bytes(&mut self) -> Option<Vec<u8>> {
        self.receiver.recv_bytes().await
    }

    pub async fn recv_frame(&mut self) -> Result<Option<ChordFrame>, LinkError> {
        self.receiver.recv_frame().await
    }

    pub fn close(&mut self) {
        self.sender.close();
        self.receiver.close();
    }
}

/// Connected in-memory pair of ordered binary [`Link`]s with symmetric close semantics.
pub struct MemoryLinkPair;

impl MemoryLinkPair {
    pub fn pair(capacity: usize, max_payload: usize) -> (Link, Link) {
        let cap = capacity.max(1);
        let (tx_a, rx_b) = mpsc::channel(cap);
        let (tx_b, rx_a) = mpsc::channel(cap);
        let closed = Arc::new(AtomicBool::new(false));
        let close_notify = Arc::new(Notify::new());
        let left = Link::from_channels(tx_a, rx_a, closed.clone(), close_notify.clone(), max_payload);
        let right = Link::from_channels(tx_b, rx_b, closed, close_notify, max_payload);
        (left, right)
    }
}

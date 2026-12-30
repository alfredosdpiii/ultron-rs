//! Loopback `/chord` WebSocket sync server and Rust Chord v6 client adapter.

pub mod client;
pub mod ephemeral_bench;
pub mod harness;

pub use client::{ChordSyncClient, ClientEvent, DeliveredEvent, HoldRequest};
pub use ephemeral_bench::{BenchEphemeralConfig, bench_chord_ephemeral};
pub use harness::{BenchFanoutConfig, bench_chord_fanout, demo_room_contract, serve_chord_demo};

use crate::link::{LinkError, WsConfig, accept_ws_stream};
use crate::reactor::ChordReactor;
use std::net::SocketAddr;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Loopback `/chord` WebSocket server feeding each accepted connection into a [`ChordReactor`].
pub struct ChordWsServer {
    local_addr: SocketAddr,
    ws_path: String,
    reactor: ChordReactor,
    shutdown_tx: Option<oneshot::Sender<()>>,
    accept_task: JoinHandle<()>,
}

impl ChordWsServer {
    /// Bind a TCP listener at `addr` (use `127.0.0.1:0` for an ephemeral loopback port) and serve `/chord`.
    pub async fn bind(addr: SocketAddr, reactor: ChordReactor, ws_config: WsConfig) -> Result<Self, LinkError> {
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|err| LinkError::Io(err.to_string()))?;
        let local_addr = listener.local_addr().map_err(|err| LinkError::Io(err.to_string()))?;
        let ws_path = ws_config.path.clone();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let accept_task = tokio::spawn(run_accept_loop(listener, reactor.clone(), ws_config, shutdown_rx));
        Ok(Self {
            local_addr,
            ws_path,
            reactor,
            shutdown_tx: Some(shutdown_tx),
            accept_task,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn ws_url(&self) -> String {
        format!("ws://{}{}", self.local_addr, self.ws_path)
    }

    pub fn reactor(&self) -> &ChordReactor {
        &self.reactor
    }

    /// Stop accepting new connections and close all active reactor sessions.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(()); // receiver may already have exited if listener closed
        }
        self.reactor.shutdown_all();
        drop(self.accept_task.await);
    }
}

async fn run_accept_loop(
    listener: TcpListener,
    reactor: ChordReactor,
    ws_config: WsConfig,
    mut shutdown_rx: oneshot::Receiver<()>,
) {
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown_rx => break,
            accepted = listener.accept() => {
                let Ok((stream, _peer)) = accepted else {
                    break;
                };
                let cfg = ws_config.clone();
                let r = reactor.clone();
                tokio::spawn(async move {
                    if let Ok(link) = accept_ws_stream(stream, &cfg).await {
                        drop(r.spawn_session(link));
                    }
                });
            }
        }
    }
}

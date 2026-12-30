//! Local Unix-socket control loop and command dispatch helpers for `BootedServer`.

use crate::apply::{ApplyAuthority, ApplyEngine};
use crate::boot::ServerBootConfig;
use crate::config::{ConfigEnv, ConfigPublisher};
use crate::generation::GenerationManager;
use crate::identity::{IdentityStore, REDEEM_PATH, wall_now_ms};
use crate::lease::{InstanceLease, LeaseError, PeerAuthPolicy, SocketIdentity};
use crate::local::{LocalAnswer, LocalRequest, MAX_FRAME_BYTES, decode_request, encode_frame, read_bounded_line};
use crate::radius::{RadiusService, dispatch_radius_local_command};
use crate::sources::SourceManager;
use crate::workers::{WorkerSupervisor, handle_local_worker_command};
use rustix::fs::{lstat, unlink};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;

const MAX_CONCURRENT_LOCAL_CONNS: usize = 64;
const LOCAL_CONN_READ_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Clone)]
pub(crate) struct LocalLoopContext {
    pub(crate) auth: PeerAuthPolicy,
    pub(crate) status: Arc<RwLock<LocalAnswer>>,
    pub(crate) config_publisher: ConfigPublisher,
    pub(crate) generations: Arc<GenerationManager>,
    pub(crate) identity: Arc<IdentityStore>,
    pub(crate) backup: Arc<crate::backup::BackupService>,
    pub(crate) radius: Arc<RadiusService>,
    pub(crate) sources: SourceManager,
    pub(crate) workers: Arc<WorkerSupervisor>,
    pub(crate) apply_engine: Arc<std::sync::OnceLock<Arc<ApplyEngine>>>,
    pub(crate) stop_requested_tx: watch::Sender<bool>,
    pub(crate) pid: u32,
    pub(crate) epoch: u64,
}

pub(crate) fn build_config_publisher(config: &ServerBootConfig) -> ConfigPublisher {
    let env = config.config.clone().unwrap_or_else(|| {
        let uid = rustix::process::getuid().as_raw();
        let gid = rustix::process::getgid().as_raw();
        ConfigEnv::production(config.paths.data_dir.clone(), uid, gid, None)
    });
    ConfigPublisher::with_primary(env)
}

pub(crate) fn spawn_local_accept_loop(
    mut lease: InstanceLease,
    ctx: LocalLoopContext,
    mut local_shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let permits = Arc::new(Semaphore::new(MAX_CONCURRENT_LOCAL_CONNS));
        let mut in_flight: Vec<JoinHandle<()>> = Vec::new();
        loop {
            in_flight.retain(|h| !h.is_finished());
            tokio::select! {
                changed = local_shutdown_rx.changed() => {
                    if changed.is_err() || *local_shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = lease.accept_authenticated(&ctx.auth) => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                                drop(stream);
                                continue;
                            };
                            let conn_ctx = ctx.clone();
                            let handle = tokio::spawn(async move {
                                handle_local_connection(stream, conn_ctx).await;
                                drop(permit);
                            });
                            in_flight.push(handle);
                        }
                        Err(LeaseError::PeerRejected { .. }) => {}
                        Err(_) => {
                            if *local_shutdown_rx.borrow() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    }
                }
            }
        }

        let drain = async {
            for handle in in_flight {
                let _ = handle.await;
            }
        };
        let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, drain).await;
        let _ = lease.release();
    })
}

async fn write_local_answer(stream: &mut UnixStream, answer: &LocalAnswer) {
    if let Ok(bytes) = encode_frame(answer) {
        // Peer may have already closed the local socket; reply is best-effort.
        let _ = stream.write_all(&bytes).await;
        // Flush errors on a closed local peer socket are non-fatal.
        let _ = stream.flush().await;
    }
}

fn generation_result_answer(result: Result<serde_json::Value, roam_core::plugin::FacetError>) -> LocalAnswer {
    result.map_or_else(
        |err| LocalAnswer::Error {
            code: err.error_code().to_owned(),
            message: err.to_string(),
        },
        |value| LocalAnswer::Answer { value },
    )
}

impl LocalLoopContext {
    pub(crate) async fn dispatch_command(&self, name: &str, args: Option<&serde_json::Value>) -> LocalAnswer {
        let ctx = self;
        match name {
            "ping" => LocalAnswer::Answer {
                value: json!({ "ok": true, "pid": ctx.pid, "epoch": ctx.epoch }),
            },
            "config" | "config-check" => ctx.config_publisher.answer_local_command(name == "config-check").await,
            "offers.list" => LocalAnswer::Answer {
                value: ctx.generations.offers_list_payload(),
            },
            "offers.call" => generation_result_answer(ctx.generations.handle_local_offer_call(args)),
            "apply.plan" => generation_result_answer(ctx.generations.handle_local_apply_plan(args)),
            "apply" => handle_local_apply(ctx).await,
            "restart" => handle_local_restart(ctx, args),
            "control.status" => handle_local_control_status(ctx),
            "owner-link" => handle_local_owner_link(ctx, args),
            cmd if cmd.starts_with("backup.") => crate::backup::dispatch_backup_local_command(&ctx.backup, cmd, args),
            cmd if cmd.starts_with("radius.") => dispatch_radius_local_command(&ctx.radius, cmd, args),
            cmd if cmd.starts_with("plugin.") => ctx.sources.handle_local_command(cmd, args).await,
            cmd if cmd.starts_with("workers.") => handle_local_worker_command(&ctx.workers, cmd, args).await,
            "stop" => {
                let stopping = LocalAnswer::Stopping {
                    pid: ctx.pid,
                    epoch: ctx.epoch,
                };
                if let Ok(mut guard) = ctx.status.write() {
                    *guard = stopping.clone();
                }
                // Receiver may already be exiting; shutdown is idempotent.
                let _ = ctx.stop_requested_tx.send(true);
                stopping
            }
            other => LocalAnswer::Error {
                code: "unknown_command".to_owned(),
                message: format!("unknown local command `{other}`"),
            },
        }
    }
}

async fn handle_local_connection(mut stream: UnixStream, ctx: LocalLoopContext) {
    let line =
        match tokio::time::timeout(LOCAL_CONN_READ_TIMEOUT, read_bounded_line(&mut stream, MAX_FRAME_BYTES)).await {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) | Err(_) => return,
            Ok(Err(err)) => {
                let reply = LocalAnswer::Error {
                    code: "invalid_frame".to_owned(),
                    message: err.to_string(),
                };
                write_local_answer(&mut stream, &reply).await;
                return;
            }
        };

    let answer = match decode_request(&line) {
        Ok(LocalRequest::Status) => ctx.status.read().map_or(LocalAnswer::Stopped, |guard| guard.clone()),
        Ok(LocalRequest::Command { name, args }) => ctx.dispatch_command(&name, args.as_ref()).await,
        Err(err) => LocalAnswer::Error {
            code: "invalid_request".to_owned(),
            message: err.to_string(),
        },
    };

    write_local_answer(&mut stream, &answer).await;
}

async fn handle_local_apply(ctx: &LocalLoopContext) -> LocalAnswer {
    let Some(engine) = ctx.apply_engine.get() else {
        return LocalAnswer::Error {
            code: "not_ready".to_owned(),
            message: "apply engine is still initializing".to_owned(),
        };
    };
    let authority = ApplyAuthority::Owner {
        person_id: "local-owner".to_owned(),
    };
    match engine.apply_from_disk(&authority).await {
        Ok(outcome) => match serde_json::to_value(&outcome) {
            Ok(value) => LocalAnswer::Answer { value },
            Err(err) => LocalAnswer::Error {
                code: "internal".to_owned(),
                message: format!("serialize apply outcome failed: {err}"),
            },
        },
        Err(err) => LocalAnswer::Error {
            code: err.code_str().to_owned(),
            message: err.to_string(),
        },
    }
}

fn handle_local_restart(ctx: &LocalLoopContext, args: Option<&serde_json::Value>) -> LocalAnswer {
    let Some(engine) = ctx.apply_engine.get() else {
        return LocalAnswer::Error {
            code: "not_ready".to_owned(),
            message: "apply engine is still initializing".to_owned(),
        };
    };
    let reason = args
        .and_then(|v| v.get("reason"))
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);
    let authority = ApplyAuthority::Owner {
        person_id: "local-owner".to_owned(),
    };
    match engine.request_restart(&authority, reason) {
        Ok(record) => match serde_json::to_value(&record) {
            Ok(value) => LocalAnswer::Answer { value },
            Err(err) => LocalAnswer::Error {
                code: "internal".to_owned(),
                message: format!("serialize restart record failed: {err}"),
            },
        },
        Err(err) => LocalAnswer::Error {
            code: err.code_str().to_owned(),
            message: err.to_string(),
        },
    }
}

fn handle_local_control_status(ctx: &LocalLoopContext) -> LocalAnswer {
    let Some(engine) = ctx.apply_engine.get() else {
        return LocalAnswer::Error {
            code: "not_ready".to_owned(),
            message: "apply engine is still initializing".to_owned(),
        };
    };
    match serde_json::to_value(engine.diagnostics()) {
        Ok(value) => LocalAnswer::Answer { value },
        Err(err) => LocalAnswer::Error {
            code: "internal".to_owned(),
            message: format!("serialize control status failed: {err}"),
        },
    }
}

fn handle_local_owner_link(ctx: &LocalLoopContext, args: Option<&serde_json::Value>) -> LocalAnswer {
    let public_host = args
        .and_then(|v| v.get("publicHost"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (host, port) = match ctx.status.read() {
        Ok(guard) => match &*guard {
            LocalAnswer::Running { host, port, .. } => (host.clone(), *port),
            _ => {
                return LocalAnswer::Error {
                    code: "not_running".to_owned(),
                    message: "server is not running yet".to_owned(),
                };
            }
        },
        Err(_) => {
            return LocalAnswer::Error {
                code: "internal".to_owned(),
                message: "status lock poisoned".to_owned(),
            };
        }
    };
    let now_ms = wall_now_ms();
    match ctx.identity.mint_owner_link(now_ms) {
        Ok((link_id, token, expires_at_ms)) => {
            let origin = if let Some(pub_host) = public_host {
                format!("https://{pub_host}")
            } else {
                let connect_host = if host == "0.0.0.0" || host == "::" {
                    "127.0.0.1"
                } else {
                    host.as_str()
                };
                format!("http://{connect_host}:{port}")
            };
            let url = format!("{origin}{REDEEM_PATH}#token={token}");
            LocalAnswer::Answer {
                value: json!({
                    "linkId": link_id,
                    "url": url,
                    "expiresAtMs": expires_at_ms,
                }),
            }
        }
        Err(err) => LocalAnswer::Error {
            code: "owner_link_failed".to_owned(),
            message: err.to_string(),
        },
    }
}

pub(crate) fn unlink_socket_if_same_inode(socket_path: &Path, expected: SocketIdentity) {
    let Ok(st) = lstat(socket_path) else {
        return;
    };
    if st.st_dev == expected.dev && st.st_ino == expected.ino {
        let _ = unlink(socket_path);
    }
}

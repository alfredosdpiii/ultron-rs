//! One server generation's protocol endpoint (packages/server server.ts + session-router.ts, with the server
//! services of experimental/services/server.ts): connections over the generation's Unix socket, the handshake,
//! server-scoped services (session directory, management, presentation plugins), session attachments routed to
//! session workers, and per-subscription state encoding.

use crate::json_ext::JsonExt;
use crate::catalog::{self, Meta};
use crate::chord::{Call, Endpoint, Provider, Publish, Service, ServiceError, ServiceResult, State, WireEncoder};
use crate::chord::{subscribe_id, unsubscribe_id};
use crate::routes::Routes;
use crate::workers::{Handle, Manager};
use protocol::json::{to_cbor, to_json};
use protocol::{
    ClientMessage, ClientMessageDecoder, MAX_SERVER_FRAME_LENGTH, PROTOCOL_VERSION, ProtocolError, RpcTarget,
    ServerMessage, SessionTarget, encode_server_message, is_supported_protocol_version,
};
use ultron_json::JsonValue as Value;
use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

pub const INTERNAL_SERVER_ERROR_MESSAGE: &str = "Internal server error";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(5_000);

enum Subscription {
    /// Updates published before the subscribe response was sent.
    Pending(Vec<Value>),
    Ready(WireEncoder),
}

pub struct Conn {
    id: u64,
    stream: Mutex<UnixStream>,
    subscriptions: Mutex<HashMap<String, Subscription>>,
    /// The subscriptions made on the session attachment (dropped with it).
    session_subscriptions: Mutex<HashSet<String>>,
    services: Mutex<Option<Arc<Endpoint>>>,
    closed: AtomicBool,
    /// Requests not answered yet, by request id (server.ts `activeRequests`): a `cancel` finds them here.
    active: Mutex<HashMap<String, Active>>,
    next_request: AtomicU64,
    /// The plugin package paths `ultron.presentation-plugins.prepareSession` selected for this client (`reload` rebuilds
    /// them); `None` until it prepared a session.
    prepared_plugins: Mutex<Option<Vec<String>>>,
    /// The server log, where a message too large to send is recorded before the connection closes.
    log_path: std::path::PathBuf,
}

/// One request in flight on a connection.
struct Active {
    target: RpcTarget,
    /// Tells this request apart from a later one reusing its id.
    generation: u64,
    /// The worker operation a session call became ([`Manager::cancel_operation`]).
    operation: Option<String>,
    cancelled: bool,
}

impl Conn {
    fn send(&self, message: &ServerMessage) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        let frame = match encode_server_message(message, MAX_SERVER_FRAME_LENGTH) {
            Ok(frame) => frame,
            Err(error) => {
                crate::server::record_error(&self.log_path, "[ultron server error]", &error.0);
                self.close();
                return false;
            }
        };
        let written = self
            .stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .write_all(&frame);
        if written.is_err() {
            self.close();
            return false;
        }
        true
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self
            .stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shutdown(std::net::Shutdown::Both);
    }

    fn active(&self) -> MutexGuard<'_, HashMap<String, Active>> {
        self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn subscriptions(&self) -> MutexGuard<'_, HashMap<String, Subscription>> {
        self.subscriptions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Deliver one plain update to a subscription: buffered until its response, encoded after.
    fn publish(&self, subscription: &str, update: Value) {
        let mut subscriptions = self.subscriptions();
        match subscriptions.get_mut(subscription) {
            Some(Subscription::Pending(buffer)) => buffer.push(update),
            Some(Subscription::Ready(encoder)) => {
                if let Ok(update) = encoder.encode_update(&update) {
                    self.send(&ServerMessage::ServiceUpdate {
                        subscription_id: subscription.to_string(),
                        update: to_cbor(&update),
                    });
                }
            }
            None => {}
        }
    }

    fn publisher(self: &Arc<Self>) -> Publish {
        let conn = Arc::downgrade(self);
        Arc::new(move |subscription: &str, update: Value| {
            if let Some(conn) = conn.upgrade() {
                conn.publish(subscription, update);
            }
        })
    }
}

struct Hosted {
    handle: Handle,
    attachments: HashSet<u64>,
}

struct Attachment {
    id: String,
    session_id: String,
    handle: Handle,
}

#[derive(Default)]
struct Router {
    hosted: HashMap<String, Hosted>,
    /// Each connection's attachment, or the session it waits to be re-attached to while its worker restarts.
    routes: Routes<Attachment>,
}

/// How long clients wait for a crashed worker to come back before they are detached.
const RESTART_WAIT: Duration = Duration::from_secs(120);

/// The shared state of one generation's endpoint.
pub struct Hub {
    me: std::sync::OnceLock<std::sync::Weak<Hub>>,
    pub server_id: String,
    pub session_dir: PathBuf,
    pub cwd: String,
    pub manager: Arc<Manager>,
    conns: Mutex<HashMap<u64, Arc<Conn>>>,
    router: Mutex<Router>,
    /// Notified when a hosted session is dropped from the router.
    unhosted: std::sync::Condvar,
    directory: Arc<State>,
    revision: Mutex<i64>,
    /// Serializes session management (`mutationTail`).
    mutations: Mutex<()>,
    next_conn: AtomicU64,
    closing: AtomicBool,
    on_connections: Box<dyn Fn(usize) + Send + Sync>,
    pub log_path: PathBuf,
}

fn coded(code: &str, message: &str) -> ServiceError {
    ServiceError::coded(code, message)
}

impl Hub {
    pub fn new(
        server_id: String,
        session_dir: PathBuf,
        manager: Arc<Manager>,
        log_path: PathBuf,
        on_connections: Box<dyn Fn(usize) + Send + Sync>,
    ) -> Arc<Hub> {
        let cwd = std::env::current_dir().map_or_else(|_| String::new(), |d| d.display().to_string());
        let mut sessions = catalog::list(&session_dir);
        sessions.sort_by(|a, b| a.id.cmp(&b.id).then(a.created_at.cmp(&b.created_at)));
        let sessions: Vec<Value> = sessions.iter().map(|m| m.summary(&server_id)).collect();
        let hub = Arc::new(Hub {
            me: std::sync::OnceLock::new(),
            server_id,
            session_dir,
            cwd,
            manager,
            conns: Mutex::new(HashMap::new()),
            router: Mutex::new(Router::default()),
            unhosted: std::sync::Condvar::new(),
            directory: State::new(json!({"revision": 1, "sessions": sessions})),
            revision: Mutex::new(1),
            mutations: Mutex::new(()),
            next_conn: AtomicU64::new(1),
            closing: AtomicBool::new(false),
            on_connections,
            log_path,
        });
        let _ = hub.me.set(Arc::downgrade(&hub));
        hub
    }

    fn me(&self) -> std::sync::Weak<Hub> {
        self.me.get().cloned().unwrap_or_default()
    }

    fn router(&self) -> MutexGuard<'_, Router> {
        self.router.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn list(&self) -> Vec<Meta> {
        let mut sessions = catalog::list(&self.session_dir);
        for meta in self.manager.tracked_sessions() {
            if !sessions.iter().any(|m| m.path == meta.path) {
                sessions.push(meta);
            }
        }
        sessions
    }

    fn summaries(&self) -> Vec<Value> {
        let mut sessions = self.list();
        sessions.sort_by(|a, b| a.id.cmp(&b.id).then(a.created_at.cmp(&b.created_at)));
        sessions.iter().map(|m| m.summary(&self.server_id)).collect()
    }

    /// `refreshNow`: republish the session directory under the next revision.
    pub fn refresh(&self) {
        let sessions = self.summaries();
        let revision = {
            let mut revision = self.revision.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *revision += 1;
            *revision
        };
        self.directory.change(|state| {
            state.set("revision", json!(revision));
            state.set("sessions", Value::Array(sessions));
        });
    }

    fn resolve(&self, session_id: &str) -> Result<Meta, ServiceError> {
        catalog::resolve(&self.session_dir, session_id, &self.manager.tracked_sessions())
    }

    pub fn log(&self, label: &str, message: &str) {
        crate::server::record_error(&self.log_path, label, message);
    }

    fn attach_client_with_retry(
        &self,
        session_id: &str,
        options: Option<&Value>,
        handle: Handle,
    ) -> Result<(Handle, String), ServiceError> {
        match self.manager.attach_client(&handle) {
            Ok(attachment) => Ok((handle, attachment)),
            Err(error) if error.code.as_deref() == Some(protocol::names::WORKER_RETIRING_CODE) => {
                self.wait_worker_gone(session_id, &handle);
                let handle = self.acquire(session_id, options)?;
                let attachment = self.manager.attach_client(&handle)?;
                Ok((handle, attachment))
            }
            Err(error) => Err(error),
        }
    }

    fn record_attachment(
        &self,
        conn: &Arc<Conn>,
        session_id: &str,
        handle: Handle,
        attachment: String,
    ) -> Result<String, ServiceError> {
        let mut router = self.router();
        match router.hosted.get_mut(session_id) {
            Some(hosted) if !conn.closed.load(Ordering::SeqCst) => {
                hosted.attachments.insert(conn.id);
            }
            _ => {
                drop(router);
                self.manager.release_attachment(&handle, &attachment);
                return Err(coded("server_draining", "Server is draining"));
            }
        }
        router.routes.attach(
            conn.id,
            session_id,
            Attachment {
                id: attachment.clone(),
                session_id: session_id.to_string(),
                handle,
            },
        );
        Ok(attachment)
    }

    /// Attach `conn` to `session_id`; `options` are the client's own session options (see
    /// [`crate::workers::WorkerModel::session_options`]).
    fn attach(&self, conn: &Arc<Conn>, session_id: &str, options: Option<&Value>) -> Result<(), ServiceError> {
        if self.closing.load(Ordering::SeqCst) || conn.closed.load(Ordering::SeqCst) {
            return Err(coded("server_draining", "Server is draining"));
        }
        if self.router().routes.attached(conn.id, session_id).is_some() {
            return Ok(());
        }
        let handle = self.acquire(session_id, options)?;
        let previous = self.router().routes.begin_attach(conn.id, session_id);
        if let Some(previous) = previous {
            self.release(conn.id, previous, false);
        }
        let (handle, attachment) = self.attach_client_with_retry(session_id, options, handle)?;
        let attachment = self.record_attachment(conn, session_id, handle, attachment)?;
        conn.send(&ServerMessage::Attachment {
            attachment: Some(SessionTarget {
                server_id: self.server_id.clone(),
                session_id: session_id.to_string(),
                attachment_id: attachment,
            }),
        });
        Ok(())
    }

    fn acquire(&self, session_id: &str, options: Option<&Value>) -> Result<Handle, ServiceError> {
        let hosted = self.router().hosted.get(session_id).map(|h| h.handle.clone());
        if let Some(handle) = hosted {
            self.manager.check_session_options(&handle.path, session_id, options)?;
            return Ok(handle);
        }
        let meta = self.resolve(session_id)?;
        let handle = self.manager.open_session_with(&meta, options)?;
        let mut router = self.router();
        if let Some(hosted) = router.hosted.get(session_id) {
            return Ok(hosted.handle.clone());
        }
        router.hosted.insert(
            meta.id.clone(),
            Hosted {
                handle: handle.clone(),
                attachments: HashSet::new(),
            },
        );
        drop(router);
        let hub = self.me();
        let (id, path, terminated) = (meta.id.clone(), meta.path, handle.terminated.clone());
        terminated.on_resolve(Box::new(move |error| {
            if let Some(hub) = hub.upgrade() {
                std::thread::spawn(move || hub.invalidate(&id, &path, error));
            }
        }));
        Ok(handle)
    }

    /// One session service call made by the server itself (a fired schedule, crate::prompt_schedules): the session's
    /// worker is started or adopted as for a client, attached for the call and released after it. Clients attached
    /// to the session see what the call starts live.
    pub fn session_call(&self, session_id: &str, call: Value) -> ServiceResult {
        if self.closing.load(Ordering::SeqCst) {
            return Err(coded("server_draining", "Server is draining"));
        }
        let mut handle = self.serialized(|| self.acquire(session_id, None))?;
        let attachment = match self.manager.attach_client(&handle) {
            Ok(attachment) => attachment,
            Err(_) => {
                self.wait_worker_gone(session_id, &handle);
                handle = self.serialized(|| self.acquire(session_id, None))?;
                self.manager.attach_client(&handle)?
            }
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let publish: Publish = Arc::new(|_: &str, _: Value| {});
        self.manager.invoke(
            &handle,
            &attachment,
            call,
            publish,
            Box::new(move |result| {
                let _ = tx.send(result);
            }),
        );
        let result = rx
            .recv_timeout(Duration::from_secs(600))
            .unwrap_or_else(|_| Err(ServiceError::internal("Session worker did not answer")));
        self.manager.release_attachment(&handle, &attachment);
        result
    }

    /// Wait (bounded) until `handle`'s worker ended and the hub dropped its entry for `session_id`, so the next
    /// [`Hub::acquire`] starts a new worker.
    fn wait_worker_gone(&self, session_id: &str, handle: &Handle) {
        let (gone, ended) = std::sync::mpsc::channel();
        handle.terminated.on_resolve(Box::new(move |_| {
            let _ = gone.send(());
        }));
        let _ = ended.recv_timeout(Duration::from_secs(30));
        let router = self.router();
        let _ = self
            .unhosted
            .wait_timeout_while(router, Duration::from_secs(30), |router| {
                router
                    .hosted
                    .get(session_id)
                    .is_some_and(|h| Arc::ptr_eq(&h.handle.terminated, &handle.terminated))
            });
    }

    /// The worker ended: drop the hosted session and its attachments (clients see `attachment: null`). When the
    /// worker manager restarts it, the clients are re-attached to the new worker (a new attachment ID; session
    /// calls in between fail with `session_reconnecting`).
    fn invalidate(&self, session_id: &str, path: &PathBuf, error: Option<String>) {
        let restarting = error.is_some() && self.manager.restart_pending(path);
        let attachments: Vec<(u64, Attachment)> = {
            let mut router = self.router();
            let Some(hosted) = router.hosted.remove(session_id) else {
                return;
            };
            self.unhosted.notify_all();
            hosted
                .attachments
                .iter()
                .filter_map(|c| router.routes.invalidate(*c, session_id, restarting).map(|a| (*c, a)))
                .collect()
        };
        let conns: Vec<u64> = attachments.iter().map(|(c, _)| *c).collect();
        for (conn, attachment) in attachments {
            self.release(conn, attachment, true);
        }
        if let Some(error) = error {
            self.log("[ultron server error]", &error);
        }
        if restarting {
            self.reattach(session_id, path, conns);
        }
    }

    /// Re-attach `conns` to `session_id` once its restarted worker is back (or detach them if it is not). A connection
    /// that attached elsewhere or detached meanwhile stays where it is.
    fn reattach(&self, session_id: &str, path: &PathBuf, conns: Vec<u64>) {
        let back = self.manager.wait_restart(path, RESTART_WAIT).is_some();
        for id in conns {
            let conn = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&id)
                .cloned();
            if let Some(conn) = conn.filter(|_| back) {
                let _ = self.serialized(|| {
                    if self.router().routes.reconnecting(id, session_id) {
                        self.attach(&conn, session_id, None)
                    } else {
                        Ok(())
                    }
                });
            }
            self.router().routes.end_reconnect(id, session_id);
        }
    }

    fn release(&self, conn_id: u64, attachment: Attachment, publish: bool) {
        self.manager.release_attachment(&attachment.handle, &attachment.id);
        if let Some(hosted) = self.router().hosted.get_mut(&attachment.session_id) {
            hosted.attachments.remove(&conn_id);
        }
        let conn = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&conn_id)
            .cloned();
        if let Some(conn) = conn {
            let ended: Vec<String> = conn
                .session_subscriptions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .drain()
                .collect();
            let mut subscriptions = conn.subscriptions();
            for subscription in ended {
                subscriptions.remove(&subscription);
            }
            drop(subscriptions);
            if publish {
                conn.send(&ServerMessage::Attachment { attachment: None });
            }
        }
    }

    fn detach(&self, conn: &Arc<Conn>) {
        let attachment = self.router().routes.remove(conn.id);
        if let Some(attachment) = attachment {
            self.release(conn.id, attachment, true);
        }
    }

    /// Release every attachment and handle of a session before its file is deleted.
    fn remove_session(&self, session_id: &str) {
        let (hosted, attachments) = {
            let mut router = self.router();
            let Some(hosted) = router.hosted.remove(session_id) else {
                return;
            };
            self.unhosted.notify_all();
            let attachments: Vec<(u64, Attachment)> = hosted
                .attachments
                .iter()
                .filter_map(|c| router.routes.invalidate(*c, session_id, false).map(|a| (*c, a)))
                .collect();
            (hosted, attachments)
        };
        for (conn, attachment) in attachments {
            self.release(conn, attachment, true);
        }
        self.manager.close_session(&hosted.handle);
    }

    fn serialized<T>(&self, operation: impl FnOnce() -> T) -> T {
        let _guard = self.mutations.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        operation()
    }

    fn create(&self, options: &Value) -> ServiceResult {
        let id = options.at("id").as_str().map(str::to_string);
        let name = options.at("name").as_str();
        let created = match options.at("forkFromSessionId").as_str() {
            Some(source) => {
                let source = self.resolve(source)?;
                let path = catalog::ForkPath::from_json(options.at("forkPath"));
                catalog::fork(&self.session_dir, &source, id, name, &path)?
            }
            None => catalog::create(&self.session_dir, &self.cwd, id, name)?,
        };
        self.refresh();
        let mut summary = created.summary(&self.server_id);
        summary.set("sessionFile", json!(created.path.display().to_string()));
        Ok(Some(summary))
    }

    fn describe(&self, cwd: Option<&str>) -> ServiceResult {
        let wanted = cwd.map(|c| config::paths::normalize(std::path::Path::new(c)));
        let listings: Vec<Value> = self
            .list()
            .into_iter()
            .filter(|m| {
                wanted
                    .as_ref()
                    .is_none_or(|w| config::paths::normalize(std::path::Path::new(&m.cwd)) == *w)
            })
            .map(|m| {
                let details = catalog::details(&m);
                let mut listing = m.summary(&self.server_id);
                listing.set("cwd", json!(m.cwd));
                listing.set("sessionFile", json!(m.path.display().to_string()));
                listing.set("name", json!(details.name));
                listing.set("firstMessage", json!(details.first_message));
                listing.set("allMessagesText", json!(details.all_messages_text));
                listing.set("messageCount", json!(details.message_count));
                listing.set("parentSessionId", json!(m.parent_session_id));
                listing
            })
            .collect();
        Ok(Some(Value::Array(listings)))
    }

    /// `importPi`: the client sends the Pi file's text (it may live on another machine); it is imported into this
    /// server's session store. A session imported before is answered as `alreadyImported`, nothing written.
    fn import_pi(&self, content: &str) -> ServiceResult {
        let directory = config::paths::private_temp_dir(&jsrt::fs::temp_dir(), "ultron-pi-import-")
            .map_err(|e| ServiceError::internal(format!("Pi import directory: {e}")))?;
        let source = directory.join("session.jsonl");
        let written = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&source)
                .and_then(|mut file| file.write_all(content.as_bytes()))
        };
        let imported = written
            .map_err(|e| e.to_string())
            .map(|()| session_core::migration::import_pi_session(&source, &self.session_dir));
        let _ = std::fs::remove_dir_all(&directory);
        let (session_id, already, count) = match imported.map_err(ServiceError::internal)? {
            Ok(result) => (result.session_id, false, result.imported),
            Err(session_core::migration::ImportError::AlreadyImported { session_id, .. }) => (session_id, true, 0),
            Err(error) => return Err(ServiceError::internal(error.to_string())),
        };
        self.refresh();
        let meta = self.resolve(&session_id)?;
        Ok(Some(json!({
            "session": meta.summary(&self.server_id),
            "alreadyImported": already,
            "imported": count,
        })))
    }

    fn upgrade_hub(weak: &std::sync::Weak<Hub>) -> Result<Arc<Hub>, ServiceError> {
        weak.upgrade().ok_or_else(|| ServiceError::internal("Server is closed"))
    }

    fn upgrade_conn(weak: &std::sync::Weak<Conn>) -> Result<Arc<Conn>, ServiceError> {
        weak.upgrade()
            .ok_or_else(|| ServiceError::internal("Connection is closed"))
    }

    fn remove_session_entry(&self, id: &str) -> ServiceResult {
        self.serialized(|| {
            self.remove_session(id);
            let meta = self.resolve(id)?;
            self.manager.stop_session(&meta);
            catalog::remove(&meta)?;
            self.refresh();
            Ok(None)
        })
    }

    fn rename_session_entry(&self, id: &str, name: &str) -> ServiceResult {
        self.serialized(|| {
            let meta = self.resolve(id)?;
            if self.manager.worker_pids().contains_key(&meta.id) {
                return Err(ServiceError::coded(
                    "service_invalid_value",
                    format!("Session {id} is open in a worker"),
                ));
            }
            catalog::rename(&meta.path, name)?;
            self.refresh();
            Ok(None)
        })
    }

    fn cmd_attach(hub: &std::sync::Weak<Hub>, conn: &std::sync::Weak<Conn>, args: &[Value]) -> ServiceResult {
        let (hub, conn) = (Self::upgrade_hub(hub)?, Self::upgrade_conn(conn)?);
        let id = args.first().and_then(Value::as_str).unwrap_or_default().to_string();
        let options = args.get(1).filter(|o| o.is_object());
        hub.serialized(|| hub.attach(&conn, &id, options)).map(|()| None)
    }

    fn cmd_detach(hub: &std::sync::Weak<Hub>, conn: &std::sync::Weak<Conn>) -> ServiceResult {
        let (hub, conn) = (Self::upgrade_hub(hub)?, Self::upgrade_conn(conn)?);
        hub.serialized(|| hub.detach(&conn));
        Ok(None)
    }

    fn management_service(&self, conn: &Arc<Conn>) -> Service {
        let (h1, h2, h3, h4, h5, h6, h7) = (
            self.me(),
            self.me(),
            self.me(),
            self.me(),
            self.me(),
            self.me(),
            self.me(),
        );
        let (c1, c2) = (Arc::downgrade(conn), Arc::downgrade(conn));
        Service::new(protocol::names::SESSION_MANAGEMENT)
            .method("attach", move |args| Self::cmd_attach(&h1, &c1, &args))
            .method("create", move |args| {
                let hub = Self::upgrade_hub(&h2)?;
                hub.serialized(|| hub.create(args.first().unwrap_or(&Value::Null)))
            })
            .method("describe", move |args| {
                Self::upgrade_hub(&h3)?.describe(args.first().and_then(|o| o.at("cwd").as_str()))
            })
            .method("detach", move |_| Self::cmd_detach(&h4, &c2))
            .method("importPi", move |args| {
                let hub = Self::upgrade_hub(&h5)?;
                let content = args.first().and_then(|s| s.at("content").as_str()).unwrap_or_default();
                hub.serialized(|| hub.import_pi(content))
            })
            .method("remove", move |args| {
                let id = args.first().and_then(Value::as_str).unwrap_or_default();
                Self::upgrade_hub(&h6)?.remove_session_entry(id)
            })
            .method("rename", move |args| {
                let id = args.first().and_then(Value::as_str).unwrap_or_default();
                let name = args.get(1).and_then(Value::as_str).unwrap_or_default();
                Self::upgrade_hub(&h7)?.rename_session_entry(id, name)
            })
    }

    fn plugins_service(&self, conn: &Arc<Conn>) -> Service {
        let (h1, h2) = (self.me(), self.me());
        let (c1, c2) = (Arc::downgrade(conn), Arc::downgrade(conn));
        Service::new(protocol::names::PRESENTATION_PLUGINS)
            .method("prepareSession", move |args| {
                let (hub, conn) = (Self::upgrade_hub(&h1)?, Self::upgrade_conn(&c1)?);
                let request = args.first().unwrap_or(&Value::Null);
                let id = request.at("sessionId").as_str().unwrap_or_default();
                hub.serialized(|| {
                    hub.resolve(id)?;
                    let paths: Vec<String> = request.at("packagePaths")
                        .as_array()
                        .map_or_else(Vec::new, |p| p.iter().filter_map(Value::as_str).map(str::to_string).collect());
                    *jsrt::sync::lock(&conn.prepared_plugins) = Some(paths);
                    Ok(Some(presentation_facet_data()))
                })
            })
            .method("reload", move |_| {
                let (hub, conn) = (Self::upgrade_hub(&h2)?, Self::upgrade_conn(&c2)?);
                hub.serialized(|| {
                    if jsrt::sync::lock(&conn.prepared_plugins).is_none() {
                        return Err(ServiceError::internal("No Session plugin selection is prepared"));
                    }
                    Ok(Some(presentation_facet_data()))
                })
            })
    }

    fn server_services(&self, conn: &Arc<Conn>) -> Provider {
        let directory = Service::new(protocol::names::SESSION_DIRECTORY).state("state", self.directory.clone());
        Provider {
            services: vec![
                directory,
                self.management_service(conn),
                self.plugins_service(conn),
                crate::prompt_schedules::server_service(self.me()),
                crate::session_inbox::server_service(self.me()),
            ],
        }
    }

    fn connection_count_changed(&self) {
        let count = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        (self.on_connections)(count);
    }

    /// Serve connections from `listener` until the hub closes.
    pub fn serve(self: &Arc<Self>, listener: UnixListener) {
        let hub = self.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if hub.closing.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let hub = hub.clone();
                std::thread::spawn(move || hub.connection(stream));
            }
        });
    }

    fn connection(self: Arc<Self>, stream: UnixStream) {
        let Ok(write) = stream.try_clone() else { return };
        let conn = Arc::new(Conn {
            id: self.next_conn.fetch_add(1, Ordering::SeqCst),
            stream: Mutex::new(write),
            subscriptions: Mutex::new(HashMap::new()),
            session_subscriptions: Mutex::new(HashSet::new()),
            services: Mutex::new(None),
            closed: AtomicBool::new(false),
            active: Mutex::new(HashMap::new()),
            next_request: AtomicU64::new(1),
            prepared_plugins: Mutex::new(None),
            log_path: self.log_path.clone(),
        });
        self.conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(conn.id, conn.clone());
        self.connection_count_changed();
        self.read_loop(&conn, stream);
        conn.close();
        let attachment = self.router().routes.remove(conn.id);
        if let Some(attachment) = attachment {
            let hub = self.clone();
            let id = conn.id;
            std::thread::spawn(move || hub.release(id, attachment, false));
        }
        if let Some(endpoint) = conn
            .services
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            endpoint.dispose();
        }
        let operations: Vec<String> = conn.active().drain().filter_map(|(_, a)| a.operation).collect();
        for operation in operations {
            self.manager.cancel_operation(&operation);
        }
        self.conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&conn.id);
        self.connection_count_changed();
    }

    fn fail(&self, conn: &Conn, code: &str, message: String) {
        let error = ServerMessage::HelloError {
            error: ProtocolError::new(code, message),
        };
        conn.send(&error);
        conn.close();
    }

    fn handle_hello(&self, conn: &Arc<Conn>, version: i64, stream: &UnixStream) -> bool {
        if !is_supported_protocol_version(version) {
            let message = format!("Unsupported protocol version {version}; expected {PROTOCOL_VERSION}");
            self.fail(conn, "version", message);
            return false;
        }
        let provider = Arc::new(self.server_services(conn));
        *jsrt::sync::lock(&conn.services) = Some(Arc::new(Endpoint::new(provider)));
        if !conn.send(&ServerMessage::Hello {
            version: PROTOCOL_VERSION,
            server_id: self.server_id.clone(),
        }) {
            return false;
        }
        let _ = stream.set_read_timeout(None);
        true
    }

    fn dispatch_client_message(
        self: &Arc<Self>,
        conn: &Arc<Conn>,
        ready: &mut bool,
        stream: &UnixStream,
        message: ClientMessage,
    ) -> bool {
        match (*ready, message) {
            (false, ClientMessage::Hello { version }) => {
                if !self.handle_hello(conn, version, stream) {
                    return false;
                }
                *ready = true;
            }
            (false, _) => {
                self.fail(conn, "invalid_request", "The first client message must be hello".into());
                return false;
            }
            (true, ClientMessage::Hello { .. }) => {
                self.fail(
                    conn,
                    "invalid_request",
                    "hello may only be sent as the first message".into(),
                );
                return false;
            }
            (true, ClientMessage::Cancel { id, target }) => self.cancel(conn, &id, &target),
            (true, ClientMessage::Request { id, target, call }) => self.request(conn, id, target, call),
        }
        true
    }

    fn read_next_messages(
        &self,
        conn: &Arc<Conn>,
        stream: &mut UnixStream,
        decoder: &mut ClientMessageDecoder,
        ready: bool,
        buffer: &mut [u8],
    ) -> Option<Vec<ClientMessage>> {
        let read = match stream.read(buffer) {
            Ok(0) => {
                if let Err(error) = decoder.end() {
                    self.log("[ultron server error]", &error.0);
                }
                return None;
            }
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => return Some(Vec::new()),
            Err(e) if !ready && matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                self.fail(conn, "invalid_request", "Handshake timeout".into());
                return None;
            }
            Err(_) => return None,
        };
        match decoder.push(&buffer[..read]) {
            Ok(messages) => Some(messages),
            Err(error) => {
                self.fail(conn, "invalid_request", error.0);
                None
            }
        }
    }

    fn read_loop(self: &Arc<Self>, conn: &Arc<Conn>, mut stream: UnixStream) {
        let mut decoder = ClientMessageDecoder::default();
        let mut ready = false;
        let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
        let mut buffer = vec![0u8; 64 * 1024];
        while let Some(messages) = self.read_next_messages(conn, &mut stream, &mut decoder, ready, &mut buffer) {
            for message in messages {
                if conn.closed.load(Ordering::SeqCst)
                    || !self.dispatch_client_message(conn, &mut ready, &stream, message)
                {
                    return;
                }
            }
        }
    }

    /// `handleCancel`: abort an active request with the same target. A session call stops waiting for its worker
    /// and answers `cancelled`; a server call runs to completion (server services answer before the next message
    /// is read, so one is never active when a cancel arrives).
    fn cancel(&self, conn: &Arc<Conn>, id: &str, target: &RpcTarget) {
        if target.server_id() != self.server_id {
            return;
        }
        let operation = match conn.active().get_mut(id) {
            Some(active) if &active.target == target => {
                active.cancelled = true;
                active.operation.clone()
            }
            _ => return,
        };
        if let Some(operation) = operation {
            self.manager.cancel_operation(&operation);
        }
    }

    fn parse_request(
        &self,
        conn: &Arc<Conn>,
        id: &str,
        target: &RpcTarget,
        call_json: &Value,
    ) -> Result<(Call, Option<String>, Option<String>), ServiceError> {
        if conn.active().contains_key(id) {
            return Err(coded("invalid_request", "Request ID is already active"));
        }
        let parsed = Call::parse(call_json).ok_or_else(|| coded("invalid_request", "Invalid service call"))?;
        let subscription = subscribe_id(call_json);
        let unsubscribe = unsubscribe_id(call_json);
        if target.server_id() != self.server_id {
            return Err(coded("wrong_server", "Request was addressed to another server"));
        }
        if let Some(sub) = &subscription
            && conn.subscriptions().contains_key(sub)
        {
            return Err(coded(
                "invalid_request",
                &format!("Duplicate service subscription {sub}"),
            ));
        }
        Ok((parsed, subscription, unsubscribe))
    }

    fn finish_request(
        conn: &Arc<Conn>,
        hub: &Arc<Hub>,
        id: &str,
        generation: u64,
        subscription: Option<&str>,
        unsubscribe: Option<&str>,
        result: ServiceResult,
    ) {
        let cancelled = {
            let mut active = conn.active();
            match active.get(id) {
                Some(a) if a.generation == generation => active.remove(id).is_some_and(|a| a.cancelled),
                _ => false,
            }
        };
        let result = match result {
            Err(_) if cancelled => Err(coded(crate::workers::CANCELLED_CODE, crate::workers::CANCELLED_MESSAGE)),
            other => other,
        };
        if result.is_ok()
            && let Some(sub) = unsubscribe
        {
            conn.subscriptions().remove(sub);
        }
        respond(conn, id, subscription, result, hub);
    }

    fn invoke_session_request(
        self: &Arc<Self>,
        conn: &Arc<Conn>,
        (id, generation): (String, u64),
        session: SessionTarget,
        call_json: Value,
        subscription: Option<&String>,
        finish: Box<dyn FnOnce(ServiceResult) + Send>,
    ) {
        let attachment = self
            .router()
            .routes
            .attached(conn.id, &session.session_id)
            .filter(|a| a.id == session.attachment_id)
            .map(|a| (a.handle.clone(), a.id.clone()));
        let Some((handle, attachment)) = attachment else {
            let error = if self.router().routes.reconnecting(conn.id, &session.session_id) {
                coded(
                    protocol::names::RECONNECTING_CODE,
                    "The session worker is restarting; this client is re-attached when it is back",
                )
            } else {
                coded("session_not_attached", "Session is not attached to this client")
            };
            return finish(Err(error));
        };
        if let Some(sub) = subscription {
            jsrt::sync::lock(&conn.session_subscriptions).insert(sub.clone());
        }
        let operation = self
            .manager
            .invoke(&handle, &attachment, call_json, conn.publisher(), finish);
        let cancel_now = operation.and_then(|operation| {
            let mut active = conn.active();
            let entry = active.get_mut(&id).filter(|a| a.generation == generation)?;
            entry.operation = Some(operation.clone());
            entry.cancelled.then_some(operation)
        });
        if let Some(operation) = cancel_now {
            self.manager.cancel_operation(&operation);
        }
    }

    fn request(self: &Arc<Self>, conn: &Arc<Conn>, id: String, target: RpcTarget, call: protocol::Value) {
        let call_json = to_json(&call);
        let (parsed, subscription, unsubscribe) = match self.parse_request(conn, &id, &target, &call_json) {
            Ok(validated) => validated,
            Err(error) => return respond(conn, &id, None, Err(error), self),
        };
        if let Some(sub) = &subscription {
            conn.subscriptions()
                .insert(sub.clone(), Subscription::Pending(Vec::new()));
        }
        let generation = conn.next_request.fetch_add(1, Ordering::SeqCst);
        conn.active().insert(
            id.clone(),
            Active {
                target: target.clone(),
                generation,
                operation: None,
                cancelled: false,
            },
        );
        let finish = {
            let (conn, hub, id) = (conn.clone(), self.clone(), id.clone());
            let subscription = subscription.clone();
            move |result: ServiceResult| {
                Self::finish_request(
                    &conn,
                    &hub,
                    &id,
                    generation,
                    subscription.as_deref(),
                    unsubscribe.as_deref(),
                    result,
                );
            }
        };
        match target {
            RpcTarget::Server { .. } => {
                let endpoint = jsrt::sync::lock(&conn.services).clone();
                let result = match endpoint {
                    Some(endpoint) => endpoint.invoke(&parsed, conn.publisher()),
                    None => Err(ServiceError::internal("Server services are not attached")),
                };
                finish(result);
            }
            RpcTarget::Session(session) => {
                self.invoke_session_request(
                    conn,
                    (id, generation),
                    session,
                    call_json,
                    subscription.as_ref(),
                    Box::new(finish),
                );
            }
        }
    }

    /// Stop accepting, drop every connection and attachment, and release (or stop) every worker.
    pub fn close(&self) {
        if self.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        self.manager.prepare_shutdown();
        let conns: Vec<Arc<Conn>> = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        for conn in &conns {
            conn.close();
        }
        let (attachments, hosted): (Vec<(u64, Attachment)>, Vec<Hosted>) = {
            let mut router = self.router();
            (router.routes.drain(), router.hosted.drain().map(|(_, h)| h).collect())
        };
        for (conn, attachment) in attachments {
            self.release(conn, attachment, false);
        }
        let threads: Vec<_> = hosted
            .into_iter()
            .map(|hosted| {
                let manager = self.manager.clone();
                std::thread::spawn(move || manager.close_session(&hosted.handle))
            })
            .collect();
        for thread in threads {
            let _ = thread.join();
        }
    }
}

/// `createPresentationFacetData` of the selection's bundles (none in the Rust build).
fn presentation_facet_data() -> Value {
    json!({"presentationFacetBundles": []})
}

fn respond(conn: &Arc<Conn>, id: &str, subscription: Option<&str>, result: ServiceResult, hub: &Hub) {
    let result = result.map_err(|error| match error.code {
        Some(code) => ProtocolError::new(&code, error.message),
        None => {
            hub.log("[ultron server error]", &error.message);
            ProtocolError::new("internal_error", INTERNAL_SERVER_ERROR_MESSAGE)
        }
    });
    let Some(subscription) = subscription else {
        conn.send(&ServerMessage::Response {
            id: id.to_string(),
            result: result.map(|r| r.map(|r| to_cbor(&r))),
        });
        return;
    };
    let mut subscriptions = conn.subscriptions();
    let snapshot = match result {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) | Err(_) => {
            subscriptions.remove(subscription);
            let error = result.err().unwrap_or_else(|| {
                ProtocolError::new("invalid_request", "Service subscription did not return a snapshot")
            });
            conn.send(&ServerMessage::Response {
                id: id.to_string(),
                result: Err(error),
            });
            return;
        }
    };
    let mut encoder = WireEncoder::default();
    let encoded = encoder.encode_snapshot(&snapshot);
    let buffered = match subscriptions.remove(subscription) {
        Some(Subscription::Pending(buffer)) => buffer,
        _ => Vec::new(),
    };
    let Ok(encoded) = encoded else {
        conn.send(&ServerMessage::Response {
            id: id.to_string(),
            result: Err(ProtocolError::new(
                "invalid_request",
                "Invalid service subscription snapshot",
            )),
        });
        return;
    };
    conn.send(&ServerMessage::Response {
        id: id.to_string(),
        result: Ok(Some(to_cbor(&encoded))),
    });
    for update in buffered {
        if let Ok(update) = encoder.encode_update(&update) {
            conn.send(&ServerMessage::ServiceUpdate {
                subscription_id: subscription.to_string(),
                update: to_cbor(&update),
            });
        }
    }
    subscriptions.insert(subscription.to_string(), Subscription::Ready(encoder));
}

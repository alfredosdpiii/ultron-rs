//! Session worker process supervision, single-flight ensure, epoch fencing, and HTTP/local routes.

pub mod http;
pub mod process;
pub mod supervisor;

pub use http::{
    WORKERS_ENSURE_PATH, WORKERS_RETRY_PATH, WORKERS_STATUS_PATH, WORKERS_STOP_PATH, handle_local_worker_command,
    mount_worker_routes,
};
pub use process::{
    DEFAULT_SHELL_WORKER_SCRIPT, HandshakeTrace, WorkerCommandSpec, is_pid_alive, terminate_pgid_best_effort,
};
pub use supervisor::{StopAllReport, WorkerStatusEntry, WorkerSupervisor, WorkerSupervisorError};

//! Real isolation for the host's shell commands and guarantees for its file writes.
//!
//! - [`launcher`]: run a command under bubblewrap, rootless `unshare` namespaces, or Docker
//!   (strongest that works), with project and session dirs writable, home read-only with
//!   credentials hidden, environment cleared to an allowlist, and configurable network.
//! - [`doctor`]: verify that isolation holds by trying the escapes it must stop.
//! - [`refusal`]: the note a failed command's result gets when its output shows the sandbox
//!   refused it.
//! - [`settings`] reads the `sandbox.*` settings.

pub mod doctor;
pub mod launcher;
pub mod refusal;
pub mod settings;

pub use launcher::{Launcher, Mechanism, Policy};
pub use settings::Settings;

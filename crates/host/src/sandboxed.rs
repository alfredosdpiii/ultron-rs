//! Isolation for the host's operations, from the `sandbox` crate.

use crate::{Guard, Host};
use sandbox::Settings;
use sandbox::launcher::{Launcher, Mechanism, Policy, SANDBOX_PATH};
use sandbox::settings::Mode;
use std::path::Path;
use std::sync::Arc;
use ultron_json::{JsonMap, JsonValue};

/// The write containment check in front of another guard (Loki, file hooks), which still runs after it.
pub struct SandboxGuard {
    pub inner: Box<dyn Guard>,
    pub launcher: Arc<Launcher>,
}

impl Guard for SandboxGuard {
    fn before_shell(&self, lane: &str, command: &str) -> Option<String> {
        self.inner.before_shell(lane, command)
    }

    fn before_write(&self, lane: &str, path: &str, content: &str) -> JsonValue {
        if self.launcher.mode != Mode::Off {
            let target = self.launcher.policy.cwd.join(path);
            if !self.launcher.policy.may_write(&target) {
                let mut map = JsonMap::new();
                map.insert("blocked".into(), JsonValue::from(true));
                map.insert("reason".into(), JsonValue::from(outside_message(&self.launcher.policy)));
                return JsonValue::Object(map);
            }
        }
        self.inner.before_write(lane, path, content)
    }

    fn after_read(&self, lane: &str, path: &str, content: &str) -> Vec<String> {
        self.inner.after_read(lane, path, content)
    }

    fn guard_stats(&self) -> Vec<JsonValue> {
        self.inner.guard_stats()
    }

    fn begin_turn(&self) {
        self.inner.begin_turn();
    }

    fn cell_started(&self, lane: &str) {
        self.inner.cell_started(lane);
    }

    fn cell_ended(&self, lane: &str) {
        self.inner.cell_ended(lane);
    }

    fn take_pending(&self, lane: &str) -> Option<String> {
        self.inner.take_pending(lane)
    }

    fn settled(&self) {
        self.inner.settled();
    }

    fn is_checking(&self) -> bool {
        self.inner.is_checking()
    }

    fn open_blocking_findings(&self) -> Option<String> {
        self.inner.open_blocking_findings()
    }
}

fn sandbox_host_env(base: Option<&[(String, String)]>, home: &Path) -> Vec<(String, String)> {
    match base {
        Some(env) => env.to_vec(),
        None => vec![
            ("PATH".to_string(), SANDBOX_PATH.to_string()),
            ("HOME".to_string(), home.display().to_string()),
        ],
    }
}

fn outside_message(policy: &Policy) -> String {
    let roots: Vec<String> = policy
        .writable
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    format!(
        "it is outside the sandbox's writable paths ({}); add the path to sandbox.writable to allow it",
        roots.join(", ")
    )
}

impl Host {
    /// Run this host's shell commands isolated and contain its writes by `settings` (`sandbox.*`).
    pub fn sandboxed(self, settings: &JsonValue, home: &Path, tmp: Option<&Path>) -> Self {
        self.sandboxed_under(settings, home, tmp, None)
    }

    /// [`Host::sandboxed`] under `mechanism` instead of the strongest one that works here.
    pub fn sandboxed_with_mechanism(
        self,
        settings: &JsonValue,
        home: &Path,
        tmp: Option<&Path>,
        mechanism: Option<Mechanism>,
    ) -> Self {
        self.sandboxed_under(settings, home, tmp, Some(mechanism))
    }

    fn sandboxed_under(
        mut self,
        settings: &JsonValue,
        home: &Path,
        tmp: Option<&Path>,
        mechanism: Option<Option<Mechanism>>,
    ) -> Self {
        let sandbox_settings = Settings::from_settings(settings);
        let host_env = sandbox_host_env(self.base_env.as_deref().map(Vec::as_slice), home);
        let policy = Policy::new(
            &sandbox_settings,
            &self.cwd,
            home,
            &[self.jobs_dir.clone(), self.spill_dir.clone()],
            tmp,
            &host_env,
        );
        let launcher = Launcher::new(sandbox_settings.mode, policy);
        let launcher = Arc::new(match mechanism {
            Some(mechanism) => launcher.with_mechanism(mechanism),
            None => launcher,
        });
        let inner = std::mem::replace(&mut self.guard, Box::new(crate::AllowAll));
        self.guard = Box::new(SandboxGuard {
            inner,
            launcher: launcher.clone(),
        });
        self.launcher = Some(launcher);
        self
    }

    /// The launcher of a sandboxed host (for `doctor` and status lines).
    pub fn launcher(&self) -> Option<&Arc<Launcher>> {
        self.launcher.as_ref()
    }
}

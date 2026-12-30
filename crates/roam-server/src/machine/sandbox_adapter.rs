use super::protocol::MachineError;
use sandbox::settings::Mode;
use sandbox::{Launcher, Mechanism, Policy, Settings};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SandboxStatus {
    Active(Mechanism),
    DegradedFallback { reason: String },
    Disabled,
}

impl SandboxStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Active(mech) => format!("sandbox:{}", mech.name()),
            Self::DegradedFallback { .. } => "degraded:direct".to_owned(),
            Self::Disabled => "disabled:direct".to_owned(),
        }
    }
}

/// Adapts `ultron-sandbox` [`Launcher`] for local machine command execution with clean degraded fallback.
#[derive(Clone, Debug)]
pub struct SandboxAdapter {
    pub mode: Mode,
    pub home_dir: PathBuf,
    pub force_unavailable: bool,
}

impl SandboxAdapter {
    pub fn new(mode: Mode, home_dir: PathBuf) -> Self {
        Self {
            mode,
            home_dir,
            force_unavailable: false,
        }
    }

    pub fn with_force_unavailable(mut self, force: bool) -> Self {
        self.force_unavailable = force;
        self
    }

    pub fn build_command(
        &self,
        program: &str,
        args: &[String],
        cwd: &Path,
        env_vars: &BTreeMap<String, String>,
    ) -> Result<(tokio::process::Command, SandboxStatus), MachineError> {
        let mut argv = Vec::with_capacity(1 + args.len());
        argv.push(program.to_owned());
        argv.extend(args.iter().cloned());

        if self.mode == Mode::Off {
            return Ok((direct_command(program, args, cwd, env_vars), SandboxStatus::Disabled));
        }

        let host_env: Vec<(String, String)> = env_vars.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let settings = Settings::default();
        let policy = Policy::new(&settings, cwd, &self.home_dir, &[], None, &host_env);
        let launcher = if self.force_unavailable {
            Launcher::new(self.mode, policy).with_mechanism(None)
        } else {
            Launcher::new(self.mode, policy)
        };

        if let Some(mech) = launcher.mechanism() {
            let mut std_cmd = launcher
                .command(&argv, cwd)
                .map_err(|message| MachineError::SandboxUnavailable { message })?;
            for (k, v) in env_vars {
                std_cmd.env(k, v);
            }
            return Ok((tokio::process::Command::from(std_cmd), SandboxStatus::Active(mech)));
        }

        if self.mode == Mode::Required {
            return Err(MachineError::SandboxUnavailable {
                message: "sandbox mode is required but no sandbox binary or mechanism is available".to_owned(),
            });
        }

        Ok((
            direct_command(program, args, cwd, env_vars),
            SandboxStatus::DegradedFallback {
                reason: "no sandbox mechanism available; running directly".to_owned(),
            },
        ))
    }
}

fn direct_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_vars: &BTreeMap<String, String>,
) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args).current_dir(cwd).envs(env_vars);
    cmd
}

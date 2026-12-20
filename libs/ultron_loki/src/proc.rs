//! Subprocess deadline tracking and executable lookup.

use crate::CheckError;
use std::time::{Duration, Instant};

pub const COMMAND_TIMEOUT: f64 = 120.0;
pub const DEFAULT_HOOK_TIMEOUT: f64 = 20.0;

#[derive(Clone, Copy, Debug)]
pub struct Deadline(pub Option<Instant>);

impl Deadline {
    pub fn none() -> Self {
        Self(None)
    }

    pub fn after(seconds: f64) -> Self {
        let clamped = seconds.max(0.0);
        Self(Some(Instant::now() + Duration::from_secs_f64(clamped)))
    }

    pub fn hook() -> Self {
        let seconds = std::env::var("LOKI_HOOK_TIMEOUT")
            .ok()
            .and_then(|raw| raw.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite())
            .map_or(DEFAULT_HOOK_TIMEOUT, |value| value.clamp(5.0, COMMAND_TIMEOUT));
        Self::after(seconds)
    }

    pub fn capped(self, seconds: f64) -> Self {
        let cap = Instant::now() + Duration::from_secs_f64(seconds.max(0.0));
        match self.0 {
            None => Self(Some(cap)),
            Some(at) => Self(Some(at.min(cap))),
        }
    }

    pub fn timeout(&self) -> Result<f64, CheckError> {
        let remaining = match self.0 {
            None => COMMAND_TIMEOUT,
            Some(at) => {
                let left = at.saturating_duration_since(Instant::now()).as_secs_f64();
                COMMAND_TIMEOUT.min(left)
            }
        };

        if remaining <= 0.0 {
            return Err(CheckError::Value("loki: hook deadline exceeded".into()));
        }

        Ok(remaining)
    }
}

pub fn which(command: &str) -> Option<String> {
    let path = std::env::var("PATH").ok()?;
    let found = crate::compat::which_in(command, &path)?;
    Some(found.display().to_string())
}

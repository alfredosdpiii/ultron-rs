//! Kernel configuration: credential-filtered environment, resource limits, and output budget.

use std::collections::HashSet;
use std::ffi::OsStr;

use crate::KernelError;

const CREDENTIAL_WORDS: &[&str] = &[
    "APIKEY",
    "API_KEY",
    "ACCESSKEY",
    "ACCESS_KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "PRIVATEKEY",
    "PRIVATE_KEY",
    "AUTH",
    "COOKIE",
    "SESSIONKEY",
    "SESSION_KEY",
    "WEBHOOK",
];

/// Filters credentials and session-worker control variables out of the kernel environment.
/// Names listed in `ULTRON_RLM_ENV_ALLOW` (comma-separated) pass through anyway.
pub fn kernel_environment<K: AsRef<OsStr>, V: AsRef<OsStr>>(
    source: impl IntoIterator<Item = (K, V)>,
) -> Vec<(K, V)> {
    let source: Vec<(K, V)> = source.into_iter().collect();
    let allowed: HashSet<String> = source
        .iter()
        .find(|(name, _)| name.as_ref() == crate::env::RLM_ENV_ALLOW_ENV)
        .map_or_else(HashSet::new, |(_, value)| {
            value
                .as_ref()
                .to_string_lossy()
                .split(',')
                .map(|name| jsrt::string::trim(name).to_string())
                .filter(|name| !name.is_empty())
                .collect()
        });

    source
        .into_iter()
        .filter(|(name, _)| {
            let name = name.as_ref().to_string_lossy();
            let control = name.starts_with("PI_SESSION_WORKER_")
                || name.starts_with("ULTRON_SESSION_WORKER_");
            let upper = name.to_ascii_uppercase();
            let credential = CREDENTIAL_WORDS.iter().any(|word| upper.contains(word));
            allowed.contains(name.as_ref()) || !(control || credential)
        })
        .collect()
}

/// Per-kernel resource limits; 0 disables a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelResourceLimits {
    /// `RLIMIT_DATA` in MiB for the kernel and inherited by its children.
    pub max_memory_mb: u64,
    /// CPU time limit per cell in seconds.
    pub max_cpu_seconds: u64,
}

const DEFAULT_KERNEL_LIMITS: KernelResourceLimits = KernelResourceLimits {
    max_memory_mb: 4096,
    max_cpu_seconds: 1800,
};

/// Explicit limits that take precedence over environment settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LimitOverrides {
    pub max_memory_mb: Option<u64>,
    pub max_cpu_seconds: Option<u64>,
}

fn parse_env_limit(raw: Option<String>, fallback: u64) -> Result<u64, ()> {
    let Some(raw) = raw else {
        return Ok(fallback);
    };
    let digits = jsrt::string::trim(&raw);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(fallback);
    }
    match digits.parse::<u64>() {
        Ok(number) if number <= jsrt::number::MAX_SAFE_INTEGER as u64 => Ok(number),
        _ => Err(()),
    }
}

fn resolve_limit(
    name: &str,
    override_value: Option<u64>,
    env_value: Option<String>,
    fallback: u64,
) -> Result<u64, KernelError> {
    let parsed = match override_value {
        Some(number) if number <= jsrt::number::MAX_SAFE_INTEGER as u64 => Ok(number),
        Some(_) => Err(()),
        None => parse_env_limit(env_value, fallback),
    };
    parsed.map_err(|()| KernelError::new(format!("RLM {name} must be a non-negative integer")))
}

/// Resolves resource limits from `ULTRON_RLM_MAX_MEMORY_MB` and `ULTRON_RLM_MAX_CPU_SECONDS`,
/// then applies `overrides`. Malformed values fall back to defaults; values above `2^53 - 1` fail.
pub fn kernel_resource_limits(
    lookup: impl Fn(&str) -> Option<String>,
    overrides: LimitOverrides,
) -> Result<KernelResourceLimits, KernelError> {
    let max_memory_mb = resolve_limit(
        "maxMemoryMb",
        overrides.max_memory_mb,
        lookup(crate::env::RLM_MAX_MEMORY_MB_ENV),
        DEFAULT_KERNEL_LIMITS.max_memory_mb,
    )?;
    let max_cpu_seconds = resolve_limit(
        "maxCpuSeconds",
        overrides.max_cpu_seconds,
        lookup(crate::env::RLM_MAX_CPU_SECONDS_ENV),
        DEFAULT_KERNEL_LIMITS.max_cpu_seconds,
    )?;
    Ok(KernelResourceLimits {
        max_memory_mb,
        max_cpu_seconds,
    })
}

const DEFAULT_RLM_OUTPUT_BYTES: u64 = 20_000;
const MAX_RLM_OUTPUT_BYTES: u64 = 128 * 1024;

/// Byte budget for one cell's captured stream from `ULTRON_RLM_OUTPUT_BYTES`, clamped to
/// `1024..=131072` (default 20 KB).
pub fn rlm_output_budget(value: Option<&str>) -> u64 {
    let raw = jsrt::string::trim(value.unwrap_or(""));
    let parsed = jsrt::number::parse(raw);
    if !parsed.is_nan() && parsed.fract() == 0.0 && parsed.is_finite() && parsed > 0.0 {
        parsed.clamp(1024.0, MAX_RLM_OUTPUT_BYTES as f64) as u64
    } else {
        DEFAULT_RLM_OUTPUT_BYTES
    }
}

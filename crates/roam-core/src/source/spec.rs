use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceKind {
    Folder {
        path: PathBuf,
    },
    Git {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pinned_rev: Option<String>,
    },
    Npm {
        package: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spec: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        registry: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SourceKey(String);

impl SourceKey {
    pub fn from_kind(kind: &SourceKind) -> Self {
        match kind {
            SourceKind::Folder { path } => {
                let norm = normalize_lexical_path(path);
                Self(format!("folder:{}", norm.display()))
            }
            SourceKind::Git { url, reference, .. } => {
                let clean = redact_auth_in_url(url);
                let trimmed = clean.trim_end_matches('/');
                match reference.as_deref().filter(|r| !r.is_empty()) {
                    Some(r) => Self(format!("git:{trimmed}#{r}")),
                    None => Self(format!("git:{trimmed}")),
                }
            }
            SourceKind::Npm { package, registry, .. } => {
                let pkg = package.trim();
                match registry.as_deref().filter(|r| !r.is_empty()) {
                    Some(reg) => {
                        let clean = redact_auth_in_url(reg);
                        Self(format!("npm:{pkg}@{}", clean.trim_end_matches('/')))
                    }
                    None => Self(format!("npm:{pkg}")),
                }
            }
        }
    }

    pub fn from_raw(raw: impl Into<String>) -> Self {
        Self(redact_auth_in_url(&raw.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn slug(&self) -> String {
        let out: String = self
            .0
            .chars()
            .take(64)
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        if out.is_empty() { "source".to_owned() } else { out }
    }
}

impl fmt::Display for SourceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceSpecError {
    Empty,
    InvalidNpmSpec(String),
    InvalidGitSpec(String),
}

impl fmt::Display for SourceSpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("source specification cannot be empty"),
            Self::InvalidNpmSpec(msg) => write!(f, "invalid npm source spec: {msg}"),
            Self::InvalidGitSpec(msg) => write!(f, "invalid git source spec: {msg}"),
        }
    }
}

impl std::error::Error for SourceSpecError {}

pub fn parse_source_spec(
    raw: &str,
    base_dir: &Path,
    default_registry: Option<&str>,
) -> Result<SourceKind, SourceSpecError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SourceSpecError::Empty);
    }
    if let Some(rest) = trimmed.strip_prefix("npm:") {
        return parse_npm_spec(rest, default_registry);
    }
    if let Some(rest) = trimmed.strip_prefix("git:") {
        return parse_git_spec(rest);
    }
    if is_git_url_prefix(trimmed) {
        return parse_git_spec(trimmed.strip_prefix("git+").unwrap_or(trimmed));
    }
    let raw_path = PathBuf::from(trimmed);
    let resolved = if raw_path.is_absolute() {
        raw_path
    } else {
        base_dir.join(raw_path)
    };
    Ok(SourceKind::Folder {
        path: normalize_lexical_path(&resolved),
    })
}

fn is_git_url_prefix(s: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "https://",
        "http://",
        "ssh://",
        "git+https://",
        "git+http://",
        "file://",
    ];
    PREFIXES.iter().any(|p| s.starts_with(p))
}

fn parse_npm_spec(rest: &str, default_registry: Option<&str>) -> Result<SourceKind, SourceSpecError> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return Err(SourceSpecError::InvalidNpmSpec("missing package name".to_owned()));
    }
    let (pkg_part, registry) = match trimmed.split_once("|registry=") {
        Some((p, reg)) => (p.trim(), Some(reg.trim().to_owned())),
        None => (trimmed, default_registry.map(ToOwned::to_owned)),
    };
    let (package, spec) = split_npm_pkg_and_spec(pkg_part)?;
    Ok(SourceKind::Npm {
        package,
        spec,
        registry,
    })
}

fn split_npm_pkg_and_spec(pkg_part: &str) -> Result<(String, Option<String>), SourceSpecError> {
    if let Some(after_at) = pkg_part.strip_prefix('@') {
        let Some((pkg_tail, ver)) = after_at.split_once('@') else {
            if !pkg_part.contains('/') {
                return Err(SourceSpecError::InvalidNpmSpec(pkg_part.to_owned()));
            }
            return Ok((pkg_part.to_owned(), None));
        };
        let pkg = format!("@{pkg_tail}");
        if !pkg.contains('/') || ver.is_empty() {
            return Err(SourceSpecError::InvalidNpmSpec(pkg_part.to_owned()));
        }
        return Ok((pkg, Some(ver.to_owned())));
    }
    match pkg_part.split_once('@') {
        Some((pkg, ver)) if !pkg.is_empty() && !ver.is_empty() => Ok((pkg.to_owned(), Some(ver.to_owned()))),
        Some(_) => Err(SourceSpecError::InvalidNpmSpec(pkg_part.to_owned())),
        None => Ok((pkg_part.to_owned(), None)),
    }
}

fn parse_git_spec(rest: &str) -> Result<SourceKind, SourceSpecError> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return Err(SourceSpecError::InvalidGitSpec("missing git url".to_owned()));
    }
    let (url, reference) = match trimmed.split_once('#') {
        Some((u, r)) if !r.trim().is_empty() => (u.trim().to_owned(), Some(r.trim().to_owned())),
        Some((u, _)) => (u.trim().to_owned(), None),
        None => (trimmed.to_owned(), None),
    };
    if url.is_empty() {
        return Err(SourceSpecError::InvalidGitSpec("empty git url".to_owned()));
    }
    let pinned_rev = reference
        .as_deref()
        .filter(|r| is_full_git_sha(r))
        .map(ToOwned::to_owned);
    Ok(SourceKind::Git {
        url,
        reference,
        pinned_rev,
    })
}

pub fn is_full_git_sha(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn redact_auth_in_url(raw: &str) -> String {
    let mut result = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(scheme_idx) = rest.find("://") {
        let after = scheme_idx + 3;
        result.push_str(&rest[..after]);
        let tail = &rest[after..];
        let auth_end = tail.find(['/', '?', '#', ' ', '\t', '\n']).unwrap_or(tail.len());
        let authority = &tail[..auth_end];
        match authority.rfind('@') {
            Some(at) => {
                result.push_str("[REDACTED]@");
                result.push_str(&authority[at + 1..]);
            }
            None => result.push_str(authority),
        }
        rest = &tail[auth_end..];
    }
    result.push_str(rest);
    redact_sensitive_query_params(&result)
}

fn redact_sensitive_query_params(input: &str) -> String {
    let Some((before_q, rest)) = input.split_once('?') else {
        return input.to_owned();
    };
    let (query, frag) = rest.split_once('#').map_or((rest, None), |(q, f)| (q, Some(f)));
    let pairs: Vec<String> = query.split('&').map(redact_query_pair).collect();
    match frag {
        Some(f) => format!("{before_q}?{}#{f}", pairs.join("&")),
        None => format!("{before_q}?{}", pairs.join("&")),
    }
}

fn redact_query_pair(pair: &str) -> String {
    let Some((k, _)) = pair.split_once('=') else {
        return pair.to_owned();
    };
    let lower = k.to_ascii_lowercase();
    const SENSITIVE: &[&str] = &["token", "auth", "pass", "secret", "key"];
    if SENSITIVE.iter().any(|s| lower.contains(s)) {
        format!("{k}=[REDACTED]")
    } else {
        pair.to_owned()
    }
}

pub fn redact_source_kind(kind: &SourceKind) -> SourceKind {
    match kind {
        SourceKind::Folder { path } => SourceKind::Folder { path: path.clone() },
        SourceKind::Git {
            url,
            reference,
            pinned_rev,
        } => SourceKind::Git {
            url: redact_auth_in_url(url),
            reference: reference.clone(),
            pinned_rev: pinned_rev.clone(),
        },
        SourceKind::Npm {
            package,
            spec,
            registry,
        } => SourceKind::Npm {
            package: package.clone(),
            spec: spec.clone(),
            registry: registry.as_deref().map(redact_auth_in_url),
        },
    }
}

pub fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

//! URL, command, and folder policy matchers (`policy-compile.ts` matcher primitives).

use serde::{Deserialize, Serialize};

/// A matcher pattern written in a policy file (`Url`, `Command`, or `Folder`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PolicyMatcher {
    Url {
        url: String,
    },
    Command {
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
    },
    Folder {
        folder: String,
    },
}

/// Alias matching upstream `Matcher` naming without colliding with unrelated workspace symbols.
pub type Matcher = PolicyMatcher;

/// A matcher compiled once per policy compile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CompiledMatcher {
    Url {
        origin: String,
        path: Vec<String>,
    },
    Command {
        command: String,
        args: Option<Vec<String>>,
        folder: Option<String>,
        home: String,
    },
    Folder {
        folder: String,
        home: String,
    },
}

/// What a thing runs, placed (`RunsStored`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ThingRuns {
    Url {
        url: String,
    },
    Command {
        command: String,
        args: Vec<String>,
        folder: Option<String>,
    },
}

/// Parsed URL components used by URL matchers (`origin` + normalized path segments).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlParts {
    pub origin: String,
    pub path: Vec<String>,
}

/// Compiles a single `PolicyMatcher` against the server `home` folder.
pub fn compile_matcher(matcher: &PolicyMatcher, home: &str) -> Option<CompiledMatcher> {
    match matcher {
        PolicyMatcher::Command { command, args, folder } => Some(CompiledMatcher::Command {
            command: command.clone(),
            args: args.clone(),
            folder: folder.clone(),
            home: home.to_owned(),
        }),
        PolicyMatcher::Folder { folder } => Some(CompiledMatcher::Folder {
            folder: folder.clone(),
            home: home.to_owned(),
        }),
        PolicyMatcher::Url { url } => {
            let mut parts = url_parts(url)?;
            if parts.path.last().is_some_and(String::is_empty) {
                parts.path.pop();
            }
            Some(CompiledMatcher::Url {
                origin: parts.origin,
                path: parts.path,
            })
        }
    }
}

/// Field-by-field structural equality for two `ThingRuns` values.
pub fn same_runs(a: &ThingRuns, b: &ThingRuns) -> bool {
    a == b
}

/// Parses an HTTP(S) URL into normalized origin and percent-normalized path segments (`urlParts`).
pub fn url_parts(text: &str) -> Option<UrlParts> {
    let trimmed = text.trim();
    let (scheme, rest) = split_http_scheme(trimmed)?;
    let (authority, path_and_more) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let origin = normalize_origin(scheme, authority)?;
    let raw_path = path_and_more.split(['?', '#']).next().unwrap_or("");
    let normalized_path = normalize_dot_segments(raw_path);
    let segments = normalized_path
        .strip_prefix('/')
        .unwrap_or(&normalized_path)
        .split('/')
        .map(normalize_percent_escapes)
        .collect();
    Some(UrlParts { origin, path: segments })
}

fn split_http_scheme(text: &str) -> Option<(&'static str, &str)> {
    let (raw_scheme, rest) = text.split_once("://")?;
    if raw_scheme.eq_ignore_ascii_case("http") {
        Some(("http", rest))
    } else if raw_scheme.eq_ignore_ascii_case("https") {
        Some(("https", rest))
    } else {
        None
    }
}

fn normalize_origin(scheme: &str, authority: &str) -> Option<String> {
    if authority.is_empty() || authority.contains('@') || authority.contains(char::is_whitespace) {
        return None;
    }
    let (host, port) = split_host_port(authority)?;
    if host.is_empty() {
        return None;
    }
    let host_lower = host.to_ascii_lowercase();
    let default_port = if scheme == "http" { 80u16 } else { 443u16 };
    match port {
        Some(p) if p != default_port => Some(format!("{scheme}://{host_lower}:{p}")),
        _ => Some(format!("{scheme}://{host_lower}")),
    }
}

fn split_host_port(authority: &str) -> Option<(&str, Option<u16>)> {
    if authority.starts_with('[') {
        let close = authority.find(']')?;
        let host = &authority[..=close];
        let tail = &authority[close + 1..];
        if tail.is_empty() {
            return Some((host, None));
        }
        let port = tail.strip_prefix(':')?.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    match authority.rsplit_once(':') {
        Some((host, port_str)) if !port_str.is_empty() => Some((host, Some(port_str.parse::<u16>().ok()?))),
        Some((host, _)) => Some((host, None)),
        None => Some((authority, None)),
    }
}

fn normalize_dot_segments(raw_path: &str) -> String {
    if raw_path.is_empty() {
        return "/".to_owned();
    }
    let trailing_slash = raw_path.ends_with('/') || raw_path.ends_with("/.") || raw_path.ends_with("/..");
    let mut stack: Vec<&str> = Vec::new();
    for seg in raw_path.split('/').skip(1) {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    let mut out = String::from("/");
    out.push_str(&stack.join("/"));
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

fn normalize_percent_escapes(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = String::with_capacity(segment.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if let Some(decoded) = decode_percent_triplet(bytes, idx) {
            out.push_str(&decoded);
            idx += 3;
            continue;
        }
        if let Some(ch) = segment[idx..].chars().next() {
            out.push(ch);
            idx += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn decode_percent_triplet(bytes: &[u8], idx: usize) -> Option<String> {
    if bytes.get(idx) != Some(&b'%') || idx + 2 >= bytes.len() {
        return None;
    }
    let hi = hex_val(bytes[idx + 1])?;
    let lo = hex_val(bytes[idx + 2])?;
    let ch = (hi << 4) | lo;
    if is_rfc3986_unreserved(ch) {
        Some((ch as char).to_string())
    } else {
        Some(format!(
            "%{}{}",
            (bytes[idx + 1] as char).to_ascii_uppercase(),
            (bytes[idx + 2] as char).to_ascii_uppercase()
        ))
    }
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

const fn is_rfc3986_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

/// Returns `Some(rel)` iff canonical `candidate` is equal to or below `base` on a path segment boundary.
pub fn path_below<'a>(base: &str, candidate: &'a str) -> Option<&'a str> {
    let norm_base = base.trim_end_matches('/');
    let norm_cand = candidate.trim_end_matches('/');
    if norm_base.is_empty() {
        return candidate.starts_with('/').then_some(candidate);
    }
    if norm_cand == norm_base {
        return Some("");
    }
    norm_cand
        .strip_prefix(norm_base)
        .and_then(|rest| rest.strip_prefix('/'))
}

/// Evaluates whether `matcher` matches `runs` (with pre-parsed `url` parts for URL matchers).
pub fn matches(matcher: &CompiledMatcher, runs: &ThingRuns, url: Option<&UrlParts>) -> bool {
    match matcher {
        CompiledMatcher::Url { origin, path } => match_url(origin, path, url),
        CompiledMatcher::Command {
            command,
            args,
            folder,
            home,
        } => match_command(command, args.as_deref(), folder.as_deref(), home, runs),
        CompiledMatcher::Folder { folder, home } => match_folder(folder, home, runs),
    }
}

fn match_url(origin: &str, path: &[String], url: Option<&UrlParts>) -> bool {
    let Some(parts) = url else {
        return false;
    };
    parts.origin == origin && parts.path.len() >= path.len() && path.iter().zip(parts.path.iter()).all(|(a, b)| a == b)
}

fn match_command(command: &str, args: Option<&[String]>, folder: Option<&str>, home: &str, runs: &ThingRuns) -> bool {
    let ThingRuns::Command {
        command: run_cmd,
        args: run_args,
        folder: run_folder,
    } = runs
    else {
        return false;
    };
    if run_cmd != command {
        return false;
    }
    if args.is_some_and(|expected| expected != run_args.as_slice()) {
        return false;
    }
    folder.is_none_or(|base| path_below(base, run_folder.as_deref().unwrap_or(home)).is_some())
}

fn match_folder(folder: &str, home: &str, runs: &ThingRuns) -> bool {
    let ThingRuns::Command { folder: run_folder, .. } = runs else {
        return false;
    };
    path_below(folder, run_folder.as_deref().unwrap_or(home)).is_some()
}

use super::types::{SshConfigAlias, SshError, SshHost};
use std::collections::BTreeSet;

#[derive(Default)]
struct ConfigDefaults {
    host_name: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_file: Option<String>,
    proxy_jump: Option<String>,
}

impl ConfigDefaults {
    fn apply(&mut self, keyword: &str, value: &str) {
        match keyword.to_ascii_lowercase().as_str() {
            "hostname" => {
                self.host_name.get_or_insert_with(|| value.to_owned());
            }
            "user" => {
                self.user.get_or_insert_with(|| value.to_owned());
            }
            "port" => {
                if self.port.is_none()
                    && let Ok(p) = value.parse::<u16>()
                    && p > 0
                {
                    self.port = Some(p);
                }
            }
            "identityfile" => {
                self.identity_file.get_or_insert_with(|| value.to_owned());
            }
            "proxyjump" => {
                self.proxy_jump.get_or_insert_with(|| value.to_owned());
            }
            _ => {}
        }
    }

    fn to_alias(&self, alias: String, fallback: &Self) -> SshConfigAlias {
        SshConfigAlias {
            alias,
            host_name: self.host_name.clone().or_else(|| fallback.host_name.clone()),
            user: self.user.clone().or_else(|| fallback.user.clone()),
            port: self.port.or(fallback.port),
            identity_file: self.identity_file.clone().or_else(|| fallback.identity_file.clone()),
            proxy_jump: self.proxy_jump.clone().or_else(|| fallback.proxy_jump.clone()),
        }
    }
}

/// Parses `~/.ssh/config` into concrete owner host aliases in file order, skipping wildcard
/// patterns, negated entries, and inline comments.
pub fn parse_ssh_config_aliases(text: &str) -> Vec<SshConfigAlias> {
    let mut blocks: Vec<(Vec<String>, ConfigDefaults)> = Vec::new();
    let mut global = ConfigDefaults::default();
    let mut in_global = false;

    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        let Some((keyword, rest)) = split_directive(line) else {
            continue;
        };
        if keyword.eq_ignore_ascii_case("host") {
            let tokens: Vec<&str> = rest.split_whitespace().collect();
            in_global = tokens.contains(&"*");
            let concrete: Vec<String> = tokens
                .into_iter()
                .filter(|t| !t.is_empty() && !t.starts_with('-') && !t.contains(['*', '?', '!']))
                .map(str::to_owned)
                .collect();
            if !concrete.is_empty() {
                blocks.push((concrete, ConfigDefaults::default()));
            }
        } else if keyword.eq_ignore_ascii_case("match") {
            in_global = false;
        } else {
            let value = rest.trim().trim_matches('"');
            if !value.is_empty() {
                if in_global {
                    global.apply(keyword, value);
                } else if let Some((_, block)) = blocks.last_mut() {
                    block.apply(keyword, value);
                }
            }
        }
    }

    collect_unique_aliases(blocks, &global)
}

fn collect_unique_aliases(blocks: Vec<(Vec<String>, ConfigDefaults)>, global: &ConfigDefaults) -> Vec<SshConfigAlias> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (aliases, block) in blocks {
        for alias in aliases {
            if seen.insert(alias.clone()) {
                out.push(block.to_alias(alias, global));
            }
        }
    }
    out
}

/// Validates a comma-separated OpenSSH `ProxyJump` / `-J` hop chain and rejects option injection
/// or shell metacharacters.
pub fn validate_jump_host(jump: &str) -> Result<Vec<String>, SshError> {
    let trimmed = jump.trim();
    if trimmed.is_empty() {
        return Err(SshError::JumpHostInvalid {
            jump_host: jump.to_owned(),
            reason: "jump host must not be empty".to_owned(),
        });
    }
    if trimmed.eq_ignore_ascii_case("none") {
        return Ok(Vec::new());
    }
    let mut hops = Vec::new();
    for raw_hop in trimmed.split(',') {
        let hop = raw_hop.trim();
        let bad_char = hop
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '$' | '`' | '"' | '\'' | '\\' | '\0'));
        if hop.is_empty() || hop.starts_with('-') || bad_char {
            return Err(SshError::JumpHostInvalid {
                jump_host: jump.to_owned(),
                reason: format!("invalid hop '{hop}' in ProxyJump chain"),
            });
        }
        hops.push(hop.to_owned());
    }
    Ok(hops)
}

/// Builds deterministic OpenSSH CLI arguments for `host` with strict host-key checking enabled.
pub fn build_ssh_command_args(host: &SshHost) -> Result<Vec<String>, SshError> {
    if host.host.trim().is_empty() || host.host.starts_with('-') {
        return Err(SshError::InvalidConfig {
            message: format!("invalid ssh host address: {}", host.host),
        });
    }
    if host.port == 0 {
        return Err(SshError::InvalidConfig {
            message: "ssh port must be between 1 and 65535".to_owned(),
        });
    }
    let mut args = vec![
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "StrictHostKeyChecking=yes".to_owned(),
        "-p".to_owned(),
        host.port.to_string(),
    ];
    if let Some(jump) = host.jump_host.as_deref() {
        let hops = validate_jump_host(jump)?;
        if !hops.is_empty() {
            args.push("-J".to_owned());
            args.push(hops.join(","));
        }
    }
    let target = if host.user.trim().is_empty() {
        host.host.clone()
    } else {
        format!("{}@{}", host.user.trim(), host.host.trim())
    };
    args.push("--".to_owned());
    args.push(target);
    Ok(args)
}

fn split_directive(line: &str) -> Option<(&str, &str)> {
    let idx = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let key = &line[..idx];
    let rest = line[idx..].trim_start_matches(|c: char| c.is_whitespace() || c == '=');
    Some((key, rest))
}

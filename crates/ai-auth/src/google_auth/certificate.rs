//! `CertificateSubjectTokenSupplier` of google-auth-library 10.6.2: an identity-pool
//! `credential_source.certificate` (X.509 workload identity).

use std::path::{Path, PathBuf};

use ai_types::env::{ProviderEnv, provider_env_value};
use ultron_encoding::encode as base64_encode;
use ultron_json::{JsonValue, parse as parse_json, stringify};

use super::Fail;

pub(super) const CERT_CONFIG_ENV: &str = "GOOGLE_API_CERTIFICATE_CONFIG";
const UNAVAILABLE: &str = "CertificateSourceUnavailableError";
const INVALID: &str = "InvalidConfigurationError";

/// Constructor options (`use_default_certificate_config`, `certificate_config_location`,
/// `trust_chain_path`).
#[derive(Clone, Debug)]
pub(super) struct CertificateSource {
    location: String,
    trust_chain: Option<String>,
}

/// Output of `getSubjectToken`: the token plus the certificate and key bytes for mTLS.
pub(super) struct CertificateToken {
    pub token: String,
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
}

impl CertificateSource {
    pub(super) fn from_json(certificate: &JsonValue) -> Result<CertificateSource, Fail> {
        let default = jsrt::value::truthy(certificate.get("use_default_certificate_config"));
        let location = certificate.get("certificate_config_location");
        if !default && !jsrt::value::truthy(location) {
            return Err(Fail::typed(
                INVALID,
                concat!(
                    "Either `useDefaultCertificateConfig` must be true or a ",
                    "`certificateConfigLocation` must be provided.",
                ),
            ));
        }
        if default && jsrt::value::truthy(location) {
            return Err(Fail::typed(
                INVALID,
                concat!(
                    "Both `useDefaultCertificateConfig` and ",
                    "`certificateConfigLocation` cannot be provided.",
                ),
            ));
        }

        let location = location
            .filter(|val| !val.is_null())
            .map(|val| jsrt::value::string(Some(val)));
        let trust_chain = certificate
            .get("trust_chain_path")
            .filter(|val| jsrt::value::truthy(Some(val)))
            .map(|val| jsrt::value::string(Some(val)));

        Ok(CertificateSource {
            location: location.unwrap_or_default(),
            trust_chain,
        })
    }

    pub(super) fn subject_token(&self, env: Option<&ProviderEnv>) -> Result<CertificateToken, Fail> {
        let config_path = self.config_path(env)?;
        let (cert_path, key_path) = cert_and_key_paths(&config_path)?;

        let cert = std::fs::read(&cert_path).map_err(|error| {
            Fail::typed(
                UNAVAILABLE,
                format!(
                    "Failed to read certificate file at {cert_path}: {}",
                    jsrt::fs::error_message(&error, "open", Path::new(&cert_path))
                ),
            )
        })?;
        let leaf = parse_certificate(&cert).map_err(|message| {
            Fail::typed(
                UNAVAILABLE,
                format!("Failed to read certificate file at {cert_path}: {message}"),
            )
        })?;

        let key = std::fs::read(&key_path).map_err(|error| {
            Fail::typed(
                UNAVAILABLE,
                format!(
                    "Failed to read private key file at {key_path}: {}",
                    jsrt::fs::error_message(&error, "open", Path::new(&key_path))
                ),
            )
        })?;
        check_private_key(&key).map_err(|message| {
            Fail::typed(
                UNAVAILABLE,
                format!("Failed to read private key file at {key_path}: {message}"),
            )
        })?;

        let token = self.chain(leaf)?;
        Ok(CertificateToken { token, cert, key })
    }

    /// `#resolveCertificateConfigFilePath`.
    fn config_path(&self, env: Option<&ProviderEnv>) -> Result<String, Fail> {
        if !self.location.is_empty() {
            return verify_override_path(&self.location);
        }
        if let Some(path) =
            provider_env_value(CERT_CONFIG_ENV, env).filter(|path| !path.is_empty())
        {
            return verify_env_path(path);
        }

        let well_known = well_known_location(env);
        if is_valid_file(&well_known) {
            return Ok(well_known);
        }
        Err(Fail::typed(
            UNAVAILABLE,
            format!(
                concat!(
                    "Could not find certificate configuration file. Searched override path, ",
                    "the \"{}\" env var, and the gcloud path ({}).",
                ),
                CERT_CONFIG_ENV, well_known
            ),
        ))
    }

    /// `#processChainFromPaths`.
    fn chain(&self, leaf: Vec<u8>) -> Result<String, Fail> {
        let encode_chain = |certs: &[Vec<u8>]| {
            let items: Vec<JsonValue> = certs
                .iter()
                .map(|der| JsonValue::String(base64_encode(der)))
                .collect();
            stringify(&JsonValue::Array(items))
        };

        let Some(path) = &self.trust_chain else {
            return Ok(encode_chain(&[leaf]));
        };

        let raw = std::fs::read(path).map_err(|error| {
            Fail::typed(
                UNAVAILABLE,
                format!(
                    "Failed to process certificate chain from {path}: {}",
                    jsrt::fs::error_message(&error, "open", Path::new(path))
                ),
            )
        })?;
        let text = String::from_utf8_lossy(&raw);
        let mut chain = Vec::new();

        for (index, block) in chain_blocks(&text).into_iter().enumerate() {
            let der = parse_chain_entry(index, path, block)?;
            chain.push(der);
        }

        match chain.iter().position(|cert| *cert == leaf) {
            None => {
                chain.insert(0, leaf);
                Ok(encode_chain(&chain))
            }
            Some(0) => Ok(encode_chain(&chain)),
            Some(index) => Err(Fail::typed(
                INVALID,
                format!(
                    concat!(
                        "Leaf certificate exists in the trust chain but is not the ",
                        "first entry (found at index {}).",
                    ),
                    index
                ),
            )),
        }
    }
}

/// `isValidFile`: `lstat` reports a regular file (a symbolic link is not one).
fn is_valid_file(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

fn parse_chain_entry(index: usize, path: &str, block: &str) -> Result<Vec<u8>, Fail> {
    parse_certificate(block.as_bytes()).map_err(|message| {
        let detail = format!(
            concat!(
                "Failed to parse certificate at index {} ",
                "in trust chain file {}: {}",
            ),
            index, path, message
        );
        Fail::typed(INVALID, detail)
    })
}

fn verify_override_path(location: &str) -> Result<String, Fail> {
    if is_valid_file(location) {
        return Ok(location.to_string());
    }
    Err(Fail::typed(
        UNAVAILABLE,
        format!("Provided certificate config path is invalid: {location}"),
    ))
}

fn verify_env_path(path: String) -> Result<String, Fail> {
    if is_valid_file(&path) {
        return Ok(path);
    }
    Err(Fail::typed(
        UNAVAILABLE,
        format!("Path from environment variable \"{CERT_CONFIG_ENV}\" is invalid: {path}"),
    ))
}

/// `getWellKnownCertificateConfigFileLocation`: `$CLOUDSDK_CONFIG`, else `$HOME/.config/gcloud`,
/// then `certificate_config.json`.
fn well_known_location(env: Option<&ProviderEnv>) -> String {
    let dir = provider_env_value("CLOUDSDK_CONFIG", env)
        .filter(|dir| !dir.is_empty())
        .map_or_else(
            || {
                PathBuf::from(provider_env_value("HOME", env).unwrap_or_default())
                    .join(".config")
                    .join("gcloud")
            },
            PathBuf::from,
        );
    js_join(&dir.join("certificate_config.json"))
}

/// `path.join` normalization: no `.` segments, `..` folded, no repeated or trailing separators.
fn js_join(path: &Path) -> String {
    let text = path.to_string_lossy();
    let absolute = text.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();

    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|prev| *prev != "..") => {
                parts.pop();
            }
            ".." if !absolute => parts.push(".."),
            ".." => {}
            _ => parts.push(part),
        }
    }

    let joined = parts.join("/");
    match (absolute, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".into(),
        (false, false) => joined,
    }
}

/// `#getCertAndKeyPaths`.
fn cert_and_key_paths(config_path: &str) -> Result<(String, String), Fail> {
    let text = std::fs::read(config_path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|_| {
            Fail::typed(
                UNAVAILABLE,
                format!("Failed to read certificate config file at: {config_path}"),
            )
        })?;

    if let Some(message) = jsrt::json::parse(&text).err() {
        return Err(Fail::typed(
            INVALID,
            format!("Failed to parse certificate config from {config_path}: {message}"),
        ));
    }

    let config = parse_json(&text).unwrap_or(JsonValue::Null);
    let workload = config
        .get("cert_configs")
        .and_then(|section| section.get("workload"));
    let cert = workload.and_then(|section| section.get("cert_path"));
    let key = workload.and_then(|section| section.get("key_path"));

    if !jsrt::value::truthy(cert) || !jsrt::value::truthy(key) {
        return Err(Fail::typed(
            INVALID,
            format!(
                concat!(
                    "Certificate config file ({}) is missing required ",
                    "\"cert_path\" or \"key_path\" in the workload config.",
                ),
                config_path
            ),
        ));
    }
    Ok((jsrt::value::string(cert), jsrt::value::string(key)))
}

/// Decodes PEM blocks of `text` labelled with one of `labels`.
fn pem_blocks(text: &str, labels: &[&str]) -> Vec<Option<Vec<u8>>> {
    let mut out = Vec::new();
    let mut rest = text;

    while let Some(offset) = rest.find("-----BEGIN ") {
        let after = &rest[offset + "-----BEGIN ".len()..];
        let Some(label_end) = after.find("-----") else {
            break;
        };

        let label = &after[..label_end];
        let body_start = &after[label_end + 5..];
        let end_marker = format!("-----END {label}-----");
        let Some(body_end) = body_start.find(&end_marker) else {
            break;
        };

        if labels.contains(&label) {
            out.push(jsrt::base64::atob(&body_start[..body_end]));
        }
        rest = &body_start[body_end + end_marker.len()..];
    }

    out
}

/// One DER element: its tag, its contents, and what follows it.
fn der_element(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = data.split_first()?;
    let (&first, rest) = rest.split_first()?;

    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 || rest.len() < count {
            return None;
        }
        let length = rest[..count]
            .iter()
            .fold(0usize, |acc, byte| (acc << 8) | usize::from(*byte));
        (length, &rest[count..])
    };

    (rest.len() >= length).then(|| (tag, &rest[..length], &rest[length..]))
}

/// An X.509 `Certificate`: a SEQUENCE of the to-be-signed SEQUENCE, the algorithm SEQUENCE, and
/// the signature BIT STRING, with no trailing bytes.
fn is_certificate_der(der: &[u8]) -> bool {
    let Some((0x30, body, [])) = der_element(der) else {
        return false;
    };
    let Some((0x30, _, rest)) = der_element(body) else {
        return false;
    };
    let Some((0x30, _, rest)) = der_element(rest) else {
        return false;
    };
    matches!(der_element(rest), Some((0x03, _, [])))
}

/// `new X509Certificate(buffer)`: DER of the buffer's first PEM certificate, else raw DER.
fn parse_certificate(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let text = String::from_utf8_lossy(bytes);
    let blocks = pem_blocks(
        &text,
        &["CERTIFICATE", "X509 CERTIFICATE", "TRUSTED CERTIFICATE"],
    );
    match blocks.into_iter().next() {
        Some(Some(der)) if is_certificate_der(&der) => Ok(der),
        Some(_) => Err("error:068000A8:asn1 encoding routines::wrong tag".into()),
        None if is_certificate_der(bytes) => Ok(bytes.to_vec()),
        None => Err("error:0480006C:PEM routines::no start line".into()),
    }
}

/// `createPrivateKey(buffer)`: a PEM private key (PKCS#8, PKCS#1, or SEC1).
fn check_private_key(bytes: &[u8]) -> Result<(), String> {
    let text = String::from_utf8_lossy(bytes);
    let blocks = pem_blocks(
        &text,
        &["PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY"],
    );
    match blocks.into_iter().next() {
        Some(Some(der)) if matches!(der_element(&der), Some((0x30, _, []))) => Ok(()),
        _ => Err("error:1E08010C:DECODER routines::unsupported".into()),
    }
}

/// `chainPems.match(/-----BEGIN CERTIFICATE-----[^-]+-----END CERTIFICATE-----/g)`.
fn chain_blocks(text: &str) -> Vec<&str> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let mut out = Vec::new();
    let mut from = 0;

    while let Some(offset) = text[from..].find(BEGIN).map(|pos| from + pos) {
        let body = &text[offset + BEGIN.len()..];
        let body_len = body.find('-').unwrap_or(body.len());
        if body_len > 0 && body[body_len..].starts_with(END) {
            let end = offset + BEGIN.len() + body_len + END.len();
            out.push(&text[offset..end]);
            from = end;
        } else {
            from = offset + 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_chain_blocks_match_regex() {
        let first = "-----BEGIN CERTIFICATE-----\nAA\n-----END CERTIFICATE-----";
        let second = "-----BEGIN CERTIFICATE-----\nBB\n-----END CERTIFICATE-----";
        let text = format!(
            "junk {first}\n{second}\n-----BEGIN CERTIFICATE-----\nC-C\n-----END CERTIFICATE-----"
        );
        assert_eq!(chain_blocks(&text), vec![first, second]);
        assert_eq!(
            chain_blocks("-----BEGIN CERTIFICATE----------END CERTIFICATE-----"),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn well_known_path_joins_like_node() {
        assert_eq!(js_join(Path::new("/a/./b//../c/x.json")), "/a/c/x.json");
        assert_eq!(
            js_join(Path::new(".config/gcloud/x.json")),
            ".config/gcloud/x.json"
        );
    }
}

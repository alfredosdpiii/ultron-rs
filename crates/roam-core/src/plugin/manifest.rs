use crate::id::PluginId;
use crate::plugin::caller::FacetError;
use crate::plugin::policy::FacetKind;
use crate::ports::plugins::{
    CompatibilityHistory, MANIFEST_DESCRIPTION_MAX_LEN, MANIFEST_FILE_MAX_BYTES, MANIFEST_NAME_MAX_LEN,
    MANIFEST_TITLE_MAX_LEN, MANIFEST_VERSION_MAX_LEN, PluginDefault, PluginManifest, PluginOrigin,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

const KNOWN_MANIFEST_FIELDS: &[&str] = &[
    "$schema",
    "name",
    "version",
    "title",
    "description",
    "icon",
    "requires",
    "optional_requires",
    "default",
    "schema_version",
    "facets",
    "can_preregister",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginManifestSpec {
    pub manifest: PluginManifest,
    #[serde(default)]
    pub optional_requires: Vec<PluginId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    #[serde(default)]
    pub facets: Vec<FacetKind>,
    #[serde(default = "default_true")]
    pub can_preregister: bool,
    #[serde(default)]
    pub compatibility: Vec<CompatibilityHistory>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

const fn default_true() -> bool {
    true
}

impl PluginManifestSpec {
    pub fn from_manifest(manifest: PluginManifest) -> Self {
        Self {
            manifest,
            optional_requires: Vec::new(),
            schema_version: None,
            facets: Vec::new(),
            can_preregister: true,
            compatibility: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

pub fn parse_manifest_json(
    raw_bytes: &[u8],
    origin: PluginOrigin,
    ultron_roam_version: &str,
) -> Result<PluginManifestSpec, FacetError> {
    if raw_bytes.len() > MANIFEST_FILE_MAX_BYTES {
        return Err(FacetError::ManifestInvalid {
            plugin: None,
            reason: format!(
                "plugin.json exceeds {MANIFEST_FILE_MAX_BYTES} bytes (got {})",
                raw_bytes.len()
            ),
        });
    }
    let text = std::str::from_utf8(raw_bytes).map_err(|err| FacetError::ManifestInvalid {
        plugin: None,
        reason: format!("plugin.json is not valid UTF-8: {err}"),
    })?;
    let parsed: Value = serde_json::from_str(text).map_err(|err| FacetError::ManifestInvalid {
        plugin: None,
        reason: format!("plugin.json: not JSON ({err})"),
    })?;
    let Some(fields) = parsed.as_object() else {
        return Err(FacetError::ManifestInvalid {
            plugin: None,
            reason: "plugin.json: not an object".to_owned(),
        });
    };

    let name = parse_name_field(fields)?;
    let mut warnings = Vec::new();
    let version = parse_version_field(fields, &name, origin, ultron_roam_version, &mut warnings)?;
    let title = parse_bounded_text(fields, "title", MANIFEST_TITLE_MAX_LEN, &name)?;
    let description = parse_bounded_text(fields, "description", MANIFEST_DESCRIPTION_MAX_LEN, &name)?;
    let icon = parse_icon_field(fields, &name)?;
    let requires = parse_peer_list(fields, "requires", &name)?;
    let optional_requires = parse_peer_list(fields, "optional_requires", &name)?;
    for opt_peer in &optional_requires {
        if requires.contains(opt_peer) {
            return Err(FacetError::ManifestInvalid {
                plugin: Some(name),
                reason: format!("plugin.json: optional_requires duplicates required peer {opt_peer:?}"),
            });
        }
    }
    let default = parse_default_field(fields, &name)?;
    let schema_version = parse_schema_version_field(fields, &name)?;
    let facets = parse_facets_field(fields, &name)?;
    let can_preregister = parse_can_preregister_field(fields, &name)?;

    for key in fields.keys() {
        if !KNOWN_MANIFEST_FIELDS.contains(&key.as_str()) {
            warnings.push(format!("unknown field {}", quoted_bounded(key)));
        }
    }
    if let Some(schema_val) = fields.get("$schema")
        && !schema_val.is_string()
    {
        warnings.push("$schema: not a string".to_owned());
    }

    let manifest = PluginManifest {
        name,
        version,
        title,
        description,
        icon,
        requires,
        default,
        origin: Some(origin),
    };
    Ok(PluginManifestSpec {
        manifest,
        optional_requires,
        schema_version,
        facets,
        can_preregister,
        compatibility: Vec::new(),
        warnings,
    })
}

pub fn validate_manifest(
    manifest: &PluginManifest,
    origin: PluginOrigin,
    ultron_roam_version: &str,
) -> Result<PluginManifestSpec, FacetError> {
    let mut warnings = Vec::new();
    let effective_version = match origin {
        PluginOrigin::Earendil => {
            if !manifest.version.trim().is_empty() && manifest.version != ultron_roam_version {
                warnings.push("version: a shipped plugin's version is Ultron Roam's; leave it out".to_owned());
            }
            ultron_roam_version.to_owned()
        }
        PluginOrigin::Installed | PluginOrigin::Yours => {
            check_bounded_str(&manifest.version, "version", MANIFEST_VERSION_MAX_LEN, &manifest.name)?;
            manifest.version.clone()
        }
    };
    check_bounded_str(&manifest.title, "title", MANIFEST_TITLE_MAX_LEN, &manifest.name)?;
    check_bounded_str(
        &manifest.description,
        "description",
        MANIFEST_DESCRIPTION_MAX_LEN,
        &manifest.name,
    )?;

    let mut seen = BTreeSet::new();
    for peer in &manifest.requires {
        if peer == &manifest.name {
            return Err(FacetError::ManifestInvalid {
                plugin: Some(manifest.name.clone()),
                reason: "plugin.json: requires cannot include itself".to_owned(),
            });
        }
        if !seen.insert(peer.clone()) {
            return Err(FacetError::ManifestInvalid {
                plugin: Some(manifest.name.clone()),
                reason: format!("plugin.json: requires: {} twice", quoted_bounded(peer.as_str())),
            });
        }
    }

    let mut normalized = manifest.clone();
    normalized.version = effective_version;
    normalized.origin = Some(origin);
    Ok(PluginManifestSpec {
        manifest: normalized,
        optional_requires: Vec::new(),
        schema_version: None,
        facets: Vec::new(),
        can_preregister: true,
        compatibility: Vec::new(),
        warnings,
    })
}

fn parse_name_field(fields: &Map<String, Value>) -> Result<PluginId, FacetError> {
    let Some(raw) = fields.get("name") else {
        return Err(FacetError::ManifestInvalid {
            plugin: None,
            reason: "plugin.json: name: missing".to_owned(),
        });
    };
    let Some(name_str) = raw.as_str() else {
        return Err(FacetError::ManifestInvalid {
            plugin: None,
            reason: "plugin.json: name: not a string".to_owned(),
        });
    };
    if name_str.len() > MANIFEST_NAME_MAX_LEN {
        return Err(FacetError::ManifestInvalid {
            plugin: None,
            reason: format!("plugin.json: name: exceeds {MANIFEST_NAME_MAX_LEN} bytes"),
        });
    }
    name_str.parse::<PluginId>().map_err(|err| FacetError::ManifestInvalid {
        plugin: None,
        reason: format!("plugin.json: name: {}: {err}", quoted_bounded(name_str)),
    })
}

fn parse_version_field(
    fields: &Map<String, Value>,
    name: &PluginId,
    origin: PluginOrigin,
    ultron_roam_version: &str,
    warnings: &mut Vec<String>,
) -> Result<String, FacetError> {
    if origin == PluginOrigin::Earendil {
        if fields.contains_key("version") {
            warnings.push("version: a shipped plugin's version is Ultron Roam's; leave it out".to_owned());
        }
        return Ok(ultron_roam_version.to_owned());
    }
    let Some(raw) = fields.get("version") else {
        return Err(FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: "plugin.json: version: missing (every plugin outside Ultron Roam's own has one)".to_owned(),
        });
    };
    let Some(s) = raw.as_str() else {
        return Err(FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: "plugin.json: version: not a string".to_owned(),
        });
    };
    check_bounded_str(s, "version", MANIFEST_VERSION_MAX_LEN, name)?;
    Ok(s.to_owned())
}

fn parse_bounded_text(
    fields: &Map<String, Value>,
    field: &str,
    max_codepoints: usize,
    name: &PluginId,
) -> Result<String, FacetError> {
    let Some(raw) = fields.get(field) else {
        return Err(FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: format!("plugin.json: {field}: missing"),
        });
    };
    let Some(s) = raw.as_str() else {
        return Err(FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: format!("plugin.json: {field}: not a string"),
        });
    };
    check_bounded_str(s, field, max_codepoints, name)?;
    Ok(s.to_owned())
}

fn check_bounded_str(value: &str, field: &str, max_codepoints: usize, name: &PluginId) -> Result<(), FacetError> {
    if value.trim().is_empty() {
        return Err(FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: format!("plugin.json: {field}: empty"),
        });
    }
    if value.chars().count() > max_codepoints {
        return Err(FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: format!("plugin.json: {field}: longer than {max_codepoints} characters"),
        });
    }
    Ok(())
}

fn parse_icon_field(fields: &Map<String, Value>, name: &PluginId) -> Result<Option<String>, FacetError> {
    let Some(raw) = fields.get("icon") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let Some(s) = raw.as_str() else {
        return Err(FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: "plugin.json: icon: not a string".to_owned(),
        });
    };
    if s.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(s.to_owned()))
}

fn parse_peer_list(fields: &Map<String, Value>, field: &str, owner: &PluginId) -> Result<Vec<PluginId>, FacetError> {
    let Some(raw) = fields.get(field) else {
        return Ok(Vec::new());
    };
    let Some(arr) = raw.as_array() else {
        return Err(FacetError::ManifestInvalid {
            plugin: Some(owner.clone()),
            reason: format!("plugin.json: {field}: not a list of plugin names"),
        });
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(peer_raw) = item.as_str() else {
            return Err(FacetError::ManifestInvalid {
                plugin: Some(owner.clone()),
                reason: format!("plugin.json: {field}: not a list of plugin names"),
            });
        };
        let peer: PluginId = peer_raw.parse().map_err(|err| FacetError::ManifestInvalid {
            plugin: Some(owner.clone()),
            reason: format!("plugin.json: {field}: {}: {err}", quoted_bounded(peer_raw)),
        })?;
        if &peer == owner {
            return Err(FacetError::ManifestInvalid {
                plugin: Some(owner.clone()),
                reason: format!("plugin.json: {field}: plugin cannot depend on itself"),
            });
        }
        if !seen.insert(peer.clone()) {
            return Err(FacetError::ManifestInvalid {
                plugin: Some(owner.clone()),
                reason: format!("plugin.json: {field}: {} twice", quoted_bounded(peer_raw)),
            });
        }
        out.push(peer);
    }
    Ok(out)
}

fn parse_default_field(fields: &Map<String, Value>, name: &PluginId) -> Result<PluginDefault, FacetError> {
    match fields.get("default") {
        None => Ok(PluginDefault::On),
        Some(Value::String(s)) if s == "on" => Ok(PluginDefault::On),
        Some(Value::String(s)) if s == "off" => Ok(PluginDefault::Off),
        Some(_) => Err(FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: r#"plugin.json: default: neither "on" nor "off""#.to_owned(),
        }),
    }
}

fn parse_schema_version_field(fields: &Map<String, Value>, name: &PluginId) -> Result<Option<u32>, FacetError> {
    let Some(raw) = fields.get("schema_version") else {
        return Ok(None);
    };
    let Some(v) = raw.as_u64() else {
        return Err(FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: "plugin.json: schema_version: must be a positive integer".to_owned(),
        });
    };
    let v_u32 = u32::try_from(v)
        .ok()
        .filter(|&n| n >= 1)
        .ok_or_else(|| FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: "plugin.json: schema_version: must be >= 1".to_owned(),
        })?;
    Ok(Some(v_u32))
}

fn parse_facets_field(fields: &Map<String, Value>, name: &PluginId) -> Result<Vec<FacetKind>, FacetError> {
    let Some(raw) = fields.get("facets") else {
        return Ok(Vec::new());
    };
    let Some(arr) = raw.as_array() else {
        return Err(FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: "plugin.json: facets: not a list".to_owned(),
        });
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(kind_str) = item.as_str() else {
            return Err(FacetError::ManifestInvalid {
                plugin: Some(name.clone()),
                reason: "plugin.json: facets: entries must be strings".to_owned(),
            });
        };
        let kind = match kind_str {
            "server" => FacetKind::Server,
            "worker" => FacetKind::Worker,
            "web" => FacetKind::Web,
            other => {
                return Err(FacetError::ManifestInvalid {
                    plugin: Some(name.clone()),
                    reason: format!("plugin.json: facets: unknown facet kind {}", quoted_bounded(other)),
                });
            }
        };
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    Ok(out)
}

fn parse_can_preregister_field(fields: &Map<String, Value>, name: &PluginId) -> Result<bool, FacetError> {
    match fields.get("can_preregister") {
        None => Ok(true),
        Some(Value::Bool(v)) => Ok(*v),
        Some(_) => Err(FacetError::ManifestInvalid {
            plugin: Some(name.clone()),
            reason: "plugin.json: can_preregister: must be a boolean".to_owned(),
        }),
    }
}

fn quoted_bounded(value: &str) -> String {
    let clipped: String = if value.chars().count() > MANIFEST_NAME_MAX_LEN {
        let prefix: String = value.chars().take(MANIFEST_NAME_MAX_LEN).collect();
        format!("{prefix}…")
    } else {
        value.to_owned()
    };
    serde_json::to_string(&clipped).unwrap_or_else(|_| "\"<unprintable>\"".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earendil_manifest_takes_ultron_roam_version_and_warns_when_written() {
        let raw = br#"{
            "name": "pi.things",
            "version": "9.9.9",
            "title": "Things",
            "description": "Core things facet",
            "requires": ["pi.chrome"],
            "optional_requires": ["radius"],
            "schema_version": 2,
            "extra_key": true
        }"#;
        let parsed = parse_manifest_json(raw, PluginOrigin::Earendil, "1.0.2").unwrap();
        assert_eq!(parsed.manifest.version, "1.0.2");
        assert_eq!(parsed.schema_version, Some(2));
        assert_eq!(parsed.optional_requires.len(), 1);
        assert!(parsed.warnings.iter().any(|w| w.contains("leave it out")));
        assert!(parsed.warnings.iter().any(|w| w.contains("unknown field")));
    }

    #[test]
    fn oversized_manifest_and_missing_third_party_version_are_rejected() {
        let big = vec![b' '; MANIFEST_FILE_MAX_BYTES + 1];
        assert!(matches!(
            parse_manifest_json(&big, PluginOrigin::Installed, "1.0.2"),
            Err(FacetError::ManifestInvalid { .. })
        ));

        let no_ver = br#"{"name":"acme.demo","title":"Demo","description":"Desc"}"#;
        assert!(matches!(
            parse_manifest_json(no_ver, PluginOrigin::Installed, "1.0.2"),
            Err(FacetError::ManifestInvalid { .. })
        ));
    }
}

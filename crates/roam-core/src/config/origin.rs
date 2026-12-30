//! Layer precedence merging, JSON pointer utilities, origin attribution, and policy lock detection.

use crate::config::snapshot::{
    CONFIG_LAYERS, ConfigDisplay, ConfigEntry, ConfigLayer, ConfigOrigin, LayerApplied, LayerRead, LayerSourceValue,
    PolicyLock,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Per-layer read outcomes used for precedence merging and `config_origin` attribution.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayeredState {
    pub organization: LayerRead,
    pub device_policy: LayerRead,
    pub user: LayerRead,
}

impl LayeredState {
    pub fn layer(&self, layer: ConfigLayer) -> &LayerRead {
        match layer {
            ConfigLayer::Organization => &self.organization,
            ConfigLayer::DevicePolicy => &self.device_policy,
            ConfigLayer::User => &self.user,
        }
    }

    pub fn layer_mut(&mut self, layer: ConfigLayer) -> &mut LayerRead {
        match layer {
            ConfigLayer::Organization => &mut self.organization,
            ConfigLayer::DevicePolicy => &mut self.device_policy,
            ConfigLayer::User => &mut self.user,
        }
    }

    /// Strongest active origin across all layers (used as the snapshot-level origin).
    pub fn primary_origin(&self) -> Option<ConfigOrigin> {
        for layer in CONFIG_LAYERS {
            if let Some(applied) = self.layer(layer).applied()
                && let Some(last) = applied.sources.last()
            {
                return Some(ConfigOrigin {
                    layer,
                    source: last.source.clone(),
                });
            }
        }
        None
    }
}

/// Output of merging all layers against a `ConfigDisplay` allowlist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedConfig {
    pub effective: Value,
    pub primary_origin: Option<ConfigOrigin>,
    pub entries: Vec<ConfigEntry>,
    pub policy_locks: Vec<PolicyLock>,
}

/// Splits an RFC 6901 JSON pointer into unescaped path segments.
pub fn segments_of(pointer: &str) -> Vec<String> {
    if pointer.is_empty() || pointer == "/" {
        return Vec::new();
    }
    let trimmed = pointer.strip_prefix('/').unwrap_or(pointer);
    trimmed
        .split('/')
        .map(|seg| seg.replace("~1", "/").replace("~0", "~"))
        .collect()
}

/// Joins path segments into a canonical RFC 6901 JSON pointer (`"/"` when empty).
pub fn pointer_of(segments: &[String]) -> String {
    if segments.is_empty() {
        return "/".to_owned();
    }
    let mut out = String::new();
    for seg in segments {
        out.push('/');
        for ch in seg.chars() {
            match ch {
                '~' => out.push_str("~0"),
                '/' => out.push_str("~1"),
                other => out.push(other),
            }
        }
    }
    out
}

/// Looks up `segments` inside `value` (object keys and canonical non-negative array indices).
pub fn value_at<'a>(value: &'a Value, segments: &[String]) -> Option<&'a Value> {
    let mut here = value;
    for seg in segments {
        match here {
            Value::Object(map) => here = map.get(seg)?,
            Value::Array(items) => here = items.get(parse_array_index(seg)?)?,
            _ => return None,
        }
    }
    Some(here)
}

/// Reports whether a source value decides `segments` during a layer merge: either it sets the
/// pointer itself or replaces an ancestor with a non-object (array or scalar).
pub fn decides_pointer(value: &Value, segments: &[String]) -> bool {
    let mut here = value;
    for seg in segments {
        let Value::Object(map) = here else {
            return true;
        };
        let Some(next) = map.get(seg) else {
            return false;
        };
        here = next;
    }
    true
}

/// Merges `overlay` onto `base` in place: objects deep-merge; arrays and scalars replace wholly.
pub fn merge_json_values(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(overlay_map)) => {
            for (k, v) in overlay_map {
                match base_map.get_mut(k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        merge_json_values(existing, v);
                    }
                    _ => {
                        base_map.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (slot, other) => *slot = other.clone(),
    }
}

/// Folds ordered sources within one layer (later sources override earlier ones).
pub fn merge_layer_sources(sources: Vec<LayerSourceValue>) -> LayerApplied {
    let mut merged = Value::Object(Map::new());
    for item in &sources {
        merge_json_values(&mut merged, &item.value);
    }
    LayerApplied { value: merged, sources }
}

/// Returns the strongest layer in `order` whose applied value (read or held) sets `pointer`, and
/// the last source within that layer that decided it.
pub fn config_origin_in_order(state: &LayeredState, pointer: &str, order: &[ConfigLayer]) -> Option<ConfigOrigin> {
    let segments = segments_of(pointer);
    for &layer in order {
        let Some(applied) = state.layer(layer).applied() else {
            continue;
        };
        if value_at(&applied.value, &segments).is_none() {
            // A higher layer replacing an ancestor with an array or scalar shadows lower layers.
            if decides_pointer(&applied.value, &segments) {
                return None;
            }
            continue;
        }
        if let Some(item) = applied
            .sources
            .iter()
            .rev()
            .find(|item| decides_pointer(&item.value, &segments))
        {
            return Some(ConfigOrigin {
                layer,
                source: item.source.clone(),
            });
        }
    }
    None
}

/// Standard `config_origin` using `Organization` > `DevicePolicy` > `User` precedence.
pub fn config_origin(state: &LayeredState, pointer: &str) -> Option<ConfigOrigin> {
    config_origin_in_order(state, pointer, &CONFIG_LAYERS)
}

/// Merges all layers (`User` -> `DevicePolicy` -> `Organization`), attributes every effective leaf,
/// detects policy locks, and redacts entries through `display`.
pub fn merge_layers(state: &LayeredState, display: &ConfigDisplay) -> MergedConfig {
    let mut effective = Value::Object(Map::new());
    for &layer in CONFIG_LAYERS.iter().rev() {
        if let Some(applied) = state.layer(layer).applied() {
            merge_json_values(&mut effective, &applied.value);
        }
    }

    let mut leaves = Vec::new();
    collect_leaves(&effective, &mut Vec::new(), &mut leaves);

    let mut entries = Vec::with_capacity(leaves.len());
    let mut policy_locks = Vec::new();
    for (segments, val) in leaves {
        if let Some((entry, maybe_lock)) = build_entry(state, display, &segments, &val) {
            entries.push(entry);
            if let Some(lock) = maybe_lock {
                policy_locks.push(lock);
            }
        }
    }

    dedup_entries(&mut entries);
    dedup_policy_locks(&mut policy_locks);

    MergedConfig {
        effective,
        primary_origin: state.primary_origin(),
        entries,
        policy_locks,
    }
}

fn build_entry(
    state: &LayeredState,
    display: &ConfigDisplay,
    segments: &[String],
    val: &Value,
) -> Option<(ConfigEntry, Option<PolicyLock>)> {
    let pointer = pointer_of(segments);
    let origin = config_origin(state, &pointer)?;
    let lock = compute_policy_lock(state, display, segments, &pointer, &origin);
    let (allowed, shown_value) = display.redact_value(&pointer, val);
    let entry_pointer = if allowed {
        pointer
    } else {
        display.shown_pointer(&pointer)
    };
    let entry = ConfigEntry {
        pointer: entry_pointer,
        origin,
        locked: lock.is_some(),
        present: true,
        shown_value,
    };
    Some((entry, lock))
}

fn compute_policy_lock(
    state: &LayeredState,
    display: &ConfigDisplay,
    segments: &[String],
    pointer: &str,
    origin: &ConfigOrigin,
) -> Option<PolicyLock> {
    let lock_origin = if origin.layer.is_policy() {
        origin.clone()
    } else {
        kind_pin_origin(state, segments)?
    };
    let overridden_layer = overridden_lower_layer(state, segments, lock_origin.layer);
    Some(PolicyLock {
        pointer: display.shown_pointer(pointer),
        locked_by: lock_origin,
        overridden_layer,
    })
}

fn collect_leaves(value: &Value, prefix: &mut Vec<String>, out: &mut Vec<(Vec<String>, Value)>) {
    let Value::Object(map) = value else {
        if !prefix.is_empty() {
            out.push((prefix.clone(), value.clone()));
        }
        return;
    };
    if map.is_empty() {
        if !prefix.is_empty() {
            out.push((prefix.clone(), value.clone()));
        }
        return;
    }
    for (k, v) in map {
        prefix.push(k.clone());
        collect_leaves(v, prefix, out);
        prefix.pop();
    }
}

fn kind_pin_origin(state: &LayeredState, segments: &[String]) -> Option<ConfigOrigin> {
    if segments.len() < 2 || segments[0] != "kinds" {
        return None;
    }
    let lock_segments = vec!["kinds".to_owned(), segments[1].clone(), "lock".to_owned()];
    for layer in [ConfigLayer::Organization, ConfigLayer::DevicePolicy] {
        if let Some(applied) = state.layer(layer).applied()
            && value_at(&applied.value, &lock_segments) == Some(&Value::Bool(true))
        {
            let lock_ptr = pointer_of(&lock_segments);
            return config_origin_in_order(
                state,
                &lock_ptr,
                &[ConfigLayer::Organization, ConfigLayer::DevicePolicy],
            );
        }
    }
    None
}

fn overridden_lower_layer(state: &LayeredState, segments: &[String], winning: ConfigLayer) -> Option<ConfigLayer> {
    CONFIG_LAYERS.iter().copied().find(|&layer| {
        layer > winning
            && state
                .layer(layer)
                .applied()
                .is_some_and(|applied| value_at(&applied.value, segments).is_some())
    })
}

fn dedup_entries(entries: &mut Vec<ConfigEntry>) {
    let mut seen: Vec<ConfigEntry> = Vec::with_capacity(entries.len());
    for entry in entries.drain(..) {
        if let Some(existing) = seen
            .iter_mut()
            .find(|e| e.pointer == entry.pointer && e.origin == entry.origin)
        {
            existing.locked |= entry.locked;
            if existing.shown_value.is_none() {
                existing.shown_value = entry.shown_value;
            }
        } else {
            seen.push(entry);
        }
    }
    *entries = seen;
}

fn dedup_policy_locks(locks: &mut Vec<PolicyLock>) {
    let mut seen: Vec<PolicyLock> = Vec::with_capacity(locks.len());
    for lock in locks.drain(..) {
        if let Some(existing) = seen.iter_mut().find(|l| l.pointer == lock.pointer) {
            if existing.overridden_layer.is_none() {
                existing.overridden_layer = lock.overridden_layer;
            }
        } else {
            seen.push(lock);
        }
    }
    *locks = seen;
}

fn parse_array_index(seg: &str) -> Option<usize> {
    if seg == "0" {
        return Some(0);
    }
    if seg.starts_with('0') || seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    seg.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::snapshot::ConfigSource;
    use serde_json::json;

    fn src(layer: ConfigLayer, label: &str, value: Value) -> LayerSourceValue {
        LayerSourceValue {
            source: ConfigSource {
                layer,
                label: label.to_owned(),
                path: Some(format!("/{label}")),
            },
            value,
        }
    }

    #[test]
    fn device_policy_dominates_user_with_deep_object_merge_and_array_replacement() {
        let user_applied = merge_layer_sources(vec![src(
            ConfigLayer::User,
            "ultron-roam.json",
            json!({
                "listen": { "host": "0.0.0.0", "port": 9001 },
                "plugins": { "on": ["alpha", "beta"] },
                "secrets": { "apiKey": "user-secret-123" }
            }),
        )]);
        let policy_applied = merge_layer_sources(vec![
            src(
                ConfigLayer::DevicePolicy,
                "policy-base",
                json!({
                    "listen": { "host": "127.0.0.1" },
                    "plugins": { "on": ["only-approved"] }
                }),
            ),
            src(
                ConfigLayer::DevicePolicy,
                "policy-dropin",
                json!({
                    "plugins": { "on": ["dropin-approved"] }
                }),
            ),
        ]);

        let state = LayeredState {
            organization: LayerRead::Absent,
            device_policy: LayerRead::Read(policy_applied),
            user: LayerRead::Read(user_applied),
        };
        let merged = merge_layers(&state, &ConfigDisplay::default_roam());

        assert_eq!(
            merged.effective,
            json!({
                "listen": { "host": "127.0.0.1", "port": 9001 },
                "plugins": { "on": ["dropin-approved"] },
                "secrets": { "apiKey": "user-secret-123" }
            })
        );
        assert_eq!(
            config_origin(&state, "/listen/host").unwrap().layer,
            ConfigLayer::DevicePolicy
        );
        assert_eq!(config_origin(&state, "/listen/port").unwrap().layer, ConfigLayer::User);
        assert_eq!(
            config_origin(&state, "/plugins/on").unwrap().source.label,
            "policy-dropin"
        );
        assert_eq!(
            config_origin(&state, "/plugins/on/0").unwrap().source.label,
            "policy-dropin"
        );
        assert!(config_origin(&state, "/plugins/on/1").is_none());

        assert!(
            merged
                .policy_locks
                .iter()
                .any(|l| { l.pointer == "/listen/host" && l.overridden_layer == Some(ConfigLayer::User) })
        );
        assert!(
            merged
                .policy_locks
                .iter()
                .any(|l| { l.pointer == "/plugins/on" && l.overridden_layer == Some(ConfigLayer::User) })
        );

        let serialized = serde_json::to_string(&merged.entries).expect("serialize entries");
        assert!(!serialized.contains("user-secret-123"));
        assert!(!serialized.contains("apiKey"));
    }

    #[test]
    fn held_layer_remains_authoritative_while_unreadable() {
        let held_policy = merge_layer_sources(vec![src(
            ConfigLayer::DevicePolicy,
            "policy",
            json!({ "listen": { "host": "127.0.0.1" } }),
        )]);
        let user_applied = merge_layer_sources(vec![src(
            ConfigLayer::User,
            "user",
            json!({ "listen": { "host": "0.0.0.0" } }),
        )]);
        let state = LayeredState {
            organization: LayerRead::Absent,
            device_policy: LayerRead::Unreadable {
                held: Some(held_policy),
                diagnostic: crate::config::snapshot::ConfigDiagnostic::error(
                    Some("/etc/pi/ultron-roam.json".to_owned()),
                    None,
                    "not valid JSON at line 1, column 1",
                ),
            },
            user: LayerRead::Read(user_applied),
        };

        let merged = merge_layers(&state, &ConfigDisplay::default_roam());
        assert_eq!(merged.effective["listen"]["host"], json!("127.0.0.1"));
        assert_eq!(
            config_origin(&state, "/listen/host").unwrap().layer,
            ConfigLayer::DevicePolicy
        );
    }
}

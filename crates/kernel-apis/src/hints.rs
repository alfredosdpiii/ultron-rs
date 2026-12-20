//! `hints.mute` / `hints.unmute` / `hints.muted` (the request side of `ultron/rlm/hints.ts`): per-lane hint mutes,
//! persisted in the module document `{version: 1, lanes: {<lane>: {muted, fired}}}`.

use crate::store::read_versioned;
use crate::util::JsonExt;
use kernel::store::DocumentStore;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

pub const HINT_TAGS: &[&str] = &[
    "stuck-loop",
    "job-detached",
    "blocked-on-job",
    "poll-loop",
    "repeated-failure",
    "repeated-cell",
    "large-read",
    "output-truncated",
];

pub struct HintsModule {
    store: Arc<dyn DocumentStore>,
    /// `None` until loaded; lane → {muted, fired}.
    lanes: Mutex<Option<JsonMap>>,
}

fn tags(value: Option<&JsonValue>) -> Result<Vec<String>, String> {
    let items = value
        .and_then(JsonValue::as_array)
        .filter(|items| !items.is_empty())
        .ok_or("hint tags must be one or more strings")?;
    items
        .iter()
        .map(|tag| match tag.as_str() {
            Some(tag) if HINT_TAGS.contains(&tag) => Ok(tag.to_string()),
            _ => Err(format!(
                "Unknown hint tag {}; tags: {}",
                jsrt::json::stringify(tag),
                HINT_TAGS.join(", ")
            )),
        })
        .collect()
}

impl HintsModule {
    pub fn new(store: Arc<dyn DocumentStore>) -> Self {
        Self {
            store,
            lanes: Mutex::new(None),
        }
    }

    fn load(&self, lanes: &mut Option<JsonMap>) -> Result<(), String> {
        if lanes.is_some() {
            return Ok(());
        }

        let saved = read_versioned("ultron.module/hints", self.store.read()?, "version")?;
        let mut loaded = JsonMap::new();
        let saved_lanes = saved
            .as_ref()
            .and_then(|saved| saved.get("lanes"))
            .and_then(JsonValue::as_object);

        if let Some(saved_lanes) = saved_lanes {
            for (lane, entry) in saved_lanes {
                loaded.insert(lane.clone(), normalize_lane_entry(entry));
            }
        }

        *lanes = Some(loaded);
        Ok(())
    }
}

fn normalize_lane_entry(entry: &JsonValue) -> JsonValue {
    let muted: Vec<JsonValue> = entry
        .at("muted")
        .as_array()
        .map_or_else(Default::default, |items| items.iter().filter(|tag| tag.is_string()).cloned().collect());
    let fired = entry
        .get("fired")
        .filter(|fired| fired.is_object())
        .cloned()
        .unwrap_or(json!({}));

    json!({"muted": muted, "fired": fired})
}

impl HintsModule {

    pub fn start(&self) -> Result<(), String> {
        self.load(&mut jsrt::sync::lock(&self.lanes))
    }

    pub fn muted(&self, lane: &str) -> Vec<String> {
        let mut lanes = jsrt::sync::lock(&self.lanes);
        if self.load(&mut lanes).is_err() {
            return Vec::new();
        }
        lanes
            .as_ref()
            .and_then(|lanes| lanes.get(lane))
            .and_then(|entry| entry.at("muted").as_array())
            .map_or_else(Default::default, |items| {
                items
                    .iter()
                    .filter_map(|tag| tag.as_str().map(str::to_string))
                    .collect()
            })
    }

    pub fn handle(
        &self,
        kind: &str,
        payload: &JsonMap,
        lane: &str,
    ) -> Result<JsonValue, String> {
        let mut guard = jsrt::sync::lock(&self.lanes);
        self.load(&mut guard)?;
        let lanes = guard.as_mut().expect("loaded");
        let requested = if kind == "hints.muted" {
            Vec::new()
        } else {
            tags(payload.get("tags"))?
        };
        if !lanes.contains_key(lane) {
            lanes.insert(lane.to_string(), json!({"muted": [], "fired": {}}));
        }
        let entry = lanes.get_mut(lane).expect("inserted");
        let mut muted: Vec<String> = entry.at("muted").as_array().map_or_else(Default::default, |items| {
            items
                .iter()
                .filter_map(|tag| tag.as_str().map(str::to_string))
                .collect()
        });
        match kind {
            "hints.mute" => {
                muted.extend(requested);
                muted.sort();
                muted.dedup();
            }
            "hints.unmute" => muted.retain(|tag| !requested.contains(tag)),
            "hints.muted" => {}
            _ => return Err(kernel::ops::not_wired(kind)),
        }
        entry.set("muted", json!(muted));
        if kind != "hints.muted" {
            let document = json!({"version": 1, "lanes": &*lanes});
            let _ = self.store.write(&document);
        }
        Ok(json!({"muted": muted}))
    }
}

impl HintsModule {
    /// The first candidate `lane` has not muted or spent (`max` per tag), counted as fired and journaled, as its
    /// hint line; `None` when every candidate is muted or spent. While the loop detector handles a stuck phase
    /// (`stuck`), the narrower `repeated-failure` hint gives way.
    pub fn fire(
        &self,
        lane: &str,
        candidates: &[(&'static str, String)],
        max: u64,
        stuck: bool,
    ) -> Option<String> {
        let mut guard = jsrt::sync::lock(&self.lanes);
        self.load(&mut guard).ok()?;
        let lanes = guard.as_mut().expect("loaded");
        if !lanes.contains_key(lane) {
            lanes.insert(lane.to_string(), json!({"muted": [], "fired": {}}));
        }
        let entry = lanes.get_mut(lane).expect("inserted");
        let usable = |entry: &JsonValue, tag: &str| {
            let muted = entry
                .at("muted")
                .as_array()
                .is_some_and(|m| m.iter().any(|t| t.as_str() == Some(tag)));
            !muted && entry.at("fired").at(tag).as_u64().unwrap_or(0) < max
        };
        let stuck = stuck && usable(entry, "stuck-loop");
        for (tag, text) in candidates {
            if !usable(entry, tag) || (stuck && *tag == "repeated-failure") {
                continue;
            }
            let fired = entry.at("fired").at(tag).as_u64().unwrap_or(0) + 1;
            if let Some(fired_map) = entry.get_mut("fired") {
                fired_map.set(tag, fired.into());
            }
            let document = json!({"version": 1, "lanes": &*lanes});
            let _ = self.store.write(&document);
            return Some(format!(
                "[hint:{tag}] {text} (Mute this hint: `await hints.mute(\"{tag}\")`.)"
            ));
        }
        None
    }
}

impl crate::ApiModule for HintsModule {
    fn prefixes(&self) -> &[&str] {
        &["hints."]
    }

    fn start(&self, _host: &dyn crate::TaskHost) -> Result<(), String> {
        HintsModule::start(self)
    }

    fn handle(&self, request: &crate::Request<'_>) -> Result<JsonValue, String> {
        HintsModule::handle(self, request.kind, request.payload, request.lane)
    }
}

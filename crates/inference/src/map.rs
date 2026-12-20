//! `rlm.map`, `rlm.models`, and frame-model settings. `Frames` wraps `Inference`:
//! a map runs one frame per item (up to `concurrency` at once, results in order)
//! under one shared budget node.

use super::{Inference, fields, json_obj, optional_integer};
use kernel::{HostHandler, Signal};
use std::collections::HashMap;
use std::sync::Arc;
use ultron_json::{JsonMap, JsonValue};

const MAX_MAP_FRAMES: usize = 10_000;
const MAX_CONCURRENCY: u64 = 16;
const MAP_TOKENS_ENV: &str = "ULTRON_RLM_MAP_TOKENS";

/// Environment variables frames read (frame model, review model, map token cap).
pub fn frame_env(var: &dyn Fn(&str) -> Option<String>) -> HashMap<String, String> {
    [
        config::env::RLM_FRAME_MODEL_ENV,
        config::env::REVIEW_MODEL_ENV,
        MAP_TOKENS_ENV,
    ]
    .into_iter()
    .filter_map(|key| var(key).map(|value| (key.to_string(), value)))
    .collect()
}

/// Bounded-inference API description for the model's runtime guide.
pub const INFERENCE_PROMPT: &str = concat!(
    "Large inputs stay out of your context as handles; ",
    "examples: `help(rlm.load)`, `help(rlm.map)`.\n",
    "- `h = await rlm.load(path_or_text)`: `h.search(regex)`, `h.count(regex)`, ",
    "`h.lines(a, b)`, `h.chunks(n)`; views print their text.\n",
    "- `await rlm.infer(task, context=[views], contract=T, ",
    "budget=Budget(calls, tokens, depth))`: one private sub-model call ",
    "(no transcript, no tools), contract-validated and re-asked; ",
    "running out returns a falsy `Incomplete`.\n",
    "- `await rlm.map(task, items, contract=T)`: one frame per item, in order, ",
    "under one shared budget (`budget=Budget(tokens=...)` caps it).\n",
    "- Every frame is a model request: filter with code first, give each frame ",
    "only the passage it must judge, and compute exact numbers in Python.",
);

/// Saved model settings (`/settings -> Models`), read per request so changes apply immediately.
#[derive(Clone, Debug, Default)]
pub struct ModelSettings {
    pub frame_model: Option<String>,
    pub frame_thinking: Option<String>,
    pub child_model: Option<String>,
    pub review_model: Option<String>,
    /// Token limit of a top-level map that sets none (`None`: no limit).
    pub map_tokens: Option<u64>,
}

/// Serves `rlm.map`, `rlm.models`, and frame-model defaults for `rlm.infer`.
pub struct Frames {
    inference: Inference,
    env: HashMap<String, String>,
    settings: Box<dyn Fn() -> ModelSettings + Send + Sync>,
}

impl Frames {
    pub fn new(
        inference: Inference,
        env: HashMap<String, String>,
        settings: impl Fn() -> ModelSettings + Send + Sync + 'static,
    ) -> Self {
        Self {
            inference,
            env,
            settings: Box::new(settings),
        }
    }

    fn env_model(&self, name: &str) -> Option<String> {
        config::env::env_model(&|key| self.env.get(key).cloned(), name)
    }

    fn frame_model(&self, settings: &ModelSettings) -> JsonValue {
        match (
            self.env_model(config::env::RLM_FRAME_MODEL_ENV),
            &settings.frame_model,
        ) {
            (Some(model), _) => json_obj([
                ("model", JsonValue::from(model)),
                ("source", JsonValue::from("env")),
                ("env", JsonValue::from(config::env::RLM_FRAME_MODEL_ENV)),
            ]),
            (None, Some(model)) => json_obj([
                ("model", JsonValue::from(model.clone())),
                ("source", JsonValue::from("setting")),
            ]),
            (None, None) => json_obj([("source", JsonValue::from("session"))]),
        }
    }

    fn models(&self) -> JsonValue {
        let settings = (self.settings)();
        let frame = self.frame_model(&settings);
        let review = match (
            self.env_model(config::env::REVIEW_MODEL_ENV),
            &settings.review_model,
        ) {
            (Some(model), _) => json_obj([
                ("model", JsonValue::from(model)),
                ("source", JsonValue::from("env")),
                ("env", JsonValue::from(config::env::REVIEW_MODEL_ENV)),
            ]),
            (None, Some(model)) => json_obj([
                ("model", JsonValue::from(model.clone())),
                ("source", JsonValue::from("setting")),
            ]),
            (None, None) => match frame.get("model") {
                Some(model) => json_obj([
                    ("model", model.clone()),
                    ("source", JsonValue::from("frame")),
                ]),
                None => frame.clone(),
            },
        };
        let child = match &settings.child_model {
            Some(model) => json_obj([
                ("model", JsonValue::from(model.clone())),
                ("source", JsonValue::from("setting")),
            ]),
            None => json_obj([("source", JsonValue::from("session"))]),
        };
        let frame_thinking = settings
            .frame_thinking
            .map_or(JsonValue::Null, JsonValue::from);

        json_obj([
            ("frame", frame),
            ("review", review),
            ("child", child),
            ("frameThinking", frame_thinking),
        ])
    }

    fn default_map_tokens(&self) -> Option<u64> {
        let parsed = self
            .env
            .get(MAP_TOKENS_ENV)
            .map(|raw| jsrt::string::trim(raw).parse::<f64>());
        match parsed {
            Some(Ok(num)) if num > 0.0 && jsrt::number::is_safe_integer(num) => Some(num as u64),
            _ => (self.settings)().map_tokens,
        }
    }

    fn defaults(&self, payload: &mut JsonMap) {
        let settings = (self.settings)();
        let depth = payload
            .get("budget")
            .and_then(|budget| budget.get("depth"))
            .filter(|val| !val.is_null());

        let model_unset = payload.get("model").is_none_or(JsonValue::is_null);
        let depth_is_one = depth.is_none_or(|val| val.as_f64() == Some(1.0));
        if model_unset
            && depth_is_one
            && let Some(model) = self.frame_model(&settings).get("model")
        {
            payload.insert("model".into(), model.clone());
        }

        let thinking_unset = payload.get("thinking").is_none_or(JsonValue::is_null);
        if thinking_unset
            && let Some(level) = settings.frame_thinking
        {
            payload.insert("thinking".into(), JsonValue::from(level));
        }
    }

    fn parse_map_frames(payload: &JsonMap) -> Result<(Vec<JsonValue>, u64), String> {
        fields(
            payload,
            &[
                "frames",
                "prefix",
                "contract",
                "budget",
                "model",
                "max_repairs",
                "concurrency",
                "timeout_ms",
                "thinking",
                "session_id",
            ],
        )?;

        let items = match payload.get("frames") {
            Some(JsonValue::Array(items)) => items.clone(),
            _ => return Err("frames must be a list".into()),
        };
        if items.len() > MAX_MAP_FRAMES {
            return Err(format!("rlm.map takes at most {MAX_MAP_FRAMES} frames"));
        }

        let concurrency =
            optional_integer(payload.get("concurrency"), "concurrency", 1, MAX_CONCURRENCY)?
                .unwrap_or(8);
        Ok((items, concurrency))
    }

    fn parse_map_requests<'a>(
        &self,
        items: &'a [JsonValue],
        depth: u64,
    ) -> Result<Vec<(&'a str, Vec<super::View>)>, String> {
        let mut requests = Vec::with_capacity(items.len());
        for item in items {
            let item = item.as_object().ok_or("frame must be an object")?;
            let task = Inference::task_of(item)?;
            let views = self.inference.views(item.get("context"), depth)?;
            requests.push((task, views));
        }
        Ok(requests)
    }

    fn map(&self, payload: &mut JsonMap, signal: &Signal) -> Result<JsonValue, String> {
        let (items, concurrency) = Self::parse_map_frames(payload)?;
        self.defaults(payload);

        let inference = &self.inference;
        let (mut options, admission) = inference.options(payload, self.default_map_tokens())?;
        options.prefix = inference.views(payload.get("prefix"), 1)?;
        let requests = self.parse_map_requests(&items, options.depth)?;

        if options.depth > 1 && !inference.session.has_tasks() {
            return Err(format!(
                "budget depth {} needs frames that run code (the rlm tool), which this host does not run yet",
                options.depth
            ));
        }

        let session = &inference.session;
        let options = Arc::new(options);
        let budget = Arc::new(session.budget(&admission));
        let batch_len = items.len();
        let mut frames = Vec::with_capacity(batch_len);
        for (task, views) in requests {
            let live = session.admit(
                &budget,
                &options,
                &inference.engine,
                &admission,
                task,
                views,
                "map",
                batch_len,
            );
            frames.push(live);
        }

        if !options.prefix.is_empty() && frames.len() > 1 && concurrency > 1 {
            session.run_frame(&frames[0], &inference.lane, signal);
            session.run_frames_concurrent(&frames[1..], &inference.lane, signal, concurrency as usize);
        } else {
            session.run_frames_concurrent(&frames, &inference.lane, signal, concurrency as usize);
        }

        let mut total_input = 0u64;
        let mut total_output = 0u64;
        let mut total_cost = 0.0_f64;
        let results: Vec<JsonValue> = frames
            .iter()
            .map(|frame| {
                let (input, output, cost) = session.measured(frame);
                total_input += input;
                total_output += output;
                total_cost += cost;
                session.observation(frame)
            })
            .collect();

        let usage = jsrt::json::normalize_numbers(json_obj([
            ("input_tokens", JsonValue::from(total_input)),
            ("output_tokens", JsonValue::from(total_output)),
            ("cost", jsrt::json::number(total_cost)),
        ]));

        Ok(json_obj([
            ("results", JsonValue::Array(results)),
            ("budget", session.budget_reply(&budget)),
            ("usage", usage),
        ]))
    }
}

impl HostHandler for Frames {
    fn handle(
        &self,
        kind: &str,
        mut payload: JsonMap,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        match kind {
            "rlm.map" => self.map(&mut payload, signal),
            "rlm.models" => Ok(self.models()),
            "rlm.infer" => {
                self.defaults(&mut payload);
                self.inference.handle(kind, payload, signal)
            }
            _ => self.inference.handle(kind, payload, signal),
        }
    }
}

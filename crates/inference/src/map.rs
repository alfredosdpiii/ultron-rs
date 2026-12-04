//! `rlm.map`, `rlm.models` and the frame-model settings (inference.ts, model-settings.ts). `Frames` wraps
//! `Inference`: a map runs one frame per item (up to `concurrency` at once, results in order) under one shared budget node (a top-level map without a
//! token limit gets `ULTRON_RLM_MAP_TOKENS`, else `rlm.mapTokens`, else none; TypeScript's default is 500,000); every
//! frame's first call is held at admission, so the shared pool decides deterministically which frames run. Code-free frames that name no model take
//! ULTRON_RLM_FRAME_MODEL, else `rlm.frameModel`; `rlm.frameThinking` is the default thinking level.

use super::{Inference, fields, optional_integer};
use kernel::{HostHandler, Signal};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_MAP_FRAMES: usize = 10_000;
const MAX_CONCURRENCY: u64 = 16;
const MAP_TOKENS_ENV: &str = "ULTRON_RLM_MAP_TOKENS";

/// The variables frames read (the frame and review models, the map token cap), with their values in `var`.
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

/// The bounded-inference API description for the model's runtime guide.
pub const INFERENCE_PROMPT: &str = "Large inputs stay out of your context as handles; examples: `help(rlm.load)`, `help(rlm.map)`.
- `h = await rlm.load(path_or_text)`: `h.search(regex)`, `h.count(regex)`, `h.lines(a, b)`, `h.chunks(n)`; views print their text.
- `await rlm.infer(task, context=[views], contract=T, budget=Budget(calls, tokens, depth))`: one private sub-model call (no transcript, no tools), contract-validated and re-asked; running out returns a falsy `Incomplete`.
- `await rlm.map(task, items, contract=T)`: one frame per item, in order, under one shared budget (`budget=Budget(tokens=...)` caps it).
- Every frame is a model request: filter with code first, give each frame only the passage it must judge, and compute exact numbers in Python.";

/// The saved model settings (`/settings -> Models`), read for every request so a change applies to the next frame.
#[derive(Clone, Debug, Default)]
pub struct ModelSettings {
    pub frame_model: Option<String>,
    pub frame_thinking: Option<String>,
    pub child_model: Option<String>,
    pub review_model: Option<String>,
    /// `rlm.mapTokens`: the token limit of a top-level map that sets none (None: no limit).
    pub map_tokens: Option<u64>,
}

/// Serves `rlm.map`, `rlm.models` and the frame-model defaults of `rlm.infer`; everything else goes to `inference`.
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

    /// `effectiveFrameModel` as `{model?, source, env?}`.
    fn frame_model(&self, settings: &ModelSettings) -> Value {
        match (self.env_model(config::env::RLM_FRAME_MODEL_ENV), &settings.frame_model) {
            (Some(model), _) => json!({"model": model, "source": "env", "env": config::env::RLM_FRAME_MODEL_ENV}),
            (None, Some(model)) => json!({"model": model, "source": "setting"}),
            (None, None) => json!({"source": "session"}),
        }
    }

    /// `rlm.models`: the models frames, /review frames and sub-agents take when a call names none, and why.
    fn models(&self) -> Value {
        let settings = (self.settings)();
        let frame = self.frame_model(&settings);
        let review = match (self.env_model(config::env::REVIEW_MODEL_ENV), &settings.review_model) {
            (Some(model), _) => json!({"model": model, "source": "env", "env": config::env::REVIEW_MODEL_ENV}),
            (None, Some(model)) => json!({"model": model, "source": "setting"}),
            (None, None) => match frame.get("model") {
                Some(model) => json!({"model": model, "source": "frame"}),
                None => frame.clone(),
            },
        };
        let child = match &settings.child_model {
            Some(model) => json!({"model": model, "source": "setting"}),
            None => json!({"source": "session"}),
        };
        json!({"frame": frame, "review": review, "child": child, "frameThinking": settings.frame_thinking})
    }

    /// `defaultMapTokens`: ULTRON_RLM_MAP_TOKENS when it is a positive safe integer (JS `Number`), else the
    /// `rlm.mapTokens` setting (TypeScript: 500,000), else no limit.
    fn default_map_tokens(&self) -> Option<u64> {
        let value = self
            .env
            .get(MAP_TOKENS_ENV)
            .map(|v| jsrt::string::trim(v).parse::<f64>());
        match value {
            Some(Ok(n)) if n > 0.0 && jsrt::number::is_safe_integer(n) => Some(n as u64),
            _ => (self.settings)().map_tokens,
        }
    }

    /// A code-free frame (depth 1) that names no model takes the frame model; no `thinking=` takes `rlm.frameThinking`.
    fn defaults(&self, payload: &mut Map<String, Value>) {
        let settings = (self.settings)();
        let depth = payload
            .get("budget")
            .and_then(|b| b.get("depth"))
            .filter(|d| !d.is_null());
        let unset = |payload: &Map<String, Value>, key: &str| payload.get(key).is_none_or(Value::is_null);
        if unset(payload, "model")
            && depth.is_none_or(|d| d.as_f64() == Some(1.0))
            && let Some(model) = self.frame_model(&settings).get("model")
        {
            payload.insert("model".into(), model.clone());
        }
        if unset(payload, "thinking")
            && let Some(level) = settings.frame_thinking
        {
            payload.insert("thinking".into(), level.into());
        }
    }

    fn parse_map_frames(payload: &Map<String, Value>) -> Result<(Vec<Value>, u64), String> {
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
            Some(Value::Array(items)) => items.clone(),
            _ => return Err("frames must be a list".into()),
        };
        if items.len() > MAX_MAP_FRAMES {
            return Err(format!("rlm.map takes at most {MAX_MAP_FRAMES} frames"));
        }
        let concurrency = optional_integer(payload.get("concurrency"), "concurrency", 1, MAX_CONCURRENCY)?.unwrap_or(8);
        Ok((items, concurrency))
    }

    fn parse_map_requests<'a>(
        &self,
        items: &'a [Value],
        depth: u64,
    ) -> Result<Vec<(&'a str, Vec<super::View>)>, String> {
        let mut requests = Vec::with_capacity(items.len());
        for item in items {
            let item = item.as_object().ok_or("frame must be an object")?;
            let task = Inference::task_of(item)?;
            requests.push((task, self.inference.views(item.get("context"), depth)?));
        }
        Ok(requests)
    }

    fn map(&self, payload: &mut Map<String, Value>, signal: &Signal) -> Result<Value, String> {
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
        let frames: Vec<_> = requests
            .into_iter()
            .map(|(task, views)| {
                session.admit(
                    &budget,
                    &options,
                    &inference.engine,
                    &admission,
                    task,
                    views,
                    "map",
                    items.len(),
                )
            })
            .collect();
        if !options.prefix.is_empty() && frames.len() > 1 && concurrency > 1 {
            session.run_frame(&frames[0], &inference.lane, signal);
            run_concurrent(&frames[1..], concurrency as usize, |frame| {
                session.run_frame(frame, &inference.lane, signal);
            });
        } else {
            run_concurrent(&frames, concurrency as usize, |frame| {
                session.run_frame(frame, &inference.lane, signal);
            });
        }
        let mut usage = (0, 0, 0.0);
        let results: Vec<Value> = frames
            .iter()
            .map(|frame| {
                let measured = session.measured(frame);
                usage = (usage.0 + measured.0, usage.1 + measured.1, usage.2 + measured.2);
                session.observation(frame)
            })
            .collect();
        Ok(json!({
            "results": results,
            "budget": session.budget_reply(&budget),
            "usage": jsrt::json::normalize_numbers(json!({"input_tokens": usage.0, "output_tokens": usage.1, "cost": usage.2})),
        }))
    }
}

fn run_concurrent<T: Sync>(items: &[T], concurrency: usize, work: impl Fn(&T) + Sync) {
    let next = AtomicUsize::new(0);
    let worker = || {
        while let Some(item) = items.get(next.fetch_add(1, Ordering::SeqCst)) {
            work(item);
        }
    };
    let workers = concurrency.min(items.len());
    std::thread::scope(|scope| {
        for _ in 1..workers {
            scope.spawn(worker);
        }
        worker();
    });
}

impl HostHandler for Frames {
    fn handle(&self, kind: &str, mut payload: Map<String, Value>, signal: &Signal) -> Result<Value, String> {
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

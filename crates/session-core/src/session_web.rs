//! `web.*` host module: routes `web.search`, `web.fetch`, and `web.status` from the RLM REPL
//! through the session's active provider's native search backend (with DuckDuckGo/HTTP fallback).

use crate::json_ext::JsonExt;
use crate::compose::Config;
use crate::request_keys::Keys;
use ai::Model;
use ai::web_search::{DEFAULT_MAX_RESULTS, SearchMode, SearchOptions, SearchTarget, capability_for};
use jsrt::sync;
use kernel::Signal;
use kernel_apis::{ApiModule, Request};
use ultron_json::{JsonValue as Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const SEARCH_CONFIG_FILE: &str = "search-config.json";

/// Persisted web search configuration in `<agent_dir>/search-config.json`.
#[derive(Clone, Debug)]
pub struct SearchConfig {
    pub enabled: bool,
    pub mode: SearchMode,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: SearchMode::Auto,
        }
    }
}

/// Reads `<agent_dir>/search-config.json`, falling back to defaults if absent.
pub fn load_search_config(agent_dir: &Path) -> SearchConfig {
    let path = agent_dir.join(SEARCH_CONFIG_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return SearchConfig::default();
    };
    let Ok(val) = ultron_json::from_json_str::<Value>(&text) else {
        return SearchConfig::default();
    };
    let enabled = val.at("enabled").as_bool().unwrap_or(true);
    let mode = val.at("mode")
        .as_str()
        .and_then(SearchMode::parse)
        .unwrap_or(SearchMode::Auto);
    SearchConfig { enabled, mode }
}

/// Host module serving `web.search`, `web.fetch`, and `web.status`.
pub struct WebModule {
    config: Arc<Config>,
    root_model: Arc<Mutex<Model>>,
    keys: Keys,
}

impl WebModule {
    pub fn new(config: Arc<Config>, root_model: Arc<Mutex<Model>>, keys: Keys) -> Self {
        Self {
            config,
            root_model,
            keys,
        }
    }

    fn current_target(&self) -> (Model, SearchTarget) {
        let model = sync::lock(&self.root_model).clone();
        let api_key = self.keys.request_key(&model.provider);
        let env: BTreeMap<String, String> = self.config.child_env().into_iter().collect();
        let base_url = (!model.base_url.trim().is_empty()).then(|| model.base_url.clone());
        let target = SearchTarget {
            provider: model.provider.clone(),
            model: model.id.clone(),
            api_key,
            base_url,
            cwd: PathBuf::from(&self.config.cwd),
            env,
        };
        (model, target)
    }

    fn run_cancellable<T, F>(&self, signal: &Signal, fut: F) -> Result<T, String>
    where
        F: std::future::Future<Output = Result<T, String>>,
    {
        if signal.is_aborted() {
            return Err("web request cancelled".into());
        }
        let cancel_signal = signal.clone();
        ultron_async::block_on(async move {
            let mut fut = std::pin::pin!(fut);
            let mut cancel = std::pin::pin!(async move {
                while !cancel_signal.is_aborted() {
                    ultron_async::time::sleep(Duration::from_millis(50)).await;
                }
            });
            std::future::poll_fn(|cx| {
                if let std::task::Poll::Ready(res) = fut.as_mut().poll(cx) {
                    return std::task::Poll::Ready(res);
                }
                if cancel.as_mut().poll(cx).is_ready() {
                    return std::task::Poll::Ready(Err("web request cancelled".into()));
                }
                std::task::Poll::Pending
            })
            .await
        })
    }

    fn prepare_web_request<'a>(
        &self,
        req: &'a Request<'_>,
        label: &str,
        kind: &str,
        field: &str,
    ) -> Result<(&'a str, SearchMode, SearchTarget), String> {
        let cfg = load_search_config(&self.config.agent_dir);
        if !cfg.enabled {
            return Err(format!("{label} is disabled (enable with `/search on`)"));
        }
        let value = req
            .payload
            .get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .ok_or_else(|| format!("{kind} requires a non-empty string `{field}`"))?;
        let mode = req
            .payload
            .get("backend")
            .and_then(Value::as_str)
            .and_then(SearchMode::parse)
            .unwrap_or(cfg.mode);
        let (_, target) = self.current_target();
        Ok((value, mode, target))
    }

    fn handle_search(&self, req: &Request<'_>) -> Result<Value, String> {
        let (query, mode, target) = self.prepare_web_request(req, "Web search", "web.search", "query")?;
        let max_results = req
            .payload
            .get("max_results")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_MAX_RESULTS, |n| (n as usize).clamp(1, 20));
        let options = SearchOptions { max_results, mode };
        let result = self.run_cancellable(req.signal, ai::web_search::search(query, &target, &options))?;
        Ok(ultron_json::JsonEncode::to_json(&result))
    }

    fn handle_fetch(&self, req: &Request<'_>) -> Result<Value, String> {
        let (url, mode, target) = self.prepare_web_request(req, "Web fetch", "web.fetch", "url")?;
        let result = self.run_cancellable(req.signal, ai::web_search::fetch(url, &target, mode))?;
        Ok(ultron_json::JsonEncode::to_json(&result))
    }

    fn handle_status(&self) -> Value {
        let cfg = load_search_config(&self.config.agent_dir);
        let (model, target) = self.current_target();
        let cap = capability_for(&model.provider);
        let cli_auth = matches!(
            model.provider.as_str(),
            "claude-subscription" | "claude-code" | "antigravity" | "antigravity-cli"
        );
        json!({
            "enabled": cfg.enabled,
            "mode": cfg.mode.as_str(),
            "provider": model.provider,
            "model": model.id,
            "hasAuth": target.api_key.is_some() || cli_auth,
            "nativeSearch": cap.is_some_and(|c| c.native_search),
            "nativeFetch": cap.is_some_and(|c| c.native_fetch),
            "backend": cap.map_or("ddg", |c| c.backend_label),
            "supportedProviders": ai::web_search::provider_capabilities().to_vec(),
        })
    }
}

impl ApiModule for WebModule {
    fn prefixes(&self) -> &[&str] {
        &["web."]
    }

    fn handle(&self, request: &Request<'_>) -> Result<Value, String> {
        match request.kind {
            "web.search" => self.handle_search(request),
            "web.fetch" => self.handle_fetch(request),
            "web.status" => Ok(self.handle_status()),
            other => Err(format!("Unknown web request \"{other}\"")),
        }
    }
}

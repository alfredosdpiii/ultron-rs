//! The user's `models.json` providers and models over the built-in catalog: custom providers and
//! models, built-in overrides, composition errors, availability checks, and request auth.

use crate::model_config::ModelConfig;
use ai_types::env::{EnvSource, ProviderEnv};
use ai_types::options::{ProviderHeaders, SimpleStreamOptions};
use ai_types::Model;
use config::radius::DEFAULT_RADIUS_GATEWAY;
use std::path::Path;
use std::sync::Arc;
use ultron_json::{JsonDecode, JsonEncode, JsonMap, JsonValue, json_object};

pub use ai_types::{RequestConfig, StoredAuth, StoredRequestAuth};

/// An environment variable lookup.
pub type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// An environment variable lookup a model keeps for its requests.
pub type SharedLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Merges `override_` headers over `base`, matching header names case-insensitively.
pub fn merge_headers(
    base: Option<&ProviderHeaders>,
    override_: Option<&ProviderHeaders>,
) -> Option<ProviderHeaders> {
    if base.is_none() && override_.is_none() {
        return None;
    }
    let mut merged = base.cloned().unwrap_or_default();
    for (name, value) in override_.into_iter().flatten() {
        let keys_to_remove: Vec<String> = merged
            .keys()
            .filter(|existing| existing.eq_ignore_ascii_case(name))
            .cloned()
            .collect();
        for existing in keys_to_remove {
            merged.shift_remove(&existing);
        }
        merged.insert(name.clone(), value.clone());
    }
    Some(merged)
}

/// Resolves `RequestConfig` headers for `key` using the stored lookup.
pub fn request_config_headers(
    config: &RequestConfig,
    provider: &str,
    key: Option<&str>,
) -> Result<Option<ProviderHeaders>, String> {
    request_config_headers_in(config, provider, key, None, None)
}

/// Resolves `RequestConfig` headers with optional provider/model env overlays.
pub fn request_config_headers_in(
    config: &RequestConfig,
    provider: &str,
    key: Option<&str>,
    provider_env: Option<&ProviderEnv>,
    model_env: Option<&ProviderEnv>,
) -> Result<Option<ProviderHeaders>, String> {
    let base = |name: &str| config.lookup.as_ref().and_then(|lookup| lookup(name));
    let overlay = |env: Option<&ProviderEnv>, name: &str| {
        env.and_then(|map| map.get(name))
            .filter(|val| !val.is_empty())
            .cloned()
            .or_else(|| base(name))
    };
    let provider_lookup = |name: &str| overlay(provider_env, name);
    let model_lookup = |name: &str| overlay(model_env, name);
    request_config_headers_with_env(config, provider, key, &provider_lookup, &model_lookup)
}

fn request_config_headers_with(
    config: &RequestConfig,
    provider: &str,
    key: Option<&str>,
    lookup: Lookup<'_>,
) -> Result<Option<ProviderHeaders>, String> {
    request_config_headers_with_env(config, provider, key, lookup, lookup)
}

fn request_config_headers_with_env(
    config: &RequestConfig,
    provider: &str,
    key: Option<&str>,
    lookup: Lookup<'_>,
    model_lookup: Lookup<'_>,
) -> Result<Option<ProviderHeaders>, String> {
    let mut headers = resolve_headers_or_err(
        &config.provider_headers,
        &format!("provider \"{}\"", config.provider),
        lookup,
    )
    .map_err(|err| auth_failed(provider, &err))?;

    if config.auth_header {
        let resolved_key = key
            .filter(|val| !val.is_empty())
            .ok_or_else(|| auth_failed(provider, "authHeader requires a resolved API key"))?;
        headers
            .get_or_insert_default()
            .insert("Authorization".into(), Some(format!("Bearer {resolved_key}")));
    }

    let model = resolve_headers_or_err(
        &config.model_headers,
        &format!("model \"{}/{}\"", config.provider, config.model),
        model_lookup,
    )?;
    Ok(merge_headers(headers.as_ref(), model.as_ref()))
}

fn auth_failed(provider: &str, cause: &str) -> String {
    format!("API key auth failed for provider {provider}: {cause}")
}

fn stored_request_auth(model: &Model) -> Option<StoredRequestAuth> {
    (model.request.as_ref()?.stored_auth.as_ref()?)()
}

fn options_with(
    model: &Model,
    options: &SimpleStreamOptions,
    stored: Option<&StoredRequestAuth>,
) -> Result<Option<SimpleStreamOptions>, String> {
    let Some(request) = &model.request else {
        return Ok(None);
    };
    let env = stored.and_then(|auth| auth.env.as_ref());
    let model_env = match (env, options.base.env.as_ref()) {
        (Some(stored_env), Some(own_env)) => {
            let mut merged = stored_env.clone();
            merged.extend(
                own_env
                    .iter()
                    .map(|(key, val)| (key.clone(), val.clone())),
            );
            Some(merged)
        }
        (stored_env, own_env) => stored_env.or(own_env).cloned(),
    };

    let configured = request_config_headers_in(
        request,
        &model.provider,
        options.base.api_key.as_deref(),
        env,
        model_env.as_ref(),
    )?;
    let auth = merge_headers(
        stored.and_then(|item| item.headers.as_ref()),
        configured.as_ref(),
    );
    if auth.is_none() && env.is_none() {
        return Ok(None);
    }

    let mut prepared = options.clone();
    prepared.base.headers = merge_headers(auth.as_ref(), prepared.base.headers.as_ref());
    if let Some(stored_env) = env {
        let mut merged = stored_env.clone();
        merged.extend(prepared.base.env.take().unwrap_or_default());
        prepared.base.env = Some(merged);
    }
    Ok(Some(prepared))
}

fn model_with(model: &Model, stored: Option<&StoredRequestAuth>) -> Option<Model> {
    let base_url = stored?.base_url.clone()?;
    let mut updated = model.clone();
    updated.base_url = base_url;
    Some(updated)
}

/// Resolves stored OAuth overrides and configured headers for a single request.
pub fn prepare_request(
    model: &Model,
    options: &SimpleStreamOptions,
) -> Result<(Option<Model>, Option<SimpleStreamOptions>), String> {
    let stored = stored_request_auth(model);
    let routed = model_with(model, stored.as_ref());
    let prepared = options_with(model, options, stored.as_ref())?;
    Ok((routed, prepared))
}

/// Request auth for one model: the API key and headers its requests carry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RequestAuth {
    pub api_key: Option<String>,
    pub headers: Option<ProviderHeaders>,
}

/// `models.json` composed over the built-in catalog, plus stored remote/Radius catalogs.
#[derive(Clone, Debug, Default)]
pub struct ModelRegistry {
    config: ModelConfig,
    stored: JsonMap,
}

impl ModelRegistry {
    pub fn new(config: ModelConfig) -> Self {
        ModelRegistry {
            config,
            stored: JsonMap::new(),
        }
    }

    /// Loads `models.json` at `path` (`~` expanded against `home`) and `models-store.json` beside it.
    pub fn load(path: &Path, home: &Path) -> Self {
        let mut registry = Self::new(ModelConfig::load_with_home(path.to_str(), home));
        registry.stored = config::models_store::ModelsStore::beside(path).snapshot();
        registry
    }

    /// Returns `(display_name, gateway_url)` if `provider` uses Radius OAuth.
    pub fn radius_gateway(&self, provider: &str) -> Option<(String, String)> {
        let custom = self
            .provider_config(provider)
            .filter(|cfg| cfg.get("oauth").and_then(JsonValue::as_str) == Some("radius"));

        if let Some(cfg) = custom
            && let Some(base_url) = cfg.get("baseUrl").and_then(JsonValue::as_str)
        {
            let trimmed = base_url
                .strip_suffix("/v1/")
                .or_else(|| base_url.strip_suffix("/v1"))
                .unwrap_or(base_url);
            let name = cfg.get("name").and_then(JsonValue::as_str).unwrap_or(provider);
            let normalized = config::radius::normalize_radius_gateway_url(trimmed);
            return Some((name.to_string(), normalized));
        }

        (provider == "radius").then(|| ("Radius".to_string(), DEFAULT_RADIUS_GATEWAY.to_string()))
    }

    fn base_models(&self, provider: &str) -> Vec<Model> {
        let Some((_, gateway)) = self.radius_gateway(provider) else {
            let builtin: Vec<Model> = crate::models::builtin_models(provider).cloned().collect();
            let overlay = crate::model_refresh::remote_overlay(
                provider,
                self.stored.get(provider),
                crate::model_refresh::builtin_generated_at(),
            );
            return crate::model_refresh::merge_models(builtin, overlay);
        };

        let models: Vec<Model> = if gateway == DEFAULT_RADIUS_GATEWAY {
            crate::models::builtin_models("radius")
                .map(|model| Model {
                    provider: provider.to_string(),
                    ..model.clone()
                })
                .collect()
        } else {
            Vec::new()
        };
        let stored = crate::model_refresh::radius_stored(provider, self.stored.get(provider));
        crate::model_refresh::merge_models(models, stored)
    }

    /// Imports legacy OAuth `gatewayConfig` entries for Radius providers lacking a stored catalog.
    pub fn import_legacy_radius(
        &mut self,
        credentials: &JsonValue,
        store: &config::models_store::ModelsStore,
        now: i64,
    ) {
        let providers: Vec<String> = self
            .provider_ids()
            .into_iter()
            .filter(|prov| self.radius_gateway(prov).is_some() && !self.stored.contains_key(prov))
            .collect();
        for provider in providers {
            let Some(credential) = credentials
                .get(&provider)
                .filter(|cred| cred.get("type").and_then(JsonValue::as_str) == Some("oauth"))
            else {
                continue;
            };
            let Some(legacy) = credential
                .get("gatewayConfig")
                .and_then(|cfg| crate::model_refresh::radius_models_from_config(&provider, cfg))
                .filter(|models| !models.is_empty())
            else {
                continue;
            };
            let entry = json_object!("models" => JsonValue::Array(legacy), "checkedAt" => now);
            if store.write(&provider, entry.clone()).is_ok() {
                self.stored.insert(provider, entry);
            }
        }
    }

    pub fn config(&self) -> &ModelConfig {
        &self.config
    }

    fn provider_config(&self, provider: &str) -> Option<&JsonMap> {
        self.config.provider(provider).and_then(JsonValue::as_object)
    }

    /// Built-in providers in catalog order, then `models.json` providers in file order.
    pub fn provider_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = crate::models::builtin_providers()
            .map(str::to_string)
            .collect();
        for id in self.config.provider_ids() {
            if !ids.iter().any(|known| known == id) {
                ids.push(id.to_string());
            }
        }
        ids
    }

    fn compose(&self, provider: &str, config: &JsonMap) -> Result<Vec<Model>, String> {
        compose_over(provider, self.base_models(provider).iter(), config)
    }

    /// Returns a provider's models composed with `models.json`, falling back to built-in on error.
    pub fn models(&self, provider: &str) -> Vec<Model> {
        match self.provider_config(provider) {
            Some(config) => self
                .compose(provider, config)
                .unwrap_or_else(|_| self.base_models(provider)),
            None => self.base_models(provider),
        }
    }

    /// Returns every provider's models in [`ModelRegistry::provider_ids`] order.
    pub fn all_models(&self) -> Vec<Model> {
        self.provider_ids()
            .iter()
            .flat_map(|prov| self.models(prov))
            .collect()
    }

    /// Looks up a single model by `(provider, id)`.
    pub fn find(&self, provider: &str, id: &str) -> Option<Model> {
        let Some(config) = self.provider_config(provider) else {
            return self
                .base_models(provider)
                .into_iter()
                .find(|model| model.id == id)
                .or_else(|| crate::models::builtin_model(provider, id).cloned());
        };

        if let Some(found) = self.models(provider).into_iter().find(|model| model.id == id) {
            return Some(found);
        }

        let dynamic = crate::models::builtin_model(provider, id)?;
        let composed = compose_over(provider, std::iter::once(dynamic), config).ok()?;
        composed.into_iter().find(|model| model.id == id)
    }

    /// Resolves CLI `--provider`/`--model` flags, including dynamic providers.
    pub fn resolve_cli(
        &self,
        cli_provider: Option<&str>,
        cli_model: &str,
        cli_thinking: Option<&str>,
        has_auth: &dyn Fn(&str) -> bool,
    ) -> crate::model_resolver::CliModel {
        if let Some(model) = self.resolve_dynamic(cli_provider, cli_model) {
            return crate::model_resolver::CliModel {
                model: Some(model),
                ..Default::default()
            };
        }
        crate::model_resolver::resolve_cli_model(
            cli_provider,
            Some(cli_model),
            cli_thinking,
            &self.all_models(),
            has_auth,
        )
    }

    fn resolve_dynamic(&self, cli_provider: Option<&str>, cli_model: &str) -> Option<Model> {
        [
            crate::claude_subscription_catalog::PROVIDER,
            crate::models::ANTIGRAVITY_PROVIDER,
        ]
        .into_iter()
        .find_map(|dynamic| self.resolve_dynamic_of(dynamic, cli_provider, cli_model))
    }

    fn resolve_dynamic_of(
        &self,
        dynamic: &str,
        cli_provider: Option<&str>,
        cli_model: &str,
    ) -> Option<Model> {
        fn strip_dynamic_prefix<'text>(text: &'text str, dynamic: &str) -> Option<&'text str> {
            let head = text.get(..dynamic.len() + 1)?;
            head.eq_ignore_ascii_case(&format!("{dynamic}/"))
                .then(|| &text[dynamic.len() + 1..])
        }

        let id = match cli_provider {
            Some(prov) if prov.eq_ignore_ascii_case(dynamic) => {
                strip_dynamic_prefix(cli_model, dynamic).unwrap_or(cli_model)
            }
            Some(_) => return None,
            None => strip_dynamic_prefix(cli_model, dynamic)?,
        };
        if self
            .models(dynamic)
            .iter()
            .any(|model| model.id.eq_ignore_ascii_case(id))
        {
            return None;
        }
        self.find(dynamic, id)
    }

    /// Resolves a CLI model reference without auth hints or thinking flags.
    pub fn resolve(&self, cli_provider: Option<&str>, cli_model: &str) -> Result<Model, String> {
        let resolved = self.resolve_cli(cli_provider, cli_model, None, &|_| false);
        match (resolved.model, resolved.error) {
            (Some(model), _) => Ok(model),
            (None, error) => Err(error.unwrap_or_else(|| format!("Model \"{cli_model}\" not found"))),
        }
    }

    /// Returns combined load and per-provider composition errors, if any.
    pub fn error(&self) -> Option<String> {
        let mut errors: Vec<String> = self.config.error().map(str::to_string).into_iter().collect();
        for provider in self.provider_ids() {
            let composed = match self.provider_config(&provider) {
                Some(config) => self.compose(&provider, config).map(|_| ()),
                None => Ok(()),
            };
            if let Err(error) = composed {
                errors.push(format!("Provider \"{provider}\": {error}"));
            }
        }
        (!errors.is_empty()).then(|| errors.join("\n\n"))
    }

    fn raw_key(&self, provider: &str) -> Option<&str> {
        let config = self.provider_config(provider)?;
        self.compose(provider, config).ok()?;
        config.get("apiKey").and_then(JsonValue::as_str)
    }

    /// Returns whether `provider` has configured auth via `models.json`, CLI binary, or `inherited`.
    pub fn auth_configured(&self, provider: &str, lookup: Lookup<'_>, inherited: bool) -> bool {
        match self.raw_key(provider) {
            Some(raw) if config::auth::is_command(raw) => true,
            Some(raw) => config::auth::env_names(raw)
                .iter()
                .all(|name| lookup(name).is_some_and(|val| !val.trim().is_empty())),
            None if provider == crate::claude_code::PROVIDER => {
                crate::claude_code::configured(&EnvSource {
                    lookup,
                    exists: &|path: &Path| path.exists(),
                    home: lookup("HOME").map(std::path::PathBuf::from),
                })
            }
            None => inherited,
        }
    }

    /// Resolves the API key for `provider` from CLI override, `models.json`, or `inherited`.
    pub fn api_key(
        &self,
        provider: &str,
        override_key: Option<&str>,
        lookup: Lookup<'_>,
        inherited: Option<String>,
    ) -> Result<Option<String>, String> {
        if let Some(key) = override_key {
            return Ok(Some(key.to_string()));
        }
        match self.raw_key(provider) {
            Some(raw) => config::auth::resolve_or_err(
                raw,
                &format!("API key for provider \"{provider}\""),
                lookup,
                &[],
            )
            .map(Some)
            .map_err(|err| auth_failed(provider, &err)),
            None => Ok(inherited),
        }
    }

    /// Builds a [`RequestConfig`] for `model` if `models.json` configures its provider.
    pub fn request_config(
        &self,
        model: &Model,
        lookup: Option<SharedLookup>,
    ) -> Option<RequestConfig> {
        let config = self.provider_config(&model.provider)?;
        let mut model_headers = string_pairs(
            config
                .get("modelOverrides")
                .and_then(|overrides| overrides.get(&model.id))
                .and_then(|entry| entry.get("headers")),
        );
        let definition = config
            .get("models")
            .and_then(JsonValue::as_array)
            .and_then(|models| {
                models
                    .iter()
                    .find(|entry| entry.get("id").and_then(JsonValue::as_str) == Some(model.id.as_str()))
            });
        for (key, value) in string_pairs(definition.and_then(|def| def.get("headers"))) {
            match model_headers.iter_mut().find(|(existing, _)| *existing == key) {
                Some(entry) => entry.1 = value,
                None => model_headers.push((key, value)),
            }
        }
        Some(RequestConfig {
            provider: model.provider.clone(),
            model: model.id.clone(),
            provider_headers: string_pairs(config.get("headers")),
            model_headers,
            auth_header: config
                .get("authHeader")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            lookup,
            stored_auth: None,
        })
    }

    /// Attaches a [`RequestConfig`] backed by `lookup` to `model`.
    pub fn for_requests(&self, mut model: Model, lookup: SharedLookup) -> Model {
        model.request = self.request_config(&model, Some(lookup));
        model
    }

    /// Resolves the API key and configured headers for a request to `model`.
    pub fn request_auth(
        &self,
        model: &Model,
        override_key: Option<&str>,
        lookup: Lookup<'_>,
        inherited: Option<String>,
    ) -> Result<Option<RequestAuth>, String> {
        let Some(api_key) = self.api_key(&model.provider, override_key, lookup, inherited)? else {
            return Ok(None);
        };
        let headers = match self.request_config(model, None) {
            Some(request) => {
                request_config_headers_with(&request, &model.provider, Some(&api_key), lookup)?
            }
            None => None,
        };
        Ok(Some(RequestAuth {
            api_key: Some(api_key),
            headers,
        }))
    }
}

fn string_pairs(value: Option<&JsonValue>) -> Vec<(String, String)> {
    value.and_then(JsonValue::as_object).map_or_else(Vec::new, |map| {
        map.iter()
            .filter_map(|(key, val)| Some((key.clone(), val.as_str()?.to_string())))
            .collect()
    })
}

fn compose_over<'a>(
    provider: &str,
    base: impl Iterator<Item = &'a Model>,
    config: &JsonMap,
) -> Result<Vec<Model>, String> {
    let base_values: Vec<JsonValue> = base.map(JsonEncode::to_json).collect();
    let models = apply_models_json(provider, base_values, config)?;
    let overrides = config.get("modelOverrides").and_then(JsonValue::as_object);

    models
        .into_iter()
        .map(|model| {
            let id = model
                .get("id")
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_string();
            let merged = match overrides
                .and_then(|map| map.get(&id))
                .and_then(JsonValue::as_object)
            {
                Some(override_map) => apply_model_override(model, override_map),
                None => model,
            };
            Model::from_json(&merged).map_err(|err| format!("Provider {provider}, model {id}: {err}"))
        })
        .collect()
}

fn get_non_null<'a>(map: &'a JsonMap, key: &str) -> Option<&'a JsonValue> {
    map.get(key).filter(|val| !val.is_null())
}

fn set_optional(map: &mut JsonMap, key: &str, value: Option<JsonValue>) {
    match value {
        Some(inner) => {
            map.insert(key.to_string(), inner);
        }
        None => {
            map.remove(key);
        }
    }
}

fn spread_objects(first: Option<&JsonValue>, second: Option<&JsonValue>) -> JsonValue {
    let mut output = JsonMap::new();
    for value in [first, second].into_iter().flatten() {
        if let Some(map) = value.as_object() {
            for (key, val) in map.iter() {
                output.insert(key.clone(), val.clone());
            }
        }
    }
    JsonValue::Object(output)
}

fn merge_compat(base: Option<&JsonValue>, override_: Option<&JsonValue>) -> Option<JsonValue> {
    let Some(override_val) = override_ else {
        return base.cloned();
    };
    let mut merged = spread_objects(base, Some(override_val));
    let merged_map = merged.as_object_mut()?;
    for key in [
        "openRouterRouting",
        "vercelGatewayRouting",
        "chatTemplateKwargs",
        "chatTemplateArgs",
    ] {
        let base_value = base.and_then(|obj| obj.get(key));
        let override_value = override_val.get(key);
        if base_value.is_some_and(JsonValue::is_object)
            || override_value.is_some_and(JsonValue::is_object)
        {
            merged_map.insert(key.to_string(), spread_objects(base_value, override_value));
        }
    }
    Some(merged)
}

fn merge_image_limits(
    base_images: Option<&JsonValue>,
    override_images: &JsonValue,
) -> JsonValue {
    let mut out = spread_objects(base_images, Some(override_images));
    let base_resize = base_images
        .and_then(|img| img.get("resize"))
        .filter(|val| !val.is_null());

    let resize = match override_images.get("resize").filter(|val| !val.is_null()) {
        Some(resize_val) => Some(spread_objects(base_resize, Some(resize_val))),
        None => base_resize.cloned(),
    };
    if let Some(map) = out.as_object_mut() {
        set_optional(map, "resize", resize);
    }
    out
}

fn merge_input_limits(base: Option<&JsonValue>, override_: Option<&JsonValue>) -> Option<JsonValue> {
    let Some(override_val) = override_ else {
        return base.cloned();
    };

    let mut merged = spread_objects(base, Some(override_val));
    let base_images = base
        .and_then(|obj| obj.get("images"))
        .filter(|val| !val.is_null());
    let images = match override_val.get("images").filter(|val| !val.is_null()) {
        Some(images_val) => Some(merge_image_limits(base_images, images_val)),
        None => base_images.cloned(),
    };

    if let Some(map) = merged.as_object_mut() {
        set_optional(map, "images", images);
    }
    Some(merged)
}

fn apply_model_override(model: JsonValue, override_map: &JsonMap) -> JsonValue {
    let JsonValue::Object(mut model) = model else {
        return model;
    };
    let keep = |current: &JsonMap, key: &str| {
        get_non_null(override_map, key)
            .or_else(|| get_non_null(current, key))
            .cloned()
    };

    let name = keep(&model, "name");
    set_optional(&mut model, "name", name);
    let reasoning = keep(&model, "reasoning");
    set_optional(&mut model, "reasoning", reasoning);
    if let Some(map) = get_non_null(override_map, "thinkingLevelMap") {
        let merged = spread_objects(get_non_null(&model, "thinkingLevelMap"), Some(map));
        model.insert("thinkingLevelMap".into(), merged);
    }
    let input = keep(&model, "input");
    set_optional(&mut model, "input", input);
    let limits = merge_input_limits(
        get_non_null(&model, "inputLimits"),
        get_non_null(override_map, "inputLimits"),
    );
    set_optional(&mut model, "inputLimits", limits);

    if let Some(cost) = get_non_null(override_map, "cost").and_then(JsonValue::as_object) {
        let base = get_non_null(&model, "cost")
            .and_then(JsonValue::as_object)
            .cloned()
            .unwrap_or_default();
        let mut merged = JsonMap::new();
        for key in ["input", "output", "cacheRead", "cacheWrite", "tiers"] {
            if let Some(value) = get_non_null(cost, key).or_else(|| get_non_null(&base, key)) {
                merged.insert(key.into(), value.clone());
            }
        }
        model.insert("cost".into(), JsonValue::Object(merged));
    }

    if let Some(cache) = get_non_null(override_map, "promptCache") {
        let merged = spread_objects(get_non_null(&model, "promptCache"), Some(cache));
        model.insert("promptCache".into(), merged);
    }
    for key in ["contextWindow", "maxTokens"] {
        let value = keep(&model, key);
        set_optional(&mut model, key, value);
    }
    if let Some(params) = get_non_null(override_map, "samplingParams") {
        let merged = spread_objects(get_non_null(&model, "samplingParams"), Some(params));
        model.insert("samplingParams".into(), merged);
    }
    let compat = merge_compat(
        get_non_null(&model, "compat"),
        get_non_null(override_map, "compat"),
    );
    set_optional(&mut model, "compat", compat);
    JsonValue::Object(model)
}

fn pick_model_field(
    definition: &JsonMap,
    config: &JsonMap,
    defaults: Option<&JsonMap>,
    key: &str,
) -> Option<JsonValue> {
    get_non_null(definition, key)
        .or_else(|| get_non_null(config, key))
        .or_else(|| defaults.and_then(|def| get_non_null(def, key)))
        .cloned()
}

fn validate_model_limits(provider: &str, id: &str, definition: &JsonMap) -> Result<(), String> {
    for key in ["contextWindow", "maxTokens"] {
        if get_non_null(definition, key)
            .and_then(JsonValue::as_f64)
            .is_some_and(|num| num <= 0.0)
        {
            return Err(format!("Provider {provider}, model {id}: invalid {key}"));
        }
    }
    Ok(())
}

fn insert_if_some(model: &mut JsonMap, key: &str, value: Option<JsonValue>) {
    if let Some(inner) = value {
        model.insert(key.to_string(), inner);
    }
}

const DEFAULT_CUSTOM_CONTEXT_WINDOW: u64 = 128_000;
const DEFAULT_CUSTOM_MAX_TOKENS: u64 = 16_384;

fn insert_model_capabilities(model: &mut JsonMap, definition: &JsonMap) {
    let reasoning = get_non_null(definition, "reasoning")
        .cloned()
        .unwrap_or(JsonValue::Bool(false));
    model.insert("reasoning".into(), reasoning);
    insert_if_some(
        model,
        "thinkingLevelMap",
        get_non_null(definition, "thinkingLevelMap").cloned(),
    );

    let input = get_non_null(definition, "input")
        .cloned()
        .unwrap_or_else(|| JsonValue::Array(vec![JsonValue::String("text".into())]));
    model.insert("input".into(), input);
    insert_if_some(
        model,
        "inputLimits",
        get_non_null(definition, "inputLimits").cloned(),
    );

    let cost = get_non_null(definition, "cost").cloned().unwrap_or_else(|| {
        json_object!("input" => 0, "output" => 0, "cacheRead" => 0, "cacheWrite" => 0)
    });
    model.insert("cost".into(), cost);
    insert_if_some(
        model,
        "promptCache",
        get_non_null(definition, "promptCache").cloned(),
    );
}

fn insert_model_limits_and_compat(model: &mut JsonMap, definition: &JsonMap, config: &JsonMap) {
    let context_window = get_non_null(definition, "contextWindow")
        .cloned()
        .unwrap_or_else(|| JsonValue::from(DEFAULT_CUSTOM_CONTEXT_WINDOW));
    let max_tokens = get_non_null(definition, "maxTokens")
        .cloned()
        .unwrap_or_else(|| JsonValue::from(DEFAULT_CUSTOM_MAX_TOKENS));
    model.insert("contextWindow".into(), context_window);
    model.insert("maxTokens".into(), max_tokens);

    insert_if_some(
        model,
        "samplingParams",
        get_non_null(definition, "samplingParams").cloned(),
    );
    insert_if_some(
        model,
        "compat",
        merge_compat(
            get_non_null(config, "compat"),
            get_non_null(definition, "compat"),
        ),
    );
}

fn model_from_json(
    provider: &str,
    definition: &JsonMap,
    config: &JsonMap,
    defaults: Option<&JsonMap>,
) -> Result<JsonValue, String> {
    let id = definition
        .get("id")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    let api = pick_model_field(definition, config, defaults, "api").ok_or_else(|| {
        format!("Provider {provider}, model {id}: no \"api\" specified. Set at provider or model level.")
    })?;
    let base_url = pick_model_field(definition, config, defaults, "baseUrl").ok_or_else(|| {
        format!("Provider {provider}: \"baseUrl\" is required when defining custom models.")
    })?;
    validate_model_limits(provider, id, definition)?;

    let mut model = JsonMap::new();
    model.insert("id".into(), JsonValue::String(id.into()));
    let name = get_non_null(definition, "name")
        .cloned()
        .unwrap_or_else(|| JsonValue::String(id.into()));
    model.insert("name".into(), name);
    model.insert("api".into(), api);
    model.insert("provider".into(), JsonValue::String(provider.into()));
    model.insert("baseUrl".into(), base_url);

    insert_model_capabilities(&mut model, definition);
    insert_model_limits_and_compat(&mut model, definition, config);
    Ok(JsonValue::Object(model))
}

fn find_defaults<'a>(
    models: &'a [JsonValue],
    id: &str,
    api: Option<&str>,
) -> Option<&'a JsonMap> {
    let find = |key: &str, value: &str| {
        models
            .iter()
            .find(|entry| entry.get(key).and_then(JsonValue::as_str) == Some(value))
    };
    find("id", id)
        .or_else(|| api.and_then(|api_name| find("api", api_name)))
        .or_else(|| find("api", "openai-completions"))
        .or_else(|| models.first())
        .and_then(JsonValue::as_object)
}

fn validate_provider_config(
    provider: &str,
    config: &JsonMap,
    definitions: &[JsonValue],
) -> Result<(), String> {
    if get_non_null(config, "oauth").is_some() && get_non_null(config, "baseUrl").is_none() {
        return Err(format!(
            "Provider {provider}: \"baseUrl\" is required when \"oauth\" is set."
        ));
    }
    let has_overrides = get_non_null(config, "modelOverrides")
        .and_then(JsonValue::as_object)
        .is_some_and(|overrides| !overrides.is_empty());
    let has_setting = ["baseUrl", "headers", "compat", "apiKey", "oauth"]
        .iter()
        .any(|key| get_non_null(config, key).is_some());
    if definitions.is_empty() && !has_overrides && !has_setting && !config.contains_key("authHeader") {
        return Err(format!(
            concat!(
                "Provider {}: must specify \"baseUrl\", \"headers\", \"compat\", ",
                "\"modelOverrides\", or \"models\".",
            ),
            provider
        ));
    }
    Ok(())
}

fn apply_provider_defaults(
    base: Vec<JsonValue>,
    config: &JsonMap,
    radius: bool,
) -> Vec<JsonValue> {
    let base_url = get_non_null(config, "baseUrl");
    let config_compat = get_non_null(config, "compat");
    base.into_iter()
        .map(|model| {
            let JsonValue::Object(mut model) = model else {
                return model;
            };
            if !radius && let Some(url) = base_url {
                model.insert("baseUrl".into(), url.clone());
            }
            let compat = merge_compat(get_non_null(&model, "compat"), config_compat);
            set_optional(&mut model, "compat", compat);
            JsonValue::Object(model)
        })
        .collect()
}

fn upsert_custom_models(
    provider: &str,
    models: &mut Vec<JsonValue>,
    definitions: &[JsonValue],
    config: &JsonMap,
) -> Result<(), String> {
    for definition in definitions {
        let Some(definition) = definition.as_object() else {
            continue;
        };
        let id = definition
            .get("id")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let api = get_non_null(definition, "api")
            .or_else(|| get_non_null(config, "api"))
            .and_then(JsonValue::as_str);
        let defaults = find_defaults(models, id, api).cloned();
        let model = model_from_json(provider, definition, config, defaults.as_ref())?;
        match models
            .iter()
            .position(|entry| entry.get("id").and_then(JsonValue::as_str) == Some(id))
        {
            Some(index) => models[index] = model,
            None => models.push(model),
        }
    }
    Ok(())
}

fn apply_models_json(
    provider: &str,
    base: Vec<JsonValue>,
    config: &JsonMap,
) -> Result<Vec<JsonValue>, String> {
    let definitions: &[JsonValue] = get_non_null(config, "models")
        .and_then(JsonValue::as_array)
        .map_or(&[], Vec::as_slice);
    validate_provider_config(provider, config, definitions)?;
    let radius = get_non_null(config, "oauth").and_then(JsonValue::as_str) == Some("radius");
    let mut models = apply_provider_defaults(base, config, radius);
    upsert_custom_models(provider, &mut models, definitions, config)?;
    Ok(models)
}

fn resolve_headers_or_err(
    headers: &[(String, String)],
    description: &str,
    lookup: Lookup<'_>,
) -> Result<Option<ProviderHeaders>, String> {
    let resolved = config::auth::resolve_headers_or_err(headers, description, lookup, &[])?;
    Ok(resolved.map(|pairs| pairs.into_iter().map(|(key, val)| (key, Some(val))).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ai-catalog-registry-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    const SAMPLE_MODELS_JSON: &str = r#"{
  "providers": {
    "my-local": {
      "baseUrl": "http://localhost:8000/v1",
      "api": "openai-completions",
      "apiKey": "$LOCAL_KEY",
      "authHeader": true,
      "headers": { "X-Team": "core" },
      "models": [{ "id": "local-7b", "name": "Local 7B" }],
      "modelOverrides": { "local-7b": { "maxTokens": 4096 } }
    }
  }
}"#;

    #[test]
    fn custom_provider_composes() {
        let dir = temp_dir("compose");
        let file = dir.join("models.json");
        fs::write(&file, SAMPLE_MODELS_JSON).expect("write models.json");

        let registry = ModelRegistry::load(&file, &dir);
        assert_eq!(registry.error(), None);

        let model = registry.find("my-local", "local-7b").expect("model found");
        assert_eq!(model.max_tokens, 4096);
        assert_eq!(model.base_url, "http://localhost:8000/v1");

        let lookup = |name: &str| (name == "LOCAL_KEY").then(|| "secret-123".to_string());
        assert!(registry.auth_configured("my-local", &lookup, false));
        let auth = registry
            .request_auth(&model, None, &lookup, None)
            .expect("auth resolves")
            .expect("has auth");
        assert_eq!(auth.api_key.as_deref(), Some("secret-123"));
        let headers = auth.headers.expect("headers");
        assert_eq!(
            headers.get(&"Authorization".to_string()),
            Some(&Some("Bearer secret-123".to_string()))
        );
        assert_eq!(
            headers.get(&"X-Team".to_string()),
            Some(&Some("core".to_string()))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dynamic_providers_resolve() {
        let registry = ModelRegistry::default();
        let sub = registry
            .resolve(None, "claude-subscription/sonnet")
            .expect("subscription resolves");
        assert_eq!(sub.provider, "claude-subscription");

        let agy = registry
            .resolve(None, "antigravity-cli/gemini-4-neon-high")
            .expect("antigravity resolves");
        assert_eq!(agy.context_window, crate::models::ANTIGRAVITY_NEON_CONTEXT_WINDOW);
    }
}

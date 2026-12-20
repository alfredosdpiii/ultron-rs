//! API-key resolution from environment variables (`env-api-keys.ts`, `utils/provider-env.ts`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The key [`env_api_key`] reports for configured ambient AWS or Google credentials: the provider
/// is configured, but its requests carry no API key (TypeScript `getAuth` resolves with no
/// `apiKey`).
pub const AMBIENT_CREDENTIALS: &str = "<authenticated>";

/// Request key sentinel for the Claude Code CLI provider.
pub const CLAUDE_CODE_REQUEST_KEY: &str = "<claude-code-cli>";

/// Request key sentinel for the Claude subscription provider.
pub const CLAUDE_SUBSCRIPTION_REQUEST_KEY: &str = "<claude-code-login>";

/// Request key sentinel for the Antigravity CLI provider.
pub const ANTIGRAVITY_REQUEST_KEY: &str = "<antigravity-cli>";

/// Provider-scoped environment overrides; they take precedence over the process environment.
pub type ProviderEnv = HashMap<String, String>;

pub const ANTHROPIC_AUTH_TOKEN_ENV: &str = "ANTHROPIC_AUTH_TOKEN";
pub const ANTHROPIC_OAUTH_TOKEN_ENV: &str = "ANTHROPIC_OAUTH_TOKEN";
pub const ANTHROPIC_API_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// A non-empty value from `env`, else the process environment (`getProviderEnvValue`).
pub fn provider_env_value(name: &str, env: Option<&ProviderEnv>) -> Option<String> {
    env.and_then(|map| map.get(name))
        .filter(|value| !value.is_empty())
        .cloned()
        .or_else(|| std::env::var(name).ok().filter(|value| !value.is_empty()))
}

const PROVIDER_ENV_VARS: &[(&str, &[&str])] = &[
    ("github-copilot", &["COPILOT_GITHUB_TOKEN"]),
    (
        "anthropic",
        &[
            ANTHROPIC_AUTH_TOKEN_ENV,
            ANTHROPIC_OAUTH_TOKEN_ENV,
            ANTHROPIC_API_KEY_ENV,
        ],
    ),
    ("ant-ling", &["ANT_LING_API_KEY"]),
    ("qwen-token-plan", &["QWEN_TOKEN_PLAN_API_KEY"]),
    ("qwen-token-plan-individual", &["QWEN_TOKEN_PLAN_API_KEY"]),
    ("qwen-token-plan-cn", &["QWEN_TOKEN_PLAN_CN_API_KEY"]),
    ("openai", &["OPENAI_API_KEY"]),
    ("azure-openai-responses", &["AZURE_OPENAI_API_KEY"]),
    ("nvidia", &["NVIDIA_API_KEY"]),
    ("deepseek", &["DEEPSEEK_API_KEY"]),
    ("google", &["GEMINI_API_KEY"]),
    ("google-vertex", &["GOOGLE_CLOUD_API_KEY"]),
    ("groq", &["GROQ_API_KEY"]),
    ("cerebras", &["CEREBRAS_API_KEY"]),
    ("xai", &["XAI_API_KEY"]),
    ("radius", &["RADIUS_API_KEY"]),
    ("openrouter", &["OPENROUTER_API_KEY"]),
    ("vercel-ai-gateway", &["AI_GATEWAY_API_KEY"]),
    ("zai", &["ZAI_API_KEY"]),
    ("zai-coding-cn", &["ZAI_CODING_CN_API_KEY"]),
    ("mistral", &["MISTRAL_API_KEY"]),
    ("minimax", &["MINIMAX_API_KEY"]),
    ("minimax-cn", &["MINIMAX_CN_API_KEY"]),
    ("moonshotai", &["MOONSHOT_API_KEY"]),
    ("moonshotai-cn", &["MOONSHOT_API_KEY"]),
    ("huggingface", &["HF_TOKEN"]),
    ("fireworks", &["FIREWORKS_API_KEY"]),
    ("subq", &["SUBQUADRATIC_API_KEY", "SUBQ_API_KEY"]),
    ("together", &["TOGETHER_API_KEY"]),
    ("baseten", &["BASETEN_API_KEY"]),
    ("opencode", &["OPENCODE_API_KEY"]),
    ("opencode-go", &["OPENCODE_API_KEY"]),
    ("kimi-coding", &["KIMI_API_KEY"]),
    ("meta", &["META_API_KEY"]),
    ("cloudflare-workers-ai", &["CLOUDFLARE_API_KEY"]),
    ("cloudflare-ai-gateway", &["CLOUDFLARE_API_KEY"]),
    ("xiaomi", &["XIAOMI_API_KEY"]),
    ("xiaomi-token-plan-cn", &["XIAOMI_TOKEN_PLAN_CN_API_KEY"]),
    ("xiaomi-token-plan-ams", &["XIAOMI_TOKEN_PLAN_AMS_API_KEY"]),
    ("xiaomi-token-plan-sgp", &["XIAOMI_TOKEN_PLAN_SGP_API_KEY"]),
];

fn api_key_env_vars(provider: &str) -> Option<&'static [&'static str]> {
    PROVIDER_ENV_VARS
        .iter()
        .find_map(|&(name, vars)| (name == provider).then_some(vars))
}

/// Environment lookups and file-existence checks, injectable so tests never read the real
/// environment or home directory.
pub struct EnvSource<'a> {
    pub lookup: &'a dyn Fn(&str) -> Option<String>,
    pub exists: &'a dyn Fn(&Path) -> bool,
    pub home: Option<PathBuf>,
}

/// Configured variables that can supply an API key for `provider` (not ambient AWS/Google
/// credentials).
pub fn find_env_keys_in(provider: &str, source: &EnvSource<'_>) -> Option<Vec<&'static str>> {
    let found: Vec<&'static str> = api_key_env_vars(provider)?
        .iter()
        .copied()
        .filter(|name| (source.lookup)(name).is_some())
        .collect();
    (!found.is_empty()).then_some(found)
}

const BEDROCK_AMBIENT_VARS: &[&str] = &[
    "AWS_PROFILE",
    "AWS_BEARER_TOKEN_BEDROCK",
    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
];

fn builtin_request_key(provider: &str) -> Option<String> {
    if provider == config::providers::CLAUDE_SUBSCRIPTION {
        return Some(CLAUDE_SUBSCRIPTION_REQUEST_KEY.into());
    }
    if provider == config::providers::CLAUDE_CODE {
        return Some(CLAUDE_CODE_REQUEST_KEY.into());
    }
    if provider == config::providers::ANTIGRAVITY_CLI {
        return Some(ANTIGRAVITY_REQUEST_KEY.into());
    }
    None
}

fn direct_env_api_key(provider: &str, source: &EnvSource<'_>) -> Option<String> {
    let keys = find_env_keys_in(provider, source)?;
    let key = if provider == "anthropic" {
        keys.iter()
            .find(|name| **name != ANTHROPIC_AUTH_TOKEN_ENV)
            .copied()
    } else {
        keys.first().copied()
    }?;
    (source.lookup)(key)
}

fn has_vertex_adc(source: &EnvSource<'_>) -> bool {
    let has_var = |name: &str| (source.lookup)(name).is_some();
    let adc_path = ".config/gcloud/application_default_credentials.json";

    let credentials = match (source.lookup)("GOOGLE_APPLICATION_CREDENTIALS") {
        Some(path) => (source.exists)(Path::new(&path)),
        None => source
            .home
            .as_ref()
            .is_some_and(|home| (source.exists)(&home.join(adc_path))),
    };

    let has_project = has_var("GOOGLE_CLOUD_PROJECT") || has_var("GCLOUD_PROJECT");
    credentials && has_project && has_var("GOOGLE_CLOUD_LOCATION")
}

fn has_bedrock_ambient(source: &EnvSource<'_>) -> bool {
    let has_var = |name: &str| (source.lookup)(name).is_some();
    BEDROCK_AMBIENT_VARS.iter().any(|name| has_var(name))
        || (has_var("AWS_ACCESS_KEY_ID") && has_var("AWS_SECRET_ACCESS_KEY"))
}

/// The API key for `provider` from known variables; `<authenticated>` for configured Vertex ADC
/// or AWS credentials. `ANTHROPIC_AUTH_TOKEN` is reported by [`find_env_keys_in`] but never
/// returned (it is sent as a bearer token).
pub fn env_api_key_in(provider: &str, source: &EnvSource<'_>) -> Option<String> {
    if let Some(key) = builtin_request_key(provider) {
        return Some(key);
    }
    if let Some(key) = direct_env_api_key(provider, source) {
        return Some(key);
    }

    let ambient = match provider {
        "google-vertex" => has_vertex_adc(source),
        "amazon-bedrock" => has_bedrock_ambient(source),
        _ => false,
    };

    ambient.then(|| AMBIENT_CREDENTIALS.into())
}

fn with_process_env<T>(env: Option<&ProviderEnv>, action: impl FnOnce(&EnvSource<'_>) -> T) -> T {
    let lookup = |name: &str| provider_env_value(name, env);
    let exists = |path: &Path| path.exists();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    action(&EnvSource {
        lookup: &lookup,
        exists: &exists,
        home,
    })
}

pub fn env_api_key(provider: &str, env: Option<&ProviderEnv>) -> Option<String> {
    with_process_env(env, |source| env_api_key_in(provider, source))
}

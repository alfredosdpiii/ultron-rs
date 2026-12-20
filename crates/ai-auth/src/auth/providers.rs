//! Built-in provider auth handlers (`EnvApiKeyAuth`, Anthropic, Vertex, Cloudflare, Bedrock, and
//! subscription OAuth).

use std::sync::Arc;

use ai_types::env as ai_env;
use ai_types::http::{AbortSignal, BoxFuture, Transport};
use ai_types::options::ProviderHeaders;

use super::{
    ApiKeyAuth, ApiKeyCredential, AuthContext, AuthInteraction, AuthPrompt, AuthResult,
    CredentialEnv, ModelAuth, OAuthAuth, OAuthCredential, ProviderAuth,
};
use crate::oauth::OAuthProvider;
use crate::oauth_flow::{Clock, SystemLoginEnv};
use crate::oauth_login::LoginContext;
use crate::oauth_openrouter::OpenRouterOAuth;

const VERTEX_ADC_PATH: &str = "~/.config/gcloud/application_default_credentials.json";

fn stored_key_result(credential: Option<&ApiKeyCredential>) -> Option<AuthResult> {
    let credential = credential?;
    let key = credential.key.as_ref().filter(|text| !text.is_empty())?;
    Some(AuthResult {
        auth: ModelAuth {
            api_key: Some(key.clone()),
            ..Default::default()
        },
        env: credential.env.clone(),
        source: Some("stored credential".into()),
    })
}

/// `envApiKeyAuth`: a stored key wins, else the first set env var; `login` prompts for the key.
pub struct EnvApiKeyAuth {
    pub name: String,
    pub env_vars: Vec<String>,
}

impl EnvApiKeyAuth {
    pub fn new(name: &str, env_vars: &[&str]) -> Self {
        EnvApiKeyAuth {
            name: name.into(),
            env_vars: env_vars.iter().map(|var| (*var).to_owned()).collect(),
        }
    }

    fn resolve_now(
        &self,
        ctx: &dyn AuthContext,
        credential: Option<&ApiKeyCredential>,
    ) -> Option<AuthResult> {
        if let Some(stored) = stored_key_result(credential) {
            return Some(stored);
        }
        for var in &self.env_vars {
            let Some(value) = ctx.env(var) else {
                continue;
            };
            return Some(AuthResult {
                auth: ModelAuth {
                    api_key: Some(value),
                    ..Default::default()
                },
                env: None,
                source: Some(var.clone()),
            });
        }
        None
    }
}

impl ApiKeyAuth for EnvApiKeyAuth {
    fn name(&self) -> &str {
        &self.name
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
    ) -> Option<BoxFuture<'a, Result<ApiKeyCredential, String>>> {
        Some(Box::pin(async move {
            let key = interaction
                .prompt(
                    AuthPrompt::Secret {
                        message: format!("Enter {}", self.name),
                        placeholder: None,
                    },
                    None,
                )
                .await?;
            Ok(ApiKeyCredential {
                key: Some(key),
                env: None,
            })
        }))
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
    ) -> BoxFuture<'a, Result<Option<AuthResult>, String>> {
        let result = self.resolve_now(ctx, credential);
        Box::pin(async move { Ok(result) })
    }
}

/// Anthropic's api-key auth: a stored key, else `ANTHROPIC_AUTH_TOKEN` as a bearer header, else
/// `ANTHROPIC_OAUTH_TOKEN` or `ANTHROPIC_API_KEY` as the key.
struct AnthropicApiKeyAuth;

impl AnthropicApiKeyAuth {
    fn resolve_now(
        ctx: &dyn AuthContext,
        credential: Option<&ApiKeyCredential>,
    ) -> Option<AuthResult> {
        if let Some(result) = stored_key_result(credential) {
            return Some(result);
        }
        if let Some(token) = ctx.env(ai_env::ANTHROPIC_AUTH_TOKEN_ENV) {
            let mut headers = ProviderHeaders::new();
            headers.insert("Authorization".into(), Some(format!("Bearer {token}")));
            return Some(AuthResult {
                auth: ModelAuth {
                    headers: Some(headers),
                    ..Default::default()
                },
                env: None,
                source: Some(ai_env::ANTHROPIC_AUTH_TOKEN_ENV.into()),
            });
        }
        EnvApiKeyAuth::new(
            "Anthropic API key",
            &[
                ai_env::ANTHROPIC_OAUTH_TOKEN_ENV,
                ai_env::ANTHROPIC_API_KEY_ENV,
            ],
        )
        .resolve_now(ctx, None)
    }
}

impl ApiKeyAuth for AnthropicApiKeyAuth {
    fn name(&self) -> &str {
        "Anthropic API key"
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
    ) -> BoxFuture<'a, Result<Option<AuthResult>, String>> {
        let result = Self::resolve_now(ctx, credential);
        Box::pin(async move { Ok(result) })
    }
}

/// Vertex: an explicit API key, or Application Default Credentials (a credentials file plus
/// project and location).
struct VertexAuth;

impl VertexAuth {
    fn resolve_api_key(
        ctx: &dyn AuthContext,
        credential: Option<&ApiKeyCredential>,
    ) -> Option<AuthResult> {
        let stored_key = credential.and_then(|cred| cred.key.clone());
        let key = stored_key
            .clone()
            .or_else(|| ctx.env("GOOGLE_CLOUD_API_KEY"))?;
        if key.is_empty() {
            return None;
        }
        let source = if stored_key.is_some() {
            "stored credential"
        } else {
            "GOOGLE_CLOUD_API_KEY"
        };
        Some(AuthResult {
            auth: ModelAuth {
                api_key: Some(key),
                ..Default::default()
            },
            env: None,
            source: Some(source.into()),
        })
    }

    fn resolve_adc(
        ctx: &dyn AuthContext,
        credential: Option<&ApiKeyCredential>,
    ) -> Option<AuthResult> {
        let stored_env = |name: &str| {
            credential.and_then(|cred| cred.env.as_ref()?.get(&name.to_string()).cloned())
        };
        let adc_path = stored_env("GOOGLE_APPLICATION_CREDENTIALS")
            .or_else(|| ctx.env("GOOGLE_APPLICATION_CREDENTIALS"));
        let has_credentials = ctx.file_exists(adc_path.as_deref().unwrap_or(VERTEX_ADC_PATH));
        let project = stored_env("GOOGLE_CLOUD_PROJECT")
            .or_else(|| ctx.env("GOOGLE_CLOUD_PROJECT"))
            .or_else(|| ctx.env("GCLOUD_PROJECT"));
        let location =
            stored_env("GOOGLE_CLOUD_LOCATION").or_else(|| ctx.env("GOOGLE_CLOUD_LOCATION"));

        let is_set = |val: &Option<String>| val.as_ref().is_some_and(|text| !text.is_empty());
        if !(has_credentials && is_set(&project) && is_set(&location)) {
            return None;
        }

        let source = if credential.is_some() {
            "stored credential"
        } else {
            "gcloud application default credentials"
        };
        Some(AuthResult {
            auth: ModelAuth::default(),
            env: credential.and_then(|cred| cred.env.clone()),
            source: Some(source.into()),
        })
    }

    fn resolve_now(
        ctx: &dyn AuthContext,
        credential: Option<&ApiKeyCredential>,
    ) -> Option<AuthResult> {
        Self::resolve_api_key(ctx, credential).or_else(|| Self::resolve_adc(ctx, credential))
    }
}

impl ApiKeyAuth for VertexAuth {
    fn name(&self) -> &str {
        "Google Cloud credentials"
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
    ) -> BoxFuture<'a, Result<Option<AuthResult>, String>> {
        let result = Self::resolve_now(ctx, credential);
        Box::pin(async move { Ok(result) })
    }
}

/// Which Cloudflare endpoint the auth targets (`providers/cloudflare-auth.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudflareAuthKind {
    WorkersAi,
    AiGateway,
}

/// `cloudflareWorkersAIAuth` / `cloudflareAIGatewayAuth`: the API key plus account (and gateway)
/// id, merged per field from the stored credential and the environment.
pub struct CloudflareAuth(pub CloudflareAuthKind);

fn resolve_cloudflare_value(
    name: &str,
    ctx: &dyn AuthContext,
    credential: Option<&ApiKeyCredential>,
) -> Option<String> {
    let from_credential = credential.and_then(|cred| {
        if name == "CLOUDFLARE_API_KEY" {
            cred.key.clone()
        } else {
            cred.env
                .as_ref()
                .and_then(|env| env.get(&name.to_string()).cloned())
        }
    });
    if credential.is_some() && from_credential.is_some() {
        return from_credential;
    }
    ctx.env(name)
}

impl CloudflareAuth {
    async fn prompt_login(
        &self,
        interaction: &dyn AuthInteraction,
    ) -> Result<ApiKeyCredential, String> {
        let key = interaction
            .prompt(
                AuthPrompt::Secret {
                    message: "Enter Cloudflare API key".into(),
                    placeholder: None,
                },
                None,
            )
            .await?;
        let account = interaction
            .prompt(
                AuthPrompt::Text {
                    message: "Enter Cloudflare account ID".into(),
                    placeholder: None,
                },
                None,
            )
            .await?;

        let mut env = CredentialEnv::new();
        env.insert("CLOUDFLARE_ACCOUNT_ID".into(), account);
        if self.0 == CloudflareAuthKind::AiGateway {
            let prompt = AuthPrompt::Text {
                message: "Enter Cloudflare AI Gateway ID".into(),
                placeholder: None,
            };
            let gateway = interaction.prompt(prompt, None).await?;
            env.insert("CLOUDFLARE_GATEWAY_ID".into(), gateway);
        }

        Ok(ApiKeyCredential {
            key: Some(key),
            env: Some(env),
        })
    }

    fn resolve_now(
        &self,
        ctx: &dyn AuthContext,
        credential: Option<&ApiKeyCredential>,
    ) -> Option<AuthResult> {
        let api_key = resolve_cloudflare_value("CLOUDFLARE_API_KEY", ctx, credential)
            .filter(|val| !val.is_empty())?;
        let account = resolve_cloudflare_value("CLOUDFLARE_ACCOUNT_ID", ctx, credential)
            .filter(|val| !val.is_empty())?;
        let gateway = match self.0 {
            CloudflareAuthKind::AiGateway => Some(
                resolve_cloudflare_value("CLOUDFLARE_GATEWAY_ID", ctx, credential)
                    .filter(|val| !val.is_empty())?,
            ),
            CloudflareAuthKind::WorkersAi => None,
        };

        let mut env = CredentialEnv::new();
        env.insert("CLOUDFLARE_ACCOUNT_ID".into(), account);
        if let Some(gateway) = gateway {
            env.insert("CLOUDFLARE_GATEWAY_ID".into(), gateway);
        }

        let auth = cloudflare_model_auth(self.0, api_key);
        let source = if credential.is_some() {
            "stored credential"
        } else {
            "CLOUDFLARE_API_KEY"
        };
        Some(AuthResult {
            auth,
            env: Some(env),
            source: Some(source.into()),
        })
    }
}

fn cloudflare_model_auth(kind: CloudflareAuthKind, api_key: String) -> ModelAuth {
    if kind == CloudflareAuthKind::WorkersAi {
        return ModelAuth {
            api_key: Some(api_key),
            ..Default::default()
        };
    }

    let mut headers = ProviderHeaders::new();
    headers.insert(
        "cf-aig-authorization".to_string(),
        Some(format!("Bearer {api_key}")),
    );
    headers.insert("Authorization".to_string(), None);
    headers.insert("x-api-key".to_string(), None);
    ModelAuth {
        headers: Some(headers),
        ..Default::default()
    }
}

impl ApiKeyAuth for CloudflareAuth {
    fn name(&self) -> &str {
        "Cloudflare API key"
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
    ) -> Option<BoxFuture<'a, Result<ApiKeyCredential, String>>> {
        Some(Box::pin(self.prompt_login(interaction)))
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
    ) -> BoxFuture<'a, Result<Option<AuthResult>, String>> {
        let result = self.resolve_now(ctx, credential);
        Box::pin(async move { Ok(result) })
    }
}

/// A built-in subscription OAuth flow (Anthropic, OpenAI Codex, GitHub Copilot) bound to a
/// transport; `clock` is `Date.now()` for the expiry of refreshed tokens.
pub struct BuiltinOAuth {
    pub provider: OAuthProvider,
    pub transport: Arc<dyn Transport>,
    pub clock: Clock,
    /// The browser login's callback server listens here instead of the registered port.
    pub callback_port: Option<u16>,
}

impl OAuthAuth for BuiltinOAuth {
    fn name(&self) -> &str {
        self.provider.name()
    }

    fn is_subscription(&self) -> bool {
        true
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
    ) -> BoxFuture<'a, Result<OAuthCredential, String>> {
        Box::pin(async move {
            let env = SystemLoginEnv;
            let mut ctx = LoginContext::new(self.transport.as_ref(), interaction, &env);
            if let Some(signal) = interaction.signal() {
                ctx.signal = signal;
            }
            ctx.callback_port = self.callback_port;
            self.provider.login(&ctx).await
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: Option<AbortSignal>,
    ) -> BoxFuture<'a, Result<OAuthCredential, String>> {
        Box::pin(async move {
            self.provider
                .refresh(
                    self.transport.as_ref(),
                    credential,
                    (self.clock)() as f64,
                    signal.as_ref(),
                )
                .await
        })
    }

    fn to_auth(&self, credential: &OAuthCredential) -> Result<ModelAuth, String> {
        Ok(self.provider.to_auth(credential))
    }
}

/// The auth handlers of a built-in provider, OAuth flows going through `transport`, with an
/// injected clock for OAuth token expiry.
pub fn builtin_provider_auth_with_clock(
    provider_id: &str,
    transport: Arc<dyn Transport>,
    clock: Clock,
) -> Option<ProviderAuth> {
    let oauth = |provider| -> Option<Arc<dyn OAuthAuth>> {
        Some(Arc::new(BuiltinOAuth {
            provider,
            transport: Arc::clone(&transport),
            clock,
            callback_port: None,
        }))
    };
    let env = |name: &str, vars: &[&str]| -> Option<Arc<dyn ApiKeyAuth>> {
        Some(Arc::new(EnvApiKeyAuth::new(name, vars)))
    };

    Some(match provider_id {
        "anthropic" => ProviderAuth {
            api_key: builtin_api_key_auth(provider_id),
            oauth: oauth(OAuthProvider::Anthropic),
        },
        "openrouter" => ProviderAuth {
            api_key: env("OpenRouter API key", &["OPENROUTER_API_KEY"]),
            oauth: Some(Arc::new(OpenRouterOAuth {
                transport: Arc::clone(&transport),
            })),
        },
        "openai" => ProviderAuth {
            api_key: env("OpenAI API key", &["OPENAI_API_KEY"]),
            oauth: None,
        },
        "openai-codex" => ProviderAuth {
            api_key: None,
            oauth: oauth(OAuthProvider::OpenAiCodex),
        },
        "github-copilot" => ProviderAuth {
            api_key: env("GitHub Copilot token", &["COPILOT_GITHUB_TOKEN"]),
            oauth: oauth(OAuthProvider::GitHubCopilot),
        },
        "google" => ProviderAuth {
            api_key: env("Gemini API key", &["GEMINI_API_KEY"]),
            oauth: None,
        },
        "google-vertex" | "cloudflare-workers-ai" | "cloudflare-ai-gateway" => ProviderAuth {
            api_key: builtin_api_key_auth(provider_id),
            oauth: None,
        },
        _ => return None,
    })
}

fn bedrock_result(
    api_key: Option<String>,
    env: Option<CredentialEnv>,
    source: &str,
) -> AuthResult {
    AuthResult {
        auth: ModelAuth {
            api_key,
            ..Default::default()
        },
        env,
        source: Some(source.into()),
    }
}

fn bedrock_ambient_source(ctx: &dyn AuthContext) -> Option<&'static str> {
    if ctx.env("AWS_ACCESS_KEY_ID").is_some() && ctx.env("AWS_SECRET_ACCESS_KEY").is_some() {
        return Some("AWS access keys");
    }
    if ctx.env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI").is_some()
        || ctx.env("AWS_CONTAINER_CREDENTIALS_FULL_URI").is_some()
    {
        return Some("ECS task role");
    }
    ctx.env("AWS_WEB_IDENTITY_TOKEN_FILE")
        .map(|_| "web identity token")
}

fn bedrock_auth(ctx: &dyn AuthContext, credential: Option<&ApiKeyCredential>) -> Option<AuthResult> {
    if let Some(key) = credential
        .and_then(|cred| cred.key.clone())
        .filter(|text| !text.is_empty())
    {
        return Some(bedrock_result(
            Some(key),
            credential.and_then(|cred| cred.env.clone()),
            "stored credential",
        ));
    }
    if ctx.env("AWS_BEARER_TOKEN_BEDROCK").is_some() {
        return Some(bedrock_result(None, None, "AWS_BEARER_TOKEN_BEDROCK"));
    }

    let stored_profile = credential.and_then(|cred| {
        cred.env
            .as_ref()?
            .get(&"AWS_PROFILE".to_string())
            .filter(|profile| !profile.is_empty())
            .cloned()
    });
    if stored_profile.is_some() || ctx.env("AWS_PROFILE").is_some() {
        let source = if stored_profile.is_some() {
            "stored credential"
        } else {
            "AWS_PROFILE"
        };
        return Some(bedrock_result(
            None,
            credential.and_then(|cred| cred.env.clone()),
            source,
        ));
    }

    bedrock_ambient_source(ctx).map(|source| bedrock_result(None, None, source))
}

struct BedrockAuth;

impl ApiKeyAuth for BedrockAuth {
    fn name(&self) -> &str {
        "Amazon Bedrock credentials"
    }

    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
    ) -> BoxFuture<'a, Result<Option<AuthResult>, String>> {
        let result = bedrock_auth(ctx, credential);
        Box::pin(async move { Ok(result) })
    }
}

/// Built-in api-key auth for providers whose resolution goes beyond a plain env key.
pub fn builtin_api_key_auth(provider_id: &str) -> Option<Arc<dyn ApiKeyAuth>> {
    let auth: Arc<dyn ApiKeyAuth> = match provider_id {
        "anthropic" => Arc::new(AnthropicApiKeyAuth),
        "google-vertex" => Arc::new(VertexAuth),
        "cloudflare-workers-ai" => Arc::new(CloudflareAuth(CloudflareAuthKind::WorkersAi)),
        "cloudflare-ai-gateway" => Arc::new(CloudflareAuth(CloudflareAuthKind::AiGateway)),
        "amazon-bedrock" => Arc::new(BedrockAuth),
        _ => return None,
    };
    Some(auth)
}

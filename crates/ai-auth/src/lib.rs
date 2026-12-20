//! Provider authentication, credential storage, interactive OAuth flows, and Google Application
//! Default Credentials for the split `ultron-ai` crate family.

#![forbid(unsafe_code)]

pub mod auth;
pub mod google_auth;
pub mod oauth;
pub mod oauth_flow;
pub mod oauth_kimi;
pub mod oauth_login;
pub mod oauth_meta;
pub mod oauth_openrouter;
pub mod oauth_radius;
pub mod oauth_xai;

pub use auth::{
    ApiKeyAuth, ApiKeyCredential, AuthCheck, AuthContext, AuthError, AuthEvent, AuthInteraction,
    AuthOverrides, AuthPrompt, AuthResult, AuthType, BuiltinOAuth, CloudflareAuth,
    CloudflareAuthKind, Credential, CredentialEnv, CredentialInfo, CredentialStore, EnvApiKeyAuth,
    FileCredentialStore, ModelAuth, ModelsError, ModelsErrorCode, ModifyFn, OAuthAuth,
    OAuthCredential, ProviderAuth, SelectOption, StoreError, builtin_api_key_auth,
    builtin_provider_auth_with_clock,
};
pub use auth::{filter_models, merge_headers, resolve_provider_auth};
pub use oauth::OAuthProvider;

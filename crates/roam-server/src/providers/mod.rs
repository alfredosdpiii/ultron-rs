//! Model provider registry, vault-backed credential references, `models.json` ownership,
//! single-flight OAuth token refresh, and authenticated HTTP routes (`PR-29`).

pub mod catalog;
pub mod http;
pub mod models_json;
pub mod refresh;
pub mod registry;
pub mod types;

pub use catalog::{
    CatalogPage, CatalogQuery, builtin_catalog_entries, filter_catalog, generate_synthetic_catalog_entries,
};
pub use http::{
    PROVIDERS_ACCOUNT_API_KEY_PATH, PROVIDERS_ACCOUNT_ENDPOINT_PATH, PROVIDERS_ACCOUNT_ENV_PATH,
    PROVIDERS_ACCOUNT_OAUTH_PATH, PROVIDERS_ACCOUNT_REFRESH_PATH, PROVIDERS_ACCOUNT_REVOKE_PATH,
    PROVIDERS_CATALOG_PATH, PROVIDERS_KINDS_PATH, PROVIDERS_MODELS_JSON_PATH, PROVIDERS_MODELS_JSON_RELOAD_PATH,
    PROVIDERS_SELECT_PATH, PROVIDERS_SNAPSHOT_PATH, PROVIDERS_WORKER_VIEW_PATH, register_provider_routes,
};
pub use models_json::{
    MODELS_JSON_FILENAME, ModelsJsonFile, ModelsJsonModelEntry, ModelsJsonProviderOverride, ModelsJsonSnapshot,
    ModelsJsonStore,
};
pub use refresh::{
    LocalStubRefresher, OAuthTokenRefresher, RefreshFuture, RefreshKey, RefreshOutcome, RefreshedToken,
    SingleFlightRefreshCoordinator,
};
pub use registry::{ProviderRegistry, RegisterApiKeyParams, RegisterEnvParams, RegisterOAuthParams};
pub use types::{
    AccountStatus, CredentialRef, ModelCapabilities, ModelCatalogEntry, ModelCostInfo, ModelSource,
    ProviderAccountView, ProviderError, ProviderKind, ProviderKindDescriptor, ProviderSnapshot, RateLimitState,
    RequiredCapabilities, ResolvedTurnProvider, SelectedModel, SignInSource, UsageAccounting, WorkerProviderView,
};

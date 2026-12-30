//! Person-scoped provider account registry, vault credential binding, selection,
//! single-flight OAuth refresh, rate-limit tracking, and token/cost accounting.

use super::catalog::{
    CatalogPage, CatalogQuery, builtin_catalog_entries, filter_catalog, generate_synthetic_catalog_entries,
};
use super::models_json::{ModelsJsonFile, ModelsJsonSnapshot, ModelsJsonStore};
use super::refresh::{
    OAuthTokenRefresher, RefreshKey, RefreshOutcome, SingleFlightRefreshCoordinator, default_refresher,
};
use super::types::{
    AccountStatus, CredentialRef, ModelCatalogEntry, ProviderAccountView, ProviderError, ProviderKind,
    ProviderSnapshot, RateLimitState, RequiredCapabilities, ResolvedTurnProvider, SelectedModel, SignInSource,
    UsageAccounting, WorkerProviderView,
};
use crate::identity::wall_now_ms;
use crate::vault::SecretVault;
use roam_core::ThingId;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

const VAULT_THING_PREFIX: &str = "th_provider_";

#[derive(Clone, Debug)]
struct AccountRecord {
    account_id: String,
    person_id: String,
    provider_kind: ProviderKind,
    label: String,
    sign_in_source: SignInSource,
    credential_ref: CredentialRef,
    credential_epoch: u64,
    status: AccountStatus,
    endpoint_url: String,
    rate_limit: RateLimitState,
    usage: UsageAccounting,
    updated_at_ms: u64,
}

impl AccountRecord {
    fn to_view(&self) -> ProviderAccountView {
        ProviderAccountView {
            account_id: self.account_id.clone(),
            person_id: self.person_id.clone(),
            provider_kind: self.provider_kind,
            label: self.label.clone(),
            sign_in_source: self.sign_in_source,
            credential_ref: self.credential_ref.clone(),
            credential_epoch: self.credential_epoch,
            status: self.status,
            endpoint_url: self.endpoint_url.clone(),
            rate_limit: self.rate_limit.clone(),
            usage: self.usage.clone(),
            updated_at_ms: self.updated_at_ms,
        }
    }
}

struct AccountUpsert {
    person_id: String,
    account_id: String,
    provider_kind: ProviderKind,
    label: String,
    sign_in_source: SignInSource,
    credential_ref: CredentialRef,
    endpoint_url: String,
}

#[derive(Default)]
struct RegistryState {
    accounts: HashMap<(String, String), AccountRecord>,
    selections: HashMap<String, SelectedModel>,
    custom_models: BTreeMap<String, ModelCatalogEntry>,
}

impl RegistryState {
    fn lookup_turn_target(
        &self,
        person_id: &str,
        account_override: Option<&str>,
        model_override: Option<&str>,
    ) -> Result<(ProviderAccountView, String, u64), ProviderError> {
        if let Some(aid) = account_override {
            let model_id = model_override
                .map(str::to_owned)
                .or_else(|| self.selections.get(person_id).map(|s| s.model_id.clone()))
                .ok_or(ProviderError::NoSelection)?;
            let acct = self
                .accounts
                .get(&(person_id.to_owned(), aid.to_owned()))
                .ok_or_else(|| ProviderError::AccountNotFound(aid.to_owned()))?;
            return Ok((acct.to_view(), model_id, acct.credential_epoch));
        }
        let active = self.selections.get(person_id).ok_or(ProviderError::NoSelection)?;
        let acct = self
            .accounts
            .get(&(person_id.to_owned(), active.account_id.clone()))
            .ok_or_else(|| ProviderError::AccountNotFound(active.account_id.clone()))?;
        let model_id = model_override.map_or_else(|| active.model_id.clone(), str::to_owned);
        Ok((acct.to_view(), model_id, active.credential_epoch))
    }
}

pub struct RegisterApiKeyParams {
    pub person_id: String,
    pub account_id: String,
    pub provider_kind: ProviderKind,
    pub label: String,
    pub api_key: String,
    pub endpoint_url: Option<String>,
}

pub struct RegisterOAuthParams {
    pub person_id: String,
    pub account_id: String,
    pub provider_kind: ProviderKind,
    pub label: String,
    pub grant_id: String,
    pub access_token: String,
    pub expires_at_ms: Option<u64>,
    pub endpoint_url: Option<String>,
}

pub struct RegisterEnvParams {
    pub person_id: String,
    pub account_id: String,
    pub provider_kind: ProviderKind,
    pub label: String,
    pub env_var: String,
    pub endpoint_url: Option<String>,
}

/// Manages model provider accounts, vault-backed credential references, active selections,
/// `models.json` ownership, single-flight OAuth refresh, and turn resolution.
pub struct ProviderRegistry {
    vault: Arc<SecretVault>,
    models_json: ModelsJsonStore,
    refresh_coord: SingleFlightRefreshCoordinator,
    refresher: Arc<dyn OAuthTokenRefresher>,
    state: Mutex<RegistryState>,
}

impl ProviderRegistry {
    pub fn open(data_dir: &Path, vault: Arc<SecretVault>) -> Result<Arc<Self>, ProviderError> {
        Self::with_refresher(data_dir, vault, default_refresher())
    }

    pub fn with_refresher(
        data_dir: &Path,
        vault: Arc<SecretVault>,
        refresher: Arc<dyn OAuthTokenRefresher>,
    ) -> Result<Arc<Self>, ProviderError> {
        let models_json = ModelsJsonStore::open(data_dir)?;
        Ok(Arc::new(Self {
            vault,
            models_json,
            refresh_coord: SingleFlightRefreshCoordinator::new(),
            refresher,
            state: Mutex::new(RegistryState::default()),
        }))
    }

    pub fn models_json_store(&self) -> &ModelsJsonStore {
        &self.models_json
    }

    pub fn in_flight_refresh_count(&self) -> usize {
        self.refresh_coord.in_flight_count()
    }

    pub fn register_api_key_account(&self, params: RegisterApiKeyParams) -> Result<ProviderAccountView, ProviderError> {
        validate_sign_in_source(params.provider_kind, SignInSource::ApiKey)?;
        validate_non_empty(&params.account_id, "account_id")?;
        validate_non_empty(&params.api_key, "api_key")?;
        let endpoint_url = resolve_endpoint(params.provider_kind, params.endpoint_url.as_deref())?;
        let thing_id = account_thing_id(&params.person_id, &params.account_id)?;
        let secret_id = self
            .vault
            .put(&thing_id, params.api_key.as_bytes())
            .map_err(|e| ProviderError::Vault(e.to_string()))?;
        self.upsert_account(AccountUpsert {
            person_id: params.person_id,
            account_id: params.account_id,
            provider_kind: params.provider_kind,
            label: params.label,
            sign_in_source: SignInSource::ApiKey,
            credential_ref: CredentialRef::VaultSecret { secret_id, thing_id },
            endpoint_url,
        })
    }

    pub fn register_oauth_account(&self, params: RegisterOAuthParams) -> Result<ProviderAccountView, ProviderError> {
        validate_sign_in_source(params.provider_kind, SignInSource::OAuthGrant)?;
        validate_non_empty(&params.account_id, "account_id")?;
        validate_non_empty(&params.grant_id, "grant_id")?;
        validate_non_empty(&params.access_token, "access_token")?;
        let endpoint_url = resolve_endpoint(params.provider_kind, params.endpoint_url.as_deref())?;
        let thing_id = account_thing_id(&params.person_id, &params.account_id)?;
        let secret_id = self
            .vault
            .put(&thing_id, params.access_token.as_bytes())
            .map_err(|e| ProviderError::Vault(e.to_string()))?;
        self.upsert_account(AccountUpsert {
            person_id: params.person_id,
            account_id: params.account_id,
            provider_kind: params.provider_kind,
            label: params.label,
            sign_in_source: SignInSource::OAuthGrant,
            credential_ref: CredentialRef::OAuthGrant {
                grant_id: params.grant_id,
                secret_id,
                thing_id,
                expires_at_ms: params.expires_at_ms,
            },
            endpoint_url,
        })
    }

    pub fn register_env_account(&self, params: RegisterEnvParams) -> Result<ProviderAccountView, ProviderError> {
        validate_sign_in_source(params.provider_kind, SignInSource::EnvOrCli)?;
        validate_non_empty(&params.account_id, "account_id")?;
        validate_non_empty(&params.env_var, "env_var")?;
        let endpoint_url = resolve_endpoint(params.provider_kind, params.endpoint_url.as_deref())?;
        self.upsert_account(AccountUpsert {
            person_id: params.person_id,
            account_id: params.account_id,
            provider_kind: params.provider_kind,
            label: params.label,
            sign_in_source: SignInSource::EnvOrCli,
            credential_ref: CredentialRef::EnvOrCli {
                env_var: params.env_var,
            },
            endpoint_url,
        })
    }

    fn upsert_account(&self, spec: AccountUpsert) -> Result<ProviderAccountView, ProviderError> {
        let mut guard = self.lock_state()?;
        let key = (spec.person_id.clone(), spec.account_id.clone());
        let next_epoch = guard
            .accounts
            .get(&key)
            .map_or(1, |a| a.credential_epoch.saturating_add(1));
        let record = AccountRecord {
            account_id: spec.account_id,
            person_id: spec.person_id,
            provider_kind: spec.provider_kind,
            label: spec.label,
            sign_in_source: spec.sign_in_source,
            credential_ref: spec.credential_ref,
            credential_epoch: next_epoch,
            status: AccountStatus::Active,
            endpoint_url: spec.endpoint_url,
            rate_limit: RateLimitState::default(),
            usage: UsageAccounting::default(),
            updated_at_ms: wall_now_ms(),
        };
        let view = record.to_view();
        guard.accounts.insert(key, record);
        Ok(view)
    }

    pub fn update_custom_endpoint(
        &self,
        person_id: &str,
        account_id: &str,
        endpoint_url: &str,
    ) -> Result<ProviderAccountView, ProviderError> {
        validate_endpoint_url(endpoint_url)?;
        let mut guard = self.lock_state()?;
        let acct = guard
            .accounts
            .get_mut(&(person_id.to_owned(), account_id.to_owned()))
            .ok_or_else(|| ProviderError::AccountNotFound(account_id.to_owned()))?;
        if acct.status == AccountStatus::Revoked {
            return Err(ProviderError::AccountRevoked {
                account_id: account_id.to_owned(),
            });
        }
        acct.endpoint_url = endpoint_url.trim().to_owned();
        acct.updated_at_ms = wall_now_ms();
        Ok(acct.to_view())
    }

    pub fn upsert_custom_model(&self, entry: ModelCatalogEntry) -> Result<(), ProviderError> {
        validate_non_empty(&entry.id, "model_id")?;
        let mut guard = self.lock_state()?;
        guard.custom_models.insert(entry.id.clone(), entry);
        Ok(())
    }

    pub fn select_model(
        &self,
        person_id: &str,
        account_id: &str,
        model_id: &str,
    ) -> Result<SelectedModel, ProviderError> {
        let model = self.find_catalog_entry(model_id)?;
        let mut guard = self.lock_state()?;
        let acct = guard
            .accounts
            .get(&(person_id.to_owned(), account_id.to_owned()))
            .ok_or_else(|| ProviderError::AccountNotFound(account_id.to_owned()))?;
        if acct.status == AccountStatus::Revoked {
            return Err(ProviderError::AccountRevoked {
                account_id: account_id.to_owned(),
            });
        }
        let sel = SelectedModel {
            person_id: person_id.to_owned(),
            account_id: account_id.to_owned(),
            model_id: model.id,
            credential_epoch: acct.credential_epoch,
            selected_at_ms: wall_now_ms(),
        };
        guard.selections.insert(person_id.to_owned(), sel.clone());
        Ok(sel)
    }

    /// Revokes an account and deletes its vault credential immediately (`InvRevokedBlocksRequest`).
    pub fn revoke_account(&self, person_id: &str, account_id: &str) -> Result<ProviderAccountView, ProviderError> {
        self.refresh_coord.cancel_account(person_id, account_id);
        let (view, vault_pair) = {
            let mut guard = self.lock_state()?;
            let acct = guard
                .accounts
                .get_mut(&(person_id.to_owned(), account_id.to_owned()))
                .ok_or_else(|| ProviderError::AccountNotFound(account_id.to_owned()))?;
            if acct.status == AccountStatus::Revoked {
                return Ok(acct.to_view());
            }
            acct.status = AccountStatus::Revoked;
            acct.credential_epoch = acct.credential_epoch.saturating_add(1);
            acct.updated_at_ms = wall_now_ms();
            let pair = match &acct.credential_ref {
                CredentialRef::VaultSecret { secret_id, thing_id }
                | CredentialRef::OAuthGrant {
                    secret_id, thing_id, ..
                } => Some((thing_id.clone(), secret_id.clone())),
                CredentialRef::EnvOrCli { .. } => None,
            };
            (acct.to_view(), pair)
        };
        if let Some((thing_id, secret_id)) = vault_pair
            && let Err(err) = self.vault.delete(&thing_id, &secret_id)
            && !err.to_string().contains("item-missing")
        {
            return Err(ProviderError::Vault(err.to_string()));
        }
        Ok(view)
    }

    pub fn mark_expired(&self, person_id: &str, account_id: &str, expired_at_ms: u64) -> Result<(), ProviderError> {
        let mut guard = self.lock_state()?;
        let acct = guard
            .accounts
            .get_mut(&(person_id.to_owned(), account_id.to_owned()))
            .ok_or_else(|| ProviderError::AccountNotFound(account_id.to_owned()))?;
        if acct.status == AccountStatus::Revoked {
            return Err(ProviderError::AccountRevoked {
                account_id: account_id.to_owned(),
            });
        }
        acct.status = AccountStatus::Expired;
        if let CredentialRef::OAuthGrant {
            ref mut expires_at_ms, ..
        } = acct.credential_ref
        {
            *expires_at_ms = Some(expired_at_ms);
        }
        acct.updated_at_ms = wall_now_ms();
        Ok(())
    }

    /// Single-flight OAuth token refresh keyed by `(person_id, account_id, expected_epoch)`.
    pub async fn refresh_oauth_account(
        &self,
        person_id: &str,
        account_id: &str,
        expected_epoch: Option<u64>,
    ) -> Result<RefreshOutcome, ProviderError> {
        let (epoch, grant_id, thing_id) = self.prepare_oauth_refresh(person_id, account_id, expected_epoch)?;
        let key = RefreshKey {
            person_id: person_id.to_owned(),
            account_id: account_id.to_owned(),
            credential_epoch: epoch,
        };
        let refresher = Arc::clone(&self.refresher);
        let pid = person_id.to_owned();
        let aid = account_id.to_owned();
        self.refresh_coord
            .execute(key, move || async move {
                let refreshed = refresher.refresh(&pid, &aid, &grant_id, epoch).await?;
                self.commit_oauth_refresh(
                    &pid,
                    &aid,
                    epoch,
                    &thing_id,
                    refreshed.access_token,
                    refreshed.expires_at_ms,
                )
            })
            .await
    }

    fn prepare_oauth_refresh(
        &self,
        person_id: &str,
        account_id: &str,
        expected_epoch: Option<u64>,
    ) -> Result<(u64, String, ThingId), ProviderError> {
        let guard = self.lock_state()?;
        let acct = guard
            .accounts
            .get(&(person_id.to_owned(), account_id.to_owned()))
            .ok_or_else(|| ProviderError::AccountNotFound(account_id.to_owned()))?;
        if acct.status == AccountStatus::Revoked {
            return Err(ProviderError::AccountRevoked {
                account_id: account_id.to_owned(),
            });
        }
        if let Some(exp) = expected_epoch
            && exp != acct.credential_epoch
        {
            return Err(ProviderError::StaleCredentialEpoch {
                account_id: account_id.to_owned(),
                expected: acct.credential_epoch,
                actual: exp,
            });
        }
        match &acct.credential_ref {
            CredentialRef::OAuthGrant { grant_id, thing_id, .. } => {
                Ok((acct.credential_epoch, grant_id.clone(), thing_id.clone()))
            }
            _ => Err(ProviderError::UnsupportedSignInSource {
                kind: acct.provider_kind,
                source: acct.sign_in_source,
            }),
        }
    }

    fn commit_oauth_refresh(
        &self,
        person_id: &str,
        account_id: &str,
        started_epoch: u64,
        thing_id: &ThingId,
        access_token: String,
        new_expires_at_ms: u64,
    ) -> Result<(u64, u64), ProviderError> {
        let new_secret_id = self
            .vault
            .put(thing_id, access_token.as_bytes())
            .map_err(|e| ProviderError::Vault(e.to_string()))?;
        let mut guard = self.lock_state()?;
        let acct = guard
            .accounts
            .get_mut(&(person_id.to_owned(), account_id.to_owned()))
            .ok_or_else(|| ProviderError::AccountNotFound(account_id.to_owned()))?;
        if acct.status == AccountStatus::Revoked {
            return Err(ProviderError::AccountRevoked {
                account_id: account_id.to_owned(),
            });
        }
        if acct.credential_epoch != started_epoch {
            return Err(ProviderError::StaleCredentialEpoch {
                account_id: account_id.to_owned(),
                expected: acct.credential_epoch,
                actual: started_epoch,
            });
        }
        acct.credential_epoch = acct.credential_epoch.saturating_add(1);
        acct.status = AccountStatus::Active;
        acct.updated_at_ms = wall_now_ms();
        if let CredentialRef::OAuthGrant {
            ref mut secret_id,
            ref mut expires_at_ms,
            ..
        } = acct.credential_ref
        {
            *secret_id = new_secret_id;
            *expires_at_ms = Some(new_expires_at_ms);
        }
        let next_epoch = acct.credential_epoch;
        if let Some(sel) = guard.selections.get_mut(person_id)
            && sel.account_id == account_id
        {
            sel.credential_epoch = next_epoch;
        }
        Ok((next_epoch, new_expires_at_ms))
    }

    /// Resolves the active account and model for a turn, enforcing `InvActiveCredentialEpoch`,
    /// `InvRevokedBlocksRequest`, expiration, rate-limits, and required capabilities.
    pub fn resolve_for_turn(
        &self,
        person_id: &str,
        account_override: Option<&str>,
        model_override: Option<&str>,
        required_caps: RequiredCapabilities,
        now_ms: u64,
    ) -> Result<ResolvedTurnProvider, ProviderError> {
        let (acct_view, model_id, expected_epoch) = {
            let guard = self.lock_state()?;
            guard.lookup_turn_target(person_id, account_override, model_override)?
        };
        acct_view.check_usable(expected_epoch, now_ms)?;
        let model = self.find_catalog_entry(&model_id)?;
        model.check_capabilities(required_caps)?;
        Ok(ResolvedTurnProvider {
            person_id: person_id.to_owned(),
            account_id: acct_view.account_id,
            provider_kind: acct_view.provider_kind,
            api_id: acct_view.provider_kind.api_id().to_owned(),
            model_id: model.id,
            endpoint_url: model.endpoint_override.unwrap_or(acct_view.endpoint_url),
            credential_epoch: acct_view.credential_epoch,
            capabilities: model.capabilities,
            cost: model.cost,
        })
    }

    pub fn record_turn_usage(
        &self,
        person_id: &str,
        account_id: &str,
        model_id: &str,
        prompt_tokens: u64,
        completion_tokens: u64,
    ) -> Result<UsageAccounting, ProviderError> {
        let cost_info = self.find_catalog_entry(model_id).map_or_default(|m| m.cost);
        let mut guard = self.lock_state()?;
        let acct = guard
            .accounts
            .get_mut(&(person_id.to_owned(), account_id.to_owned()))
            .ok_or_else(|| ProviderError::AccountNotFound(account_id.to_owned()))?;
        acct.usage.prompt_tokens = acct.usage.prompt_tokens.saturating_add(prompt_tokens);
        acct.usage.completion_tokens = acct.usage.completion_tokens.saturating_add(completion_tokens);
        acct.usage.total_tokens = acct
            .usage
            .total_tokens
            .saturating_add(prompt_tokens.saturating_add(completion_tokens));
        acct.usage.estimated_cost_usd += cost_info.estimate_usd(prompt_tokens, completion_tokens);
        acct.usage.turn_count = acct.usage.turn_count.saturating_add(1);
        acct.updated_at_ms = wall_now_ms();
        Ok(acct.usage.clone())
    }

    pub fn record_rate_limit(
        &self,
        person_id: &str,
        account_id: &str,
        state: RateLimitState,
    ) -> Result<ProviderAccountView, ProviderError> {
        let mut guard = self.lock_state()?;
        let acct = guard
            .accounts
            .get_mut(&(person_id.to_owned(), account_id.to_owned()))
            .ok_or_else(|| ProviderError::AccountNotFound(account_id.to_owned()))?;
        acct.rate_limit = state;
        acct.updated_at_ms = wall_now_ms();
        Ok(acct.to_view())
    }

    pub fn snapshot(&self, person_id: &str) -> Result<ProviderSnapshot, ProviderError> {
        let mj = self.models_json.snapshot()?;
        let guard = self.lock_state()?;
        let mut accounts: Vec<ProviderAccountView> = guard
            .accounts
            .values()
            .filter(|a| a.person_id == person_id)
            .map(AccountRecord::to_view)
            .collect();
        accounts.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        let total_usage = sum_usage(&accounts);
        Ok(ProviderSnapshot {
            person_id: person_id.to_owned(),
            accounts,
            selected: guard.selections.get(person_id).cloned(),
            models_json_generation: mj.generation,
            models_json_etag: mj.etag,
            total_usage,
        })
    }

    /// Returns a strictly redacted worker view (`InvNoRawSecretInView`).
    pub fn worker_view(&self, person_id: &str) -> Result<WorkerProviderView, ProviderError> {
        let snap = self.snapshot(person_id)?;
        Ok(WorkerProviderView {
            person_id: snap.person_id,
            selected: snap.selected,
            accounts: snap.accounts,
            plaintext_exposed: false,
        })
    }

    pub fn write_models_json(&self, file: ModelsJsonFile) -> Result<ModelsJsonSnapshot, ProviderError> {
        self.models_json.write(file)
    }

    pub fn reload_models_json(&self) -> Result<(ModelsJsonSnapshot, bool), ProviderError> {
        self.models_json.reload_if_changed()
    }

    pub fn catalog(&self, query: &CatalogQuery) -> Result<CatalogPage, ProviderError> {
        let all = self.all_catalog_entries(query.seed_count)?;
        Ok(filter_catalog(&all, query))
    }

    fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, RegistryState>, ProviderError> {
        self.state
            .lock()
            .map_err(|_| ProviderError::InvalidInput("provider registry lock poisoned".to_owned()))
    }

    fn all_catalog_entries(&self, seed_count: Option<usize>) -> Result<Vec<ModelCatalogEntry>, ProviderError> {
        let mut by_id: BTreeMap<String, ModelCatalogEntry> = BTreeMap::new();
        for item in builtin_catalog_entries() {
            by_id.insert(item.id.clone(), item);
        }
        for item in self.models_json.snapshot()?.file.to_catalog_entries() {
            by_id.insert(item.id.clone(), item);
        }
        for item in self.lock_state()?.custom_models.values() {
            by_id.insert(item.id.clone(), item.clone());
        }
        if let Some(count) = seed_count
            && count > 0
        {
            for item in generate_synthetic_catalog_entries(count.min(2_000)) {
                by_id.entry(item.id.clone()).or_insert(item);
            }
        }
        Ok(by_id.into_values().collect())
    }

    fn find_catalog_entry(&self, model_id: &str) -> Result<ModelCatalogEntry, ProviderError> {
        self.all_catalog_entries(None)?
            .into_iter()
            .find(|m| m.id == model_id)
            .ok_or_else(|| ProviderError::ModelNotFound(model_id.to_owned()))
    }
}

fn sum_usage(accounts: &[ProviderAccountView]) -> UsageAccounting {
    let mut total = UsageAccounting::default();
    for acct in accounts {
        total.prompt_tokens = total.prompt_tokens.saturating_add(acct.usage.prompt_tokens);
        total.completion_tokens = total.completion_tokens.saturating_add(acct.usage.completion_tokens);
        total.total_tokens = total.total_tokens.saturating_add(acct.usage.total_tokens);
        total.estimated_cost_usd += acct.usage.estimated_cost_usd;
        total.turn_count = total.turn_count.saturating_add(acct.usage.turn_count);
    }
    total
}

fn validate_sign_in_source(kind: ProviderKind, source: SignInSource) -> Result<(), ProviderError> {
    if !kind.supported_sign_in_sources().contains(&source) {
        return Err(ProviderError::UnsupportedSignInSource { kind, source });
    }
    Ok(())
}

fn validate_non_empty(val: &str, field: &str) -> Result<(), ProviderError> {
    if val.trim().is_empty() {
        return Err(ProviderError::InvalidInput(format!("{field} must not be empty")));
    }
    Ok(())
}

fn validate_endpoint_url(url: &str) -> Result<(), ProviderError> {
    let trimmed = url.trim();
    let valid_scheme =
        trimmed.starts_with("http://") || trimmed.starts_with("https://") || trimmed.starts_with("local://");
    if !valid_scheme || trimmed.len() <= 8 {
        return Err(ProviderError::InvalidEndpoint(format!(
            "endpoint must start with http://, https://, or local:// (got '{trimmed}')"
        )));
    }
    Ok(())
}

fn resolve_endpoint(kind: ProviderKind, override_url: Option<&str>) -> Result<String, ProviderError> {
    match override_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(url) => {
            validate_endpoint_url(url)?;
            Ok(url.to_owned())
        }
        None => Ok(kind.default_endpoint().to_owned()),
    }
}

fn account_thing_id(person_id: &str, account_id: &str) -> Result<ThingId, ProviderError> {
    let sanitize = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect()
    };
    let raw = format!("{VAULT_THING_PREFIX}{}_{}", sanitize(person_id), sanitize(account_id));
    ThingId::try_from(raw.as_str()).map_err(|e| ProviderError::InvalidInput(e.to_string()))
}

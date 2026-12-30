//! Single-flight OAuth token refresh keyed by `(person_id, account_id, credential_epoch)`.

use super::types::ProviderError;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RefreshKey {
    pub person_id: String,
    pub account_id: String,
    pub credential_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefreshedToken {
    pub access_token: String,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefreshOutcome {
    pub new_epoch: u64,
    pub expires_at_ms: u64,
    pub coalesced: bool,
}

pub type RefreshFuture = Pin<Box<dyn Future<Output = Result<RefreshedToken, ProviderError>> + Send>>;

/// Upstream OAuth token refresher abstraction for real HTTP or deterministic test/fuzz drivers.
pub trait OAuthTokenRefresher: Send + Sync {
    fn refresh(&self, person_id: &str, account_id: &str, grant_id: &str, epoch: u64) -> RefreshFuture;
}

/// Default deterministic local refresher used when no external OAuth refresh endpoint is configured.
pub struct LocalStubRefresher {
    pub ttl_ms: u64,
}

impl Default for LocalStubRefresher {
    fn default() -> Self {
        Self { ttl_ms: 3_600_000 }
    }
}

impl OAuthTokenRefresher for LocalStubRefresher {
    fn refresh(&self, _person_id: &str, account_id: &str, grant_id: &str, epoch: u64) -> RefreshFuture {
        let ttl = self.ttl_ms;
        let acct = account_id.to_owned();
        let grant = grant_id.to_owned();
        Box::pin(async move {
            let now = crate::identity::wall_now_ms();
            Ok(RefreshedToken {
                access_token: format!("oauth-refreshed-{acct}-{grant}-e{}", epoch.saturating_add(1)),
                expires_at_ms: now.saturating_add(ttl),
            })
        })
    }
}

type FlightResult = Result<(u64, u64), ProviderError>;

/// Coalesces concurrent OAuth refresh requests sharing the same `(person_id, account_id, credential_epoch)`.
pub struct SingleFlightRefreshCoordinator {
    in_flight: Mutex<HashMap<RefreshKey, broadcast::Sender<FlightResult>>>,
}

impl Default for SingleFlightRefreshCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl SingleFlightRefreshCoordinator {
    pub fn new() -> Self {
        Self {
            in_flight: Mutex::new(HashMap::new()),
        }
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.lock().map_or(0, |g| g.len())
    }

    fn claim_or_subscribe(&self, key: &RefreshKey) -> Result<Option<broadcast::Receiver<FlightResult>>, ProviderError> {
        let mut guard = self
            .in_flight
            .lock()
            .map_err(|_| ProviderError::RefreshFailed("single-flight lock poisoned".to_owned()))?;
        if let Some(tx) = guard.get(key) {
            return Ok(Some(tx.subscribe()));
        }
        let (tx, _rx) = broadcast::channel(1);
        guard.insert(key.clone(), tx);
        Ok(None)
    }

    fn finish_flight(&self, key: &RefreshKey, result: &FlightResult) -> Result<(), ProviderError> {
        let sender = {
            let mut guard = self
                .in_flight
                .lock()
                .map_err(|_| ProviderError::RefreshFailed("single-flight lock poisoned".to_owned()))?;
            guard.remove(key)
        };
        if let Some(tx) = sender {
            // Broadcast send returns Err only when zero followers subscribed, which is normal.
            drop(tx.send(result.clone()));
        }
        Ok(())
    }

    /// Runs `leader_fn` once for `key`; concurrent callers for the same `key` await its broadcast result.
    pub async fn execute<F, Fut>(&self, key: RefreshKey, leader_fn: F) -> Result<RefreshOutcome, ProviderError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = FlightResult>,
    {
        if let Some(mut rx) = self.claim_or_subscribe(&key)? {
            return await_follower(&mut rx).await;
        }
        let result = leader_fn().await;
        self.finish_flight(&key, &result)?;
        result.map(|(new_epoch, expires_at_ms)| RefreshOutcome {
            new_epoch,
            expires_at_ms,
            coalesced: false,
        })
    }

    /// Removes any tracked flight for `(person_id, account_id)` when an account is revoked.
    pub fn cancel_account(&self, person_id: &str, account_id: &str) {
        if let Ok(mut guard) = self.in_flight.lock() {
            guard.retain(|k, _| !(k.person_id == person_id && k.account_id == account_id));
        }
    }
}

async fn await_follower(rx: &mut broadcast::Receiver<FlightResult>) -> Result<RefreshOutcome, ProviderError> {
    match rx.recv().await {
        Ok(Ok((new_epoch, expires_at_ms))) => Ok(RefreshOutcome {
            new_epoch,
            expires_at_ms,
            coalesced: true,
        }),
        Ok(Err(err)) => Err(err),
        Err(_) => Err(ProviderError::RefreshFailed(
            "in-flight refresh channel closed".to_owned(),
        )),
    }
}

pub fn default_refresher() -> Arc<dyn OAuthTokenRefresher> {
    Arc::new(LocalStubRefresher::default())
}

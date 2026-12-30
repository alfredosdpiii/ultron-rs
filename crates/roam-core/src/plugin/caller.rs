use crate::id::{PluginId, PrincipalId, SessionId};
use crate::ports::plugins::{CallId, Generation, Permit};
use crate::wire::codec_error::{ChordError, ChordErrorCode, ChordErrorReason};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CallerIdentity {
    Trusted {
        plugin_id: PluginId,
        generation: Generation,
    },
    VerifiedSession {
        person_id: PrincipalId,
        session_id: SessionId,
    },
    External {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claimed_id: Option<String>,
    },
}

impl CallerIdentity {
    pub fn is_trusted_for_generation(&self, active_gen: Generation) -> bool {
        matches!(self, Self::Trusted { generation, .. } if *generation == active_gen)
    }

    pub fn caller_kind_str(&self) -> &'static str {
        match self {
            Self::Trusted { .. } => "trusted",
            Self::VerifiedSession { .. } => "verified_session",
            Self::External { .. } => "external",
        }
    }

    pub fn caller_id_str(&self) -> Option<&str> {
        match self {
            Self::Trusted { plugin_id, .. } => Some(plugin_id.as_str()),
            Self::VerifiedSession { person_id, .. } => Some(person_id.as_str()),
            Self::External { claimed_id } => claimed_id.as_deref(),
        }
    }

    pub fn verify_against_permit(&self, permit: &Permit, active_gen: Generation) -> Result<(), FacetError> {
        if permit.generation != active_gen {
            return Err(FacetError::StaleGeneration {
                expected: active_gen,
                got: permit.generation,
            });
        }
        if permit.caller_kind != self.caller_kind_str() {
            return Err(FacetError::ForgedCaller {
                reason: format!(
                    "permit caller_kind {:?} does not match caller {:?}",
                    permit.caller_kind,
                    self.caller_kind_str()
                ),
            });
        }
        if permit.caller_id.as_deref() != self.caller_id_str() {
            return Err(FacetError::ForgedCaller {
                reason: "permit caller_id does not match authenticated caller identity".to_owned(),
            });
        }
        if let Self::Trusted { generation, .. } = self
            && *generation != active_gen
        {
            return Err(FacetError::StaleGeneration {
                expected: active_gen,
                got: *generation,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn raw(&self) -> &Arc<AtomicBool> {
        &self.cancelled
    }
}

#[derive(Clone, Debug)]
pub struct CallContext {
    pub call_id: CallId,
    pub generation: Generation,
    pub caller: CallerIdentity,
    pub permit: Option<Permit>,
    pub cancel: CancelToken,
    pub granted_ticks: Vec<String>,
}

impl CallContext {
    pub fn trusted(call_id: CallId, plugin_id: PluginId, generation: Generation) -> Self {
        let permit = Permit {
            generation,
            caller_kind: "trusted".to_owned(),
            caller_id: Some(plugin_id.as_str().to_owned()),
            granted_ticks: Vec::new(),
        };
        Self {
            call_id,
            generation,
            caller: CallerIdentity::Trusted { plugin_id, generation },
            permit: Some(permit),
            cancel: CancelToken::new(),
            granted_ticks: Vec::new(),
        }
    }

    pub fn verified_session(
        call_id: CallId,
        generation: Generation,
        person_id: PrincipalId,
        session_id: SessionId,
    ) -> Self {
        let permit = Permit {
            generation,
            caller_kind: "verified_session".to_owned(),
            caller_id: Some(person_id.as_str().to_owned()),
            granted_ticks: Vec::new(),
        };
        Self {
            call_id,
            generation,
            caller: CallerIdentity::VerifiedSession { person_id, session_id },
            permit: Some(permit),
            cancel: CancelToken::new(),
            granted_ticks: Vec::new(),
        }
    }

    pub fn external(call_id: CallId, generation: Generation, claimed_id: Option<String>) -> Self {
        Self {
            call_id,
            generation,
            caller: CallerIdentity::External { claimed_id },
            permit: None,
            cancel: CancelToken::new(),
            granted_ticks: Vec::new(),
        }
    }

    pub fn with_cancel(mut self, cancel: CancelToken) -> Self {
        self.cancel = cancel;
        self
    }

    pub fn with_permit(mut self, permit: Option<Permit>) -> Self {
        self.permit = permit;
        self
    }

    pub fn check_cancelled(&self) -> Result<(), FacetError> {
        if self.cancel.is_cancelled() {
            return Err(FacetError::Cancelled { call_id: self.call_id });
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FacetError {
    ForgedCaller {
        reason: String,
    },
    StaleGeneration {
        expected: Generation,
        got: Generation,
    },
    Cancelled {
        call_id: CallId,
    },
    OfferNotFound {
        contract: String,
        member: String,
    },
    Collision {
        resource_kind: String,
        key: String,
        existing_plugin: PluginId,
        incoming_plugin: PluginId,
    },
    SchemaIncompatible {
        contract: String,
        requested: u32,
        min_supported: u32,
        current: u32,
        reason: String,
    },
    MissingPeer {
        plugin: PluginId,
        missing_peer: PluginId,
    },
    CyclicUnpreregisterable {
        cycle: Vec<PluginId>,
    },
    WorkerIsolationViolation {
        plugin: PluginId,
        action: String,
    },
    PolicyDenied {
        plugin: PluginId,
        reason: String,
    },
    RegistrationFailed {
        plugin: PluginId,
        reason: String,
    },
    TxError {
        message: String,
    },
    ManifestInvalid {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plugin: Option<PluginId>,
        reason: String,
    },
}

impl FacetError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::ForgedCaller { .. } => "forged_caller",
            Self::StaleGeneration { .. } => "stale_generation",
            Self::Cancelled { .. } => "cancelled",
            Self::OfferNotFound { .. } => "offer_not_found",
            Self::Collision { .. } => "collision",
            Self::SchemaIncompatible { .. } => "schema_incompatible",
            Self::MissingPeer { .. } => "missing_peer",
            Self::CyclicUnpreregisterable { .. } => "cyclic_unpreregisterable",
            Self::WorkerIsolationViolation { .. } => "worker_isolation_violation",
            Self::PolicyDenied { .. } => "policy_denied",
            Self::RegistrationFailed { .. } => "registration_failed",
            Self::TxError { .. } => "tx_error",
            Self::ManifestInvalid { .. } => "manifest_invalid",
        }
    }

    pub fn to_chord_error(&self) -> ChordError {
        let (code, reason) = match self {
            Self::ForgedCaller { .. } | Self::WorkerIsolationViolation { .. } | Self::PolicyDenied { .. } => {
                (ChordErrorCode::Forbidden, None)
            }
            Self::StaleGeneration { .. } => (ChordErrorCode::Gone, None),
            Self::Cancelled { .. } => (ChordErrorCode::Aborted, None),
            Self::OfferNotFound { .. } | Self::MissingPeer { .. } => (ChordErrorCode::NotReady, None),
            Self::SchemaIncompatible { .. } => (ChordErrorCode::ContractMismatch, None),
            Self::Collision { .. } | Self::CyclicUnpreregisterable { .. } | Self::ManifestInvalid { .. } => {
                (ChordErrorCode::Invalid, Some(ChordErrorReason::Args))
            }
            Self::RegistrationFailed { .. } | Self::TxError { .. } => (ChordErrorCode::Unavailable, None),
        };
        ChordError {
            code,
            reason,
            message: self.to_string(),
            details: None,
        }
    }
}

impl fmt::Display for FacetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ForgedCaller { reason } => write!(f, "forged caller rejected: {reason}"),
            Self::StaleGeneration { expected, got } => {
                write!(f, "stale generation: expected {}, got {}", expected.0, got.0)
            }
            Self::Cancelled { call_id } => write!(f, "call {} was cancelled", call_id.0),
            Self::OfferNotFound { contract, member } => {
                write!(f, "offer not found: {contract}.{member}")
            }
            Self::Collision {
                resource_kind,
                key,
                existing_plugin,
                incoming_plugin,
            } => write!(
                f,
                "{resource_kind} collision on {key:?}: already owned by {existing_plugin}, rejected for {incoming_plugin}"
            ),
            Self::SchemaIncompatible {
                contract,
                requested,
                min_supported,
                current,
                reason,
            } => write!(
                f,
                "schema incompatible for {contract}: requested v{requested}, supported v{min_supported}..=v{current} ({reason})"
            ),
            Self::MissingPeer { plugin, missing_peer } => {
                write!(f, "plugin {plugin} requires missing peer {missing_peer}")
            }
            Self::CyclicUnpreregisterable { cycle } => {
                let joined = cycle.iter().map(PluginId::as_str).collect::<Vec<_>>().join(" -> ");
                write!(f, "cyclic dependency cannot preregister atomically: {joined}")
            }
            Self::WorkerIsolationViolation { plugin, action } => {
                write!(f, "worker isolation violation by {plugin}: {action}")
            }
            Self::PolicyDenied { plugin, reason } => {
                write!(f, "plugin {plugin} denied by policy: {reason}")
            }
            Self::RegistrationFailed { plugin, reason } => {
                write!(f, "plugin {plugin} registration failed: {reason}")
            }
            Self::TxError { message } => write!(f, "transaction error: {message}"),
            Self::ManifestInvalid { plugin, reason } => match plugin {
                Some(id) => write!(f, "invalid manifest for {id}: {reason}"),
                None => write!(f, "invalid manifest: {reason}"),
            },
        }
    }
}

impl std::error::Error for FacetError {}

impl From<ChordError> for FacetError {
    fn from(value: ChordError) -> Self {
        Self::TxError {
            message: value.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_permit_verifies_and_rejects_mismatches() {
        let plugin_id: PluginId = "pi.things".parse().unwrap();
        let ctx = CallContext::trusted(CallId(1), plugin_id, Generation(3));
        let permit = ctx.permit.as_ref().unwrap();
        assert!(ctx.caller.verify_against_permit(permit, Generation(3)).is_ok());

        let stale = ctx.caller.verify_against_permit(permit, Generation(4));
        assert!(matches!(stale, Err(FacetError::StaleGeneration { .. })));

        let forged = CallerIdentity::External {
            claimed_id: Some("pi.things".to_owned()),
        };
        assert!(matches!(
            forged.verify_against_permit(permit, Generation(3)),
            Err(FacetError::ForgedCaller { .. })
        ));
    }

    #[test]
    fn cancel_token_trips_call_context() {
        let plugin_id: PluginId = "pi.sessions".parse().unwrap();
        let token = CancelToken::new();
        let ctx = CallContext::trusted(CallId(7), plugin_id, Generation(1)).with_cancel(token.clone());
        assert!(ctx.check_cancelled().is_ok());
        token.cancel();
        assert_eq!(ctx.check_cancelled(), Err(FacetError::Cancelled { call_id: CallId(7) }));
    }
}

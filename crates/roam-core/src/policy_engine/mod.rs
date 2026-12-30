//! Pure layered policy compiler, value/lock resolver, lock state machine, runtime judgements, and value-free reports.

pub mod compile;
pub mod judge;
pub mod locks;
pub mod matcher;
pub mod report;
pub mod values;

pub use compile::{
    CompileOptions, CompiledPolicy, InvalidRestriction, KindEntry, KindLockSpec, KindPolicy, KindValueField,
    LayerAllow, LayerDeny, LayerInput, LayerReadState, MakePolicy, MakeRule, compile_policy, same_kind_policy,
    strongest,
};
pub use judge::{
    Block, BlockReason, Declaration, JudgedRow, KeptClaim, LockedKeep, MakeCheck, PolicyNow, RunsState, Writer,
    binds_server, kept_refusal, lock_block, lock_refusal, make_block, protects, restriction_block, row_block,
    run_block, write_block,
};
pub use locks::{
    BindLockArgs, LockEntry, LockGate, LockOutcome, LockRequest, LockRequests, LockSettled, LockedField, Locks,
    NOT_HELD_KEY,
};
pub use matcher::{
    CompiledMatcher, Matcher, PolicyMatcher, ThingRuns, UrlParts, compile_matcher, matches, path_below, same_runs,
    url_parts,
};
pub use report::{
    ConfigEntryReport, ConfigEntryStatus, FieldReportState, KindPolicyReport, KindRestrictionReport, LockReportState,
    PolicyLayerReport, PolicyReport, PolicyValueEntryReport, PolicyValueFieldReport, PolicyValuesInputs,
    PolicyValuesReport, build_policy_report, build_policy_values_report, values_entries,
};
pub use values::{KindValues, ValueEntry, ValueFieldSchema, check_value_schema, kind_values_of, value_entries_of};

use crate::config::pointer_of;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Policy config layers ordered strongest first (`Admin > Organization > Pi`).
pub const POLICY_LAYERS: [PolicyLayer; 3] = [PolicyLayer::Admin, PolicyLayer::Organization, PolicyLayer::Pi];

/// Restricting layers ordered strongest first (the Pi's own file never restricts).
pub const RESTRICTING_LAYERS: [RestrictingLayer; 2] = [RestrictingLayer::Admin, RestrictingLayer::Organization];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyLayer {
    Admin,
    Organization,
    Pi,
}

impl PolicyLayer {
    pub const fn rank(self) -> usize {
        match self {
            Self::Admin => 0,
            Self::Organization => 1,
            Self::Pi => 2,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Organization => "organization",
            Self::Pi => "pi",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Admin => "device policy",
            Self::Organization => "the organization's policy",
            Self::Pi => "pi.json",
        }
    }

    pub const fn as_restricting(self) -> Option<RestrictingLayer> {
        match self {
            Self::Admin => Some(RestrictingLayer::Admin),
            Self::Organization => Some(RestrictingLayer::Organization),
            Self::Pi => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestrictingLayer {
    Admin,
    Organization,
}

impl RestrictingLayer {
    pub const fn rank(self) -> usize {
        match self {
            Self::Admin => 0,
            Self::Organization => 1,
        }
    }

    pub const fn as_layer(self) -> PolicyLayer {
        match self {
            Self::Admin => PolicyLayer::Admin,
            Self::Organization => PolicyLayer::Organization,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Organization => "organization",
        }
    }
}

/// Returns true iff `layer` is at least as strong as `than` (`Admin >= Organization >= Pi`).
pub const fn at_least(layer: PolicyLayer, than: PolicyLayer) -> bool {
    layer.rank() <= than.rank()
}

/// Structured value-free diagnostic message matching upstream `MessageData`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessageData {
    pub namespace: String,
    pub key: String,
    #[serde(default)]
    pub params: Vec<String>,
}

impl MessageData {
    pub fn things(key: impl Into<String>) -> Self {
        Self {
            namespace: "things".to_owned(),
            key: key.into(),
            params: Vec::new(),
        }
    }

    pub fn things_with(key: impl Into<String>, params: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            namespace: "things".to_owned(),
            key: key.into(),
            params: params.into_iter().map(Into::into).collect(),
        }
    }
}

/// An entry left out or a kind blocked, value-free: where (JSON pointer) and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyProblem {
    pub layer: PolicyLayer,
    pub at: String,
    pub why: MessageData,
}

/// RFC 6901 JSON pointer into `kinds.<key>.<segments...>`.
pub fn kind_pointer(key: &str, segments: &[&str]) -> String {
    let mut parts = Vec::with_capacity(2 + segments.len());
    parts.push("kinds".to_owned());
    parts.push(key.to_owned());
    for seg in segments {
        parts.push((*seg).to_owned());
    }
    pointer_of(&parts)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyRefusal {
    Locked {
        kind: String,
        field: String,
        by: PolicyLayer,
    },
    Kept {
        thing: String,
        lock_kind: String,
        lock_field: String,
        by: PolicyLayer,
        inside: bool,
    },
    Unavailable,
}

impl fmt::Display for PolicyRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locked { kind, field, by } => {
                write!(f, "things: {kind}'s {field} is locked by {}", by.as_str())
            }
            Self::Kept {
                thing,
                lock_kind,
                lock_field,
                by,
                ..
            } => write!(
                f,
                "things: {thing} is kept while {lock_kind}'s {lock_field} is locked by {}",
                by.as_str()
            ),
            Self::Unavailable => f.write_str("things: the policy isn't installed yet"),
        }
    }
}

impl std::error::Error for PolicyRefusal {}

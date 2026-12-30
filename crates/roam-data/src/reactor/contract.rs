//! Typed Chord contract declarations, canonical `d5c6ac06` fingerprints, defaults, and admission refusals.

use crate::schema::fingerprint::NORMAL_FORM_VERSION;
use crate::schema::hash64;
use chord_delta::OrderedSpec;
use roam_core::wire::{CauseKind, ChordError, ChordErrorCode, FailureCause, HoldPayload, WireError};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Whether a contract is local-only or exposed over remote links (`d5c6ac06` normal form).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContractKind {
    Local,
    Remote,
}

impl ContractKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }
}

/// Declaration of one contract member.
#[derive(Clone, Debug, PartialEq)]
pub enum MemberSpec {
    State {
        schema: Value,
        followed: bool,
        default_value: Value,
    },
    Ordered {
        item_schema: Value,
        spec: OrderedSpec,
        default_rows: Vec<Value>,
    },
    Method {
        args_schema: Value,
        result_schema: Value,
    },
    Event {
        schema: Value,
    },
}

impl MemberSpec {
    pub fn to_normal_json(&self) -> Value {
        let mut m = Map::new();
        match self {
            Self::State { schema, followed, .. } => {
                m.insert("state".to_owned(), canonicalize_schema(schema));
                if *followed {
                    m.insert("followed".to_owned(), Value::Bool(true));
                }
            }
            Self::Ordered { item_schema, spec, .. } => {
                let mut inner = Map::new();
                inner.insert("item".to_owned(), canonicalize_schema(item_schema));
                inner.insert("key".to_owned(), string_array(&spec.key));
                inner.insert("order".to_owned(), string_array(&spec.order));
                inner.insert(
                    "direction".to_owned(),
                    Value::String(spec.direction.as_str().to_owned()),
                );
                m.insert("ordered".to_owned(), Value::Object(inner));
            }
            Self::Method {
                args_schema,
                result_schema,
            } => {
                m.insert("args".to_owned(), canonicalize_schema(args_schema));
                m.insert("result".to_owned(), canonicalize_schema(result_schema));
            }
            Self::Event { schema } => {
                m.insert("event".to_owned(), canonicalize_schema(schema));
            }
        }
        Value::Object(m)
    }
}

fn string_array(items: &[String]) -> Value {
    Value::Array(items.iter().cloned().map(Value::String).collect())
}

/// Named capability tick granting a set of contract members (D149).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TickSpec {
    pub name: String,
    pub gives: Vec<String>,
}

/// Result of admitting a `hold`: indices into sorted grants and the granted member names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantDecision {
    pub granted_indices: Vec<u64>,
    pub state_members: Vec<String>,
    pub method_names: Vec<String>,
    pub event_names: Vec<String>,
}

/// Admission / refusal hook invoked for every incoming `hold` on a contract.
pub type AdmissionHook =
    Arc<dyn Fn(&ContractDeclaration, &HoldPayload) -> Result<GrantDecision, Box<FailureCause>> + Send + Sync>;

/// Versioned Chord contract declaration with deterministic `d5c6ac06` fingerprinting.
#[derive(Clone)]
pub struct ContractDeclaration {
    pub name: String,
    pub kind: ContractKind,
    pub version: u64,
    pub params_schema: Value,
    pub members: BTreeMap<String, MemberSpec>,
    pub ticks: Vec<TickSpec>,
    pub grantable: Vec<String>,
    pub admission: Option<AdmissionHook>,
}

impl ContractDeclaration {
    pub fn remote(name: impl Into<String>, version: u64, params_schema: Value) -> Self {
        Self {
            name: name.into(),
            kind: ContractKind::Remote,
            version,
            params_schema,
            members: BTreeMap::new(),
            ticks: Vec::new(),
            grantable: Vec::new(),
            admission: None,
        }
    }

    pub fn local(name: impl Into<String>, version: u64, params_schema: Value) -> Self {
        Self {
            name: name.into(),
            kind: ContractKind::Local,
            version,
            params_schema,
            members: BTreeMap::new(),
            ticks: Vec::new(),
            grantable: Vec::new(),
            admission: None,
        }
    }

    pub fn with_state(mut self, name: impl Into<String>, schema: Value, default_value: Value) -> Self {
        self.members.insert(
            name.into(),
            MemberSpec::State {
                schema,
                followed: false,
                default_value,
            },
        );
        self
    }

    pub fn with_followed_state(mut self, name: impl Into<String>, schema: Value, default_value: Value) -> Self {
        let name = name.into();
        self.members.insert(
            name,
            MemberSpec::State {
                schema,
                followed: true,
                default_value,
            },
        );
        self
    }

    pub fn with_ordered(
        mut self,
        name: impl Into<String>,
        item_schema: Value,
        spec: OrderedSpec,
        default_rows: Vec<Value>,
    ) -> Self {
        self.members.insert(
            name.into(),
            MemberSpec::Ordered {
                item_schema,
                spec,
                default_rows,
            },
        );
        self
    }

    pub fn with_method(mut self, name: impl Into<String>, args_schema: Value, result_schema: Value) -> Self {
        self.members.insert(
            name.into(),
            MemberSpec::Method {
                args_schema,
                result_schema,
            },
        );
        self
    }

    pub fn with_event(mut self, name: impl Into<String>, schema: Value) -> Self {
        self.members.insert(name.into(), MemberSpec::Event { schema });
        self
    }

    pub fn with_tick(mut self, name: impl Into<String>, mut gives: Vec<String>) -> Self {
        gives.sort();
        gives.dedup();
        self.ticks.push(TickSpec {
            name: name.into(),
            gives,
        });
        self.ticks.sort_by(|a, b| a.name.cmp(&b.name));
        self
    }

    pub fn with_grantable(mut self, members: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.grantable = members.into_iter().map(Into::into).collect();
        self.grantable.sort();
        self.grantable.dedup();
        self
    }

    pub fn with_admission(mut self, hook: AdmissionHook) -> Self {
        self.admission = Some(hook);
        self
    }

    /// Canonical 16-hex-char fingerprint matching `packages/chord/src/contracts/fingerprint.ts` (`d5c6ac06`).
    pub fn fingerprint(&self) -> String {
        let mut root = Map::new();
        root.insert("normalFormVersion".to_owned(), Value::from(NORMAL_FORM_VERSION));
        root.insert("value".to_owned(), self.version_normal());
        hash64(&Value::Object(root).to_string())
    }

    /// Normal form object `{ kind, params, members[, ticks] }` with exact `d5c6ac06` key ordering.
    pub fn version_normal(&self) -> Value {
        let mut value = Map::new();
        value.insert("kind".to_owned(), Value::String(self.kind.as_str().to_owned()));
        value.insert("params".to_owned(), canonicalize_schema(&self.params_schema));
        value.insert("members".to_owned(), self.members_normal());
        if self.kind == ContractKind::Remote {
            let mut sorted_ticks = self.ticks.clone();
            sorted_ticks.sort_by(|a, b| a.name.cmp(&b.name));
            let ticks_json: Vec<Value> = sorted_ticks
                .into_iter()
                .map(|mut tick| {
                    tick.gives.sort();
                    let mut obj = Map::new();
                    obj.insert("name".to_owned(), Value::String(tick.name));
                    obj.insert(
                        "gives".to_owned(),
                        Value::Array(tick.gives.into_iter().map(Value::String).collect()),
                    );
                    Value::Object(obj)
                })
                .collect();
            value.insert("ticks".to_owned(), Value::Array(ticks_json));
        }
        Value::Object(value)
    }

    fn members_normal(&self) -> Value {
        let mut out = Map::new();
        for (name, spec) in &self.members {
            out.insert(name.clone(), spec.to_normal_json());
        }
        Value::Object(out)
    }

    /// Sorted grant names (`ticks` + `grantable`) corresponding to `BoundEntry.granted` wire indices.
    pub fn sorted_grant_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .ticks
            .iter()
            .map(|t| t.name.clone())
            .chain(self.grantable.iter().cloned())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    pub fn sorted_state_names(&self) -> Vec<String> {
        self.members
            .iter()
            .filter(|(_, spec)| matches!(spec, MemberSpec::State { .. } | MemberSpec::Ordered { .. }))
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub fn sorted_method_names(&self) -> Vec<String> {
        self.members
            .iter()
            .filter(|(_, spec)| matches!(spec, MemberSpec::Method { .. }))
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub fn sorted_event_names(&self) -> Vec<String> {
        self.members
            .iter()
            .filter(|(_, spec)| matches!(spec, MemberSpec::Event { .. }))
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub fn default_state_value(&self, member: &str) -> Value {
        match self.members.get(member) {
            Some(MemberSpec::State { default_value, .. }) => default_value.clone(),
            Some(MemberSpec::Ordered { default_rows, .. }) => Value::Array(default_rows.clone()),
            _ => Value::Null,
        }
    }

    /// Resolve a `hold` into either a [`GrantDecision`] (defaulting to granting all declared members/ticks)
    /// or a coded [`FailureCause`] refusal.
    pub fn admit(&self, hold: &HoldPayload) -> Result<GrantDecision, Box<FailureCause>> {
        if hold.version != self.version || hold.fingerprint != self.fingerprint() {
            return Err(Box::new(FailureCause {
                kind: CauseKind::Broken,
                error: WireError::Chord {
                    error: ChordError {
                        code: ChordErrorCode::ContractMismatch,
                        reason: None,
                        message: format!(
                            "contract {} mismatch: expected v{} ({}), got v{} ({})",
                            self.name,
                            self.version,
                            self.fingerprint(),
                            hold.version,
                            hold.fingerprint
                        ),
                        details: None,
                    },
                },
            }));
        }
        if let Some(hook) = &self.admission {
            return hook(self, hold);
        }
        Ok(self.grant_all())
    }

    /// Build a [`GrantDecision`] granting every declared tick, grantable member, state member, and method.
    pub fn grant_all(&self) -> GrantDecision {
        let grant_names = self.sorted_grant_names();
        let granted_indices = (0..grant_names.len() as u64).collect();
        GrantDecision {
            granted_indices,
            state_members: self.sorted_state_names(),
            method_names: self.sorted_method_names(),
            event_names: self.sorted_event_names(),
        }
    }

    /// Build a [`GrantDecision`] for a specific subset of grant names (tick or individual member names).
    pub fn grant_subset(&self, requested_grants: &[&str]) -> GrantDecision {
        let all_grants = self.sorted_grant_names();
        let req_set: BTreeSet<&str> = requested_grants.iter().copied().collect();
        let mut granted_indices = Vec::new();
        let mut allowed_members: BTreeSet<String> = BTreeSet::new();

        for (idx, grant) in all_grants.iter().enumerate() {
            if req_set.contains(grant.as_str()) {
                granted_indices.push(idx as u64);
                if let Some(tick) = self.ticks.iter().find(|t| &t.name == grant) {
                    allowed_members.extend(tick.gives.iter().cloned());
                } else {
                    allowed_members.insert(grant.clone());
                }
            }
        }
        let state_members = self
            .sorted_state_names()
            .into_iter()
            .filter(|name| allowed_members.contains(name))
            .collect();
        let method_names = self
            .sorted_method_names()
            .into_iter()
            .filter(|name| allowed_members.contains(name))
            .collect();
        let event_names = self
            .sorted_event_names()
            .into_iter()
            .filter(|name| allowed_members.contains(name))
            .collect();

        GrantDecision {
            granted_indices,
            state_members,
            method_names,
            event_names,
        }
    }
}

/// Recursively sort object keys to produce canonical JSON schema normal form.
pub fn canonicalize_schema(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: BTreeMap<&str, &Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.as_str(), v);
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k.to_owned(), canonicalize_schema(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_schema).collect()),
        other => other.clone(),
    }
}

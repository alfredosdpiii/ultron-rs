//! Seeded-kind lock request state machine (`policy-locks.ts`): serial fence, attempt deadline, verified-read settlement.

use crate::id::ThingId;
use crate::policy_engine::compile::{CompiledPolicy, KindLockSpec, KindPolicy, same_kind_policy};
use crate::policy_engine::{MessageData, PolicyLayer};
use crate::world::KindFacts;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Message key used when a verified read does not match the bound lock value.
pub const NOT_HELD_KEY: &str = "policyLockNotHeld";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LockedField {
    Frozen,
    Value { value: Value },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LockGate {
    Applying {
        by: PolicyLayer,
        seed: Option<ThingId>,
        since_ms: i64,
        fields: BTreeMap<String, LockedField>,
    },
    HeldClosed {
        by: PolicyLayer,
        seed: Option<ThingId>,
        why: MessageData,
        fields: BTreeMap<String, LockedField>,
    },
}

impl LockGate {
    pub const fn by(&self) -> PolicyLayer {
        match self {
            Self::Applying { by, .. } | Self::HeldClosed { by, .. } => *by,
        }
    }

    pub fn seed(&self) -> Option<&ThingId> {
        match self {
            Self::Applying { seed, .. } | Self::HeldClosed { seed, .. } => seed.as_ref(),
        }
    }

    pub fn fields(&self) -> &BTreeMap<String, LockedField> {
        match self {
            Self::Applying { fields, .. } | Self::HeldClosed { fields, .. } => fields,
        }
    }

    pub fn with_seed(&self, new_seed: Option<ThingId>) -> Self {
        match self {
            Self::Applying {
                by, since_ms, fields, ..
            } => Self::Applying {
                by: *by,
                seed: new_seed,
                since_ms: *since_ms,
                fields: fields.clone(),
            },
            Self::HeldClosed { by, why, fields, .. } => Self::HeldClosed {
                by: *by,
                seed: new_seed,
                why: why.clone(),
                fields: fields.clone(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockEntry {
    pub by: PolicyLayer,
    pub seed: Option<ThingId>,
    pub registration_epoch: u64,
    pub fields: BTreeMap<String, LockedField>,
}

/// Snapshot lock state: requests not yet in force (`gates`) and those in force (`locked`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Locks {
    pub gates: BTreeMap<String, LockGate>,
    pub locked: BTreeMap<String, LockEntry>,
}

/// One kind's lock request with its monotonic serial fence and registration epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockRequest {
    pub serial: u64,
    pub policy: KindPolicy,
    pub lock: KindLockSpec,
    pub registration_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockOutcome {
    Read(BTreeMap<String, Value>),
    Failed(MessageData),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockSettled {
    pub locks: Option<Locks>,
    pub taken: bool,
}

/// Parameters for binding a lock request to its seeded thing and converted values.
#[derive(Clone, Debug)]
pub struct BindLockArgs<'a> {
    pub kind: &'a str,
    pub serial: u64,
    pub seed: ThingId,
    pub values: &'a BTreeMap<String, Value>,
    pub now_ms: i64,
}

/// State machine tracking active lock requests, serial fences, attempt timestamps, and verified-read settlement.
#[derive(Clone, Debug, Default)]
pub struct LockRequests {
    requests: BTreeMap<String, LockRequest>,
    serial: u64,
}

impl LockRequests {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn requests(&self) -> &BTreeMap<String, LockRequest> {
        &self.requests
    }

    pub fn request_for(&self, kind: &str) -> Option<&LockRequest> {
        self.requests.get(kind)
    }

    /// Reconciles lock requests for an install of `compiled` over registered `(facts, registration_epoch)`.
    /// When `anew` is true (e.g. after a restore), every requested lock is gated fresh with a new serial.
    pub fn install<'a, F>(
        &mut self,
        before: Option<&Locks>,
        compiled: &CompiledPolicy,
        kinds: impl IntoIterator<Item = (&'a KindFacts, u64)>,
        anew: bool,
        now_ms: i64,
        mut seed_of: F,
    ) -> Locks
    where
        F: FnMut(&str) -> Option<ThingId>,
    {
        let mut next_requests = BTreeMap::new();
        let mut out = Locks::default();

        for (facts, registration_epoch) in kinds {
            if facts.withholds.is_none() {
                continue;
            }
            let Some(policy) = compiled.of(facts) else {
                continue;
            };
            let Some(ref lock) = policy.lock else {
                continue;
            };
            if !anew
                && self.carry_forward(
                    &facts.kind,
                    registration_epoch,
                    &policy,
                    before,
                    &mut next_requests,
                    &mut out,
                )
            {
                continue;
            }
            self.serial += 1;
            let req = LockRequest {
                serial: self.serial,
                policy: policy.clone(),
                lock: lock.clone(),
                registration_epoch,
            };
            out.gates
                .insert(facts.kind.clone(), make_applying(&req, seed_of(&facts.kind), now_ms));
            next_requests.insert(facts.kind.clone(), req);
        }

        self.requests = next_requests;
        out
    }

    fn carry_forward(
        &self,
        kind: &str,
        registration_epoch: u64,
        policy: &KindPolicy,
        before: Option<&Locks>,
        next_requests: &mut BTreeMap<String, LockRequest>,
        out: &mut Locks,
    ) -> bool {
        let Some(prev) = self.requests.get(kind) else {
            return false;
        };
        if prev.registration_epoch != registration_epoch || !same_kind_policy(Some(&prev.policy), Some(policy)) {
            return false;
        }
        next_requests.insert(kind.to_owned(), prev.clone());
        if let Some(gate) = before.and_then(|b| b.gates.get(kind)) {
            out.gates.insert(kind.to_owned(), gate.clone());
        }
        if let Some(entry) = before.and_then(|b| b.locked.get(kind)) {
            out.locked.insert(kind.to_owned(), entry.clone());
        }
        true
    }

    /// Binds a newly created seeded thing into an unbound gate.
    pub fn seed_made(&self, now: &Locks, kind: &str, seed: ThingId) -> Option<Locks> {
        let gate = now.gates.get(kind)?;
        if gate.seed().is_some() {
            return None;
        }
        let mut next = now.clone();
        next.gates.insert(kind.to_owned(), gate.with_seed(Some(seed)));
        Some(next)
    }

    /// Binds request `args.serial` to `args.seed` and converted field values (missing fields stay `Frozen`).
    /// If the request was released or held closed, re-gates it into `Applying` with fresh `now_ms`.
    pub fn bind(&self, now: &Locks, args: BindLockArgs<'_>) -> Option<Locks> {
        let req = self.current(args.kind, args.serial)?;
        if now.locked.contains_key(args.kind) {
            return None;
        }
        let fields = bound_fields(&req.lock.fields, args.values);
        let since_ms = next_bind_since(now.gates.get(args.kind), &args.seed, &fields, args.now_ms)?;
        let mut next = now.clone();
        next.gates.insert(
            args.kind.to_owned(),
            LockGate::Applying {
                by: req.lock.by,
                seed: Some(args.seed),
                since_ms,
                fields,
            },
        );
        Some(next)
    }

    /// Settles request `serial` from a verified read or failure.
    pub fn settle(&self, now: &Locks, kind: &str, serial: u64, outcome: LockOutcome) -> LockSettled {
        let Some(req) = self.current(kind, serial) else {
            return unchanged_settled();
        };
        if now.locked.contains_key(kind) {
            return unchanged_settled();
        }
        let Some(gate) = now.gates.get(kind) else {
            return settle_without_gate(&outcome);
        };
        match outcome {
            LockOutcome::Failed(why) => LockSettled {
                locks: Some(fail_gate(now, kind, req, gate, why)),
                taken: true,
            },
            LockOutcome::Read(read_map) => settle_read(now, kind, req, gate, &read_map),
        }
    }

    /// Expires attempt `since_ms` of request `serial` if still `Applying` in that exact attempt.
    pub fn expire(&self, now: &Locks, kind: &str, serial: u64, since_ms: i64, why: MessageData) -> Option<Locks> {
        let req = self.current(kind, serial)?;
        let gate = now.gates.get(kind)?;
        let LockGate::Applying { since_ms: cur, .. } = gate else {
            return None;
        };
        if *cur != since_ms {
            return None;
        }
        Some(fail_gate(now, kind, req, gate, why))
    }

    fn current(&self, kind: &str, serial: u64) -> Option<&LockRequest> {
        self.requests.get(kind).filter(|req| req.serial == serial)
    }
}

fn unchanged_settled() -> LockSettled {
    LockSettled {
        locks: None,
        taken: true,
    }
}

fn settle_without_gate(outcome: &LockOutcome) -> LockSettled {
    match outcome {
        LockOutcome::Failed(_) => unchanged_settled(),
        LockOutcome::Read(_) => LockSettled {
            locks: None,
            taken: false,
        },
    }
}

fn next_bind_since(
    prev: Option<&LockGate>,
    seed: &ThingId,
    fields: &BTreeMap<String, LockedField>,
    now_ms: i64,
) -> Option<i64> {
    let Some(LockGate::Applying {
        seed: prev_seed,
        fields: prev_fields,
        since_ms,
        ..
    }) = prev
    else {
        return Some(now_ms);
    };
    if prev_seed.as_ref() == Some(seed) && prev_fields == fields {
        return None;
    }
    Some(*since_ms)
}

fn bound_fields(lock_fields: &[String], values: &BTreeMap<String, Value>) -> BTreeMap<String, LockedField> {
    let mut fields = BTreeMap::new();
    for field in lock_fields {
        let lf = match values.get(field) {
            Some(value) => LockedField::Value { value: value.clone() },
            None => LockedField::Frozen,
        };
        fields.insert(field.clone(), lf);
    }
    fields
}

fn settle_read(
    now: &Locks,
    kind: &str,
    req: &LockRequest,
    gate: &LockGate,
    read_map: &BTreeMap<String, Value>,
) -> LockSettled {
    let LockGate::Applying { fields, .. } = gate else {
        return LockSettled {
            locks: None,
            taken: false,
        };
    };
    let Some(verified) = verify_locked_fields(fields, read_map) else {
        return LockSettled {
            locks: Some(fail_gate(now, kind, req, gate, MessageData::things(NOT_HELD_KEY))),
            taken: true,
        };
    };
    LockSettled {
        locks: Some(promote_to_locked(now, kind, req, gate, verified)),
        taken: true,
    }
}

fn promote_to_locked(
    now: &Locks,
    kind: &str,
    req: &LockRequest,
    gate: &LockGate,
    fields: BTreeMap<String, LockedField>,
) -> Locks {
    let mut next = now.clone();
    next.gates.remove(kind);
    next.locked.insert(
        kind.to_owned(),
        LockEntry {
            by: gate.by(),
            seed: gate.seed().cloned(),
            registration_epoch: req.registration_epoch,
            fields,
        },
    );
    next
}

fn verify_locked_fields(
    expected_fields: &BTreeMap<String, LockedField>,
    read_map: &BTreeMap<String, Value>,
) -> Option<BTreeMap<String, LockedField>> {
    let mut verified = BTreeMap::new();
    for (field, expected) in expected_fields {
        let actual = read_map.get(field);
        match expected {
            LockedField::Value { value } => {
                if actual != Some(value) {
                    return None;
                }
                verified.insert(field.clone(), expected.clone());
            }
            LockedField::Frozen => {
                let held = match actual {
                    Some(val) => LockedField::Value { value: val.clone() },
                    None => LockedField::Frozen,
                };
                verified.insert(field.clone(), held);
            }
        }
    }
    Some(verified)
}

fn make_applying(req: &LockRequest, seed: Option<ThingId>, now_ms: i64) -> LockGate {
    let mut fields = BTreeMap::new();
    for field in &req.lock.fields {
        fields.insert(field.clone(), LockedField::Frozen);
    }
    LockGate::Applying {
        by: req.lock.by,
        seed,
        since_ms: now_ms,
        fields,
    }
}

fn fail_gate(now: &Locks, kind: &str, req: &LockRequest, gate: &LockGate, why: MessageData) -> Locks {
    let mut next = now.clone();
    // The Pi's own lock is released on failure; device/organization policy holds closed.
    if req.lock.by == PolicyLayer::Pi {
        next.gates.remove(kind);
    } else {
        next.gates.insert(
            kind.to_owned(),
            LockGate::HeldClosed {
                by: req.lock.by,
                seed: gate.seed().cloned(),
                why,
                fields: gate.fields().clone(),
            },
        );
    }
    next
}

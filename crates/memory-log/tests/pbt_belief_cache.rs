//! Seeded stateful property test for MemoryStore L0 hot-cache beliefs, citations,
//! invalidation, supersede/falsify/conflict transitions, and sessions_filter across reopens.

use std::collections::BTreeMap;

use memory_log::{BeliefStatus, EventFilter, EventRef, MemoryStore, NewEvent};
use ultron_json::{json_object, JsonMap, JsonValue as Value};

use crate::common::TempDir;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

#[derive(Clone, Debug)]
struct ModelEntry {
    value: Value,
    citations: Vec<EventRef>,
    expires_ms: Option<i64>,
    status: BeliefStatus,
}

const SESSIONS: &[&str] = &["sess-a", "sess-b", "sess-c"];
const KEYS: &[&str] = &["k0", "k1", "k2", "k3", "k4", "k5"];
const ROLES: &[&str] = &["user", "assistant", "system"];
const KINDS: &[&str] = &["message", "tool", "tombstone"];
const WORDS: &[&str] = &["alpha", "bravo", "charlie", "delta", "echo", "foxtrot"];

struct Harness {
    store: MemoryStore,
    model: BTreeMap<String, ModelEntry>,
    refs: Vec<EventRef>,
    now_ms: i64,
}

impl Harness {
    fn step_append(&mut self, rng: &mut Rng, step: usize) {
        let sess = SESSIONS[rng.below(SESSIONS.len())];
        let role = ROLES[rng.below(ROLES.len())];
        let kind = KINDS[rng.below(KINDS.len())];
        let text = format!(
            "{} {} step{step}",
            WORDS[rng.below(WORDS.len())],
            WORDS[rng.below(WORDS.len())]
        );
        let ev = self
            .store
            .append(
                sess,
                NewEvent {
                    ts_ms: self.now_ms,
                    role: role.to_string(),
                    kind: kind.to_string(),
                    text,
                    meta: JsonMap::new(),
                },
            )
            .unwrap();
        self.refs.push(EventRef::new(sess, ev.seq));
    }

    fn step_put(&mut self, rng: &mut Rng, seed: u64, step: usize) {
        let key = KEYS[rng.below(KEYS.len())];
        let val = json_object!("claim" => format!("claim-{seed}-{step}"));
        let mut cites = Vec::new();
        if !self.refs.is_empty() {
            for _ in 0..rng.below(3) {
                cites.push(self.refs[rng.below(self.refs.len())].clone());
            }
        }
        let expires = (rng.below(3) == 0).then(|| self.now_ms + 300 + (rng.below(1200) as i64));
        let entry = self
            .store
            .cache_put(key, val.clone(), cites.clone(), self.now_ms, expires)
            .unwrap();
        assert_eq!(entry.status, BeliefStatus::Confirmed);
        self.model.insert(
            key.to_string(),
            ModelEntry {
                value: val,
                citations: cites,
                expires_ms: expires,
                status: BeliefStatus::Confirmed,
            },
        );
    }

    fn step_epistemic(&mut self, rng: &mut Rng, seed: u64, step: usize, op: usize) {
        let key = KEYS[rng.below(KEYS.len())];
        match op {
            4 => {
                let got = self.store.cache_confirm(key, self.now_ms).unwrap();
                let Some(m) = self.model.get_mut(key) else {
                    assert!(got.is_none());
                    return;
                };

                assert_eq!(got.unwrap().status, BeliefStatus::Confirmed);
                m.status = BeliefStatus::Confirmed;
            }
            5 => {
                let got = self.store.cache_falsify(key, self.now_ms).unwrap();
                let Some(m) = self.model.get_mut(key) else {
                    assert!(got.is_none());
                    return;
                };

                assert_eq!(got.unwrap().status, BeliefStatus::Falsified);
                m.status = BeliefStatus::Falsified;
            }
            6 => {
                let new_k = KEYS[rng.below(KEYS.len())];
                if key == new_k || !self.model.contains_key(key) {
                    return;
                }

                let val = json_object!("supersede" => format!("{seed}-{step}"));
                let now_ms = self.now_ms;
                let superseded =
                    self.store.cache_supersede(key, new_k, val.clone(), Vec::new(), now_ms);
                let _ = superseded.unwrap();

                self.model.get_mut(key).unwrap().status = BeliefStatus::Superseded;
                let entry = ModelEntry {
                    value: val,
                    citations: Vec::new(),
                    expires_ms: None,
                    status: BeliefStatus::Confirmed,
                };

                self.model.insert(new_k.to_string(), entry);
            }
            _ => {
                let kb = KEYS[rng.below(KEYS.len())];
                if key != kb {
                    self.mark_conflict(key, kb, seed, step);
                }
            }
        }
    }

    fn mark_conflict(&mut self, key: &str, kb: &str, seed: u64, step: usize) {
        let marked = self.store.cache_mark_conflict(key, kb, self.now_ms).unwrap();
        let both = self.model.contains_key(key) && self.model.contains_key(kb);
        assert_eq!(marked, both, "seed {seed} step {step}: conflict mismatch");

        if both {
            self.model.get_mut(key).unwrap().status = BeliefStatus::Contested;
            self.model.get_mut(kb).unwrap().status = BeliefStatus::Contested;
        }
    }

    fn step_invalidate(&mut self, rng: &mut Rng, seed: u64, step: usize) {
        if !self.refs.is_empty() && rng.below(2) == 0 {
            let target = self.refs[rng.below(self.refs.len())].clone();
            let removed = self.store.cache_invalidate_citing(&target).unwrap();
            let before = self.model.len();
            self.model.retain(|_, v| !v.citations.contains(&target));
            assert_eq!(removed, before - self.model.len(), "seed {seed} step {step}");
        } else {
            let key = KEYS[rng.below(KEYS.len())];
            let removed = self.store.cache_invalidate_key(key).unwrap();
            let expected = self.model.remove(key).is_some();
            assert_eq!(removed, expected, "seed {seed} step {step}");
        }
    }

    fn assert_invariants(&self, seed: u64, step: usize) {
        for entry in self.store.hot_cache(self.now_ms, 50) {
            assert!(
                entry.expires_ms.is_none_or(|exp| exp > self.now_ms),
                "seed {seed} step {step}: expired entry in hot_cache"
            );
            assert!(
                entry.status.is_active(),
                "seed {seed} step {step}: non-active belief {:?} in hot_cache",
                entry.status
            );
            let expected = self.model.get(&entry.key).expect("hot_cache key missing from model");
            assert_eq!(entry.value, expected.value);
        }
        for (k, expected) in &self.model {
            let actual = self.store.cache_peek(k).expect("model key missing in store");
            assert_eq!(actual.value, expected.value, "seed {seed} step {step} key {k}");
            assert_eq!(actual.status, expected.status, "seed {seed} step {step} key {k}");
            assert_eq!(
                actual.expires_ms, expected.expires_ms,
                "seed {seed} step {step} key {k}"
            );
        }
    }
}

#[test]
fn pbt_belief_cache_state_machine() {
    for seed in 0..60_u64 {
        let mut rng = Rng::new(seed);
        let dir = TempDir::new("pbt");
        let mut h = Harness {
            store: MemoryStore::open(dir.path()).unwrap(),
            model: BTreeMap::new(),
            refs: Vec::new(),
            now_ms: 10_000,
        };

        for step in 0..80 {
            h.now_ms += 100 + (rng.below(500) as i64);
            match rng.below(10) {
                0..=1 => h.step_append(&mut rng, step),
                2..=3 => h.step_put(&mut rng, seed, step),
                op @ 4..=7 => h.step_epistemic(&mut rng, seed, step, op),
                8 => h.step_invalidate(&mut rng, seed, step),
                _ => {
                    h.store.save_index().unwrap();
                    h.store = MemoryStore::open(dir.path()).unwrap();

                    let reopened = h.store.cache_all().len();
                    assert_eq!(reopened, h.model.len(), "seed {seed} step {step}: reopen");
                }
            }
            h.assert_invariants(seed, step);
        }

        let filter = EventFilter {
            role: Some("user".into()),
            kind: Some("message".into()),
            ..EventFilter::default()
        };
        for m in h.store.sessions_filter(&filter).unwrap() {
            assert_eq!(m.event.role, "user");
            assert_eq!(m.event.kind, "message");
        }
    }
}

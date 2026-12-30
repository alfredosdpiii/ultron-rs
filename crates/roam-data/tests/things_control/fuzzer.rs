use super::{person, put_role, put_session, put_ws, register_standard_kinds, ws};
use roam_core::id::{PrincipalId, WorkspaceId};
use roam_core::policy_engine::PolicyLayer;
use roam_core::ports::access::Role;
use roam_core::world::{Caller, Party};
use roam_data::things::ThingsWorld;
use roam_data::things::moves::{MoveError, MoveService, MoveWorkspaceArgs};
use roam_data::things::policy::{PolicyError, PushWorkspaceLockArgs, WorkspacePolicyLocks};
use roam_data::things::pulses::PulseStore;
use roam_data::things::requests::{
    QUESTION_TYPE, RaiseRequestArgs, RequestError, RequestId, RequestOutcome, RequestRule, RequestStore,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9e37_79b9_7f4a_7c15))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn pick(&mut self, len: usize) -> usize {
        (self.next_u64() as usize) % len
    }
}

struct FuzzState {
    world: ThingsWorld,
    root: WorkspaceId,
    nodes: Vec<WorkspaceId>,
    parent_of: BTreeMap<WorkspaceId, Option<WorkspaceId>>,
    owner: PrincipalId,
    users: Vec<PrincipalId>,
    requests: Vec<RequestId>,
    settled: BTreeMap<RequestId, RequestOutcome>,
    locked_policy: BTreeMap<(WorkspaceId, String), (PolicyLayer, i64)>,
    pulses_by_ws: BTreeMap<WorkspaceId, Vec<u64>>,
    watermarks: BTreeMap<(PrincipalId, WorkspaceId), u64>,
    now_ms: i64,
}

impl FuzzState {
    fn new(seed: u64) -> Self {
        let world = ThingsWorld::open_in_memory().expect("open fuzz world");
        register_standard_kinds(&world);

        let owner = person("person:fz-owner");
        let u0 = person("person:fz-u0");
        let u1 = person("person:fz-u1");
        let u2 = person("person:fz-u2");
        world.put_person(owner.clone(), "Owner", true).expect("owner");
        world.put_person(u0.clone(), "U0", false).expect("u0");
        world.put_person(u1.clone(), "U1", false).expect("u1");
        world.put_person(u2.clone(), "U2", false).expect("u2");

        let root = ws("ws-fz-root");
        let n1 = ws("ws-fz-n1");
        let n2 = ws("ws-fz-n2");
        let n3 = ws("ws-fz-n3");
        let n4 = ws("ws-fz-n4");
        let sess = ws("ws-fz-sess");
        put_ws(&world, &root, None, "Root");
        put_ws(&world, &n1, Some(&root), "N1");
        put_ws(&world, &n2, Some(&root), "N2");
        put_ws(&world, &n3, Some(&n1), "N3");
        put_ws(&world, &n4, Some(&n2), "N4");
        put_session(&world, &sess, &n3, "Sess");

        put_role(&world, n1.as_str(), Party::Person { person: u0.clone() }, Role::Editor);
        put_role(
            &world,
            n2.as_str(),
            Party::Person { person: u1.clone() },
            Role::Participant,
        );
        put_role(&world, n3.as_str(), Party::Person { person: u2.clone() }, Role::Admin);
        put_role(
            &world,
            root.as_str(),
            Party::Person { person: u0.clone() },
            Role::Participant,
        );

        let mut parent_of = BTreeMap::new();
        parent_of.insert(root.clone(), None);
        parent_of.insert(n1.clone(), Some(root.clone()));
        parent_of.insert(n2.clone(), Some(root.clone()));
        parent_of.insert(n3.clone(), Some(n1.clone()));
        parent_of.insert(n4.clone(), Some(n2.clone()));
        parent_of.insert(sess.clone(), Some(n3.clone()));

        Self {
            world,
            root: root.clone(),
            nodes: vec![root, n1, n2, n3, n4, sess],
            parent_of,
            owner,
            users: vec![u0, u1, u2],
            requests: Vec::new(),
            settled: BTreeMap::new(),
            locked_policy: BTreeMap::new(),
            pulses_by_ws: BTreeMap::new(),
            watermarks: BTreeMap::new(),
            now_ms: 10_000 + (seed as i64) * 100,
        }
    }

    fn ancestors_of(&self, start: &WorkspaceId) -> Vec<WorkspaceId> {
        let mut out = Vec::new();
        let mut cur = self.parent_of.get(start).and_then(Clone::clone);
        let mut steps = 0usize;
        while let Some(ws_id) = cur {
            assert!(steps <= self.nodes.len(), "workspace tree cycle detected");
            steps += 1;
            cur = self.parent_of.get(&ws_id).and_then(Clone::clone);
            out.push(ws_id);
        }
        out
    }

    fn is_descendant_or_self(&self, candidate: &WorkspaceId, ancestor: &WorkspaceId) -> bool {
        if candidate == ancestor {
            return true;
        }
        self.ancestors_of(candidate).contains(ancestor)
    }

    fn step_raise(&mut self, rng: &mut SplitMix64) {
        let store = RequestStore::new(&self.world);
        let target = self.nodes[1 + rng.pick(self.nodes.len() - 1)].clone();
        let rule = match rng.pick(3) {
            0 => RequestRule::First,
            1 => RequestRule::Everyone,
            _ => RequestRule::Majority {
                field: "text".to_owned(),
            },
        };
        let life = 500 + (rng.next_u64() % 2_000) as i64;
        let res = store.raise(RaiseRequestArgs {
            workspace: target,
            request_type: QUESTION_TYPE.to_owned(),
            input: json!({ "question": "Proceed?", "choices": ["Yes", "No"] }),
            why: "fuzz".to_owned(),
            by: Party::Person {
                person: self.owner.clone(),
            },
            dedup_key: None,
            to: None,
            rule: Some(rule),
            lifetime_ms: Some(life),
            origin: None,
            now_ms: self.now_ms,
        });
        if let Ok((req_id, _)) = res {
            self.requests.push(req_id);
        }
    }

    fn step_respond(&mut self, rng: &mut SplitMix64) {
        if self.requests.is_empty() {
            return;
        }
        let store = RequestStore::new(&self.world);
        let req = self.requests[rng.pick(self.requests.len())].clone();
        let actor = self.users[rng.pick(self.users.len())].clone();
        let was_settled = self.settled.get(&req).cloned();
        let res = if rng.pick(3) == 0 {
            store.decline(&req, &actor, Some("no".to_owned()), self.now_ms)
        } else {
            let choice = if rng.pick(2) == 0 { "Yes" } else { "No" };
            store.answer(&req, &actor, json!({ "text": choice }), self.now_ms)
        };
        match (was_settled, res) {
            (Some(prev), Ok(Some(_))) => {
                panic!("single-settlement violation: request {req} settled twice (prev={prev:?})")
            }
            (Some(prev), _) => {
                let cur = store.read_request(&req).expect("read").expect("exists");
                assert_eq!(cur.outcome, Some(prev), "settled outcome must stay immutable");
            }
            (None, Ok(Some(out))) => {
                self.settled.insert(req, out);
            }
            (None, Ok(None) | Err(RequestError::NotGiven | RequestError::Expired)) => {}
            (None, Err(RequestError::AlreadySettled)) => {
                let cur = store.read_request(&req).expect("read").expect("exists");
                let out = cur.outcome.expect("AlreadySettled implies stored outcome");
                self.settled.insert(req, out);
            }
            (None, Err(other)) => panic!("unexpected respond error: {other:?}"),
        }
    }

    fn step_expire(&mut self, rng: &mut SplitMix64) {
        self.now_ms += 100 + (rng.next_u64() % 700) as i64;
        let store = RequestStore::new(&self.world);
        let outcomes = store.expire_due(self.now_ms).expect("expire_due");
        for out in outcomes {
            let req_id = match &out {
                RequestOutcome::Resolved { request, .. }
                | RequestOutcome::Declined { request, .. }
                | RequestOutcome::Expired { request, .. }
                | RequestOutcome::Closed { request, .. } => request.clone(),
            };
            assert!(
                !self.settled.contains_key(&req_id),
                "deadline expiry must never re-settle {req_id}"
            );
            self.settled.insert(req_id, out);
        }
        if let Some(next) = store.next_deadline().expect("next_deadline") {
            assert!(
                next.at_ms > self.now_ms,
                "no open request may have deadline <= now_ms after expire_due"
            );
        }
    }

    fn step_policy_lock(&mut self, rng: &mut SplitMix64) {
        let locks = WorkspacePolicyLocks::new(&self.world);
        let target = self.nodes[rng.pick(self.nodes.len())].clone();
        let key = if rng.pick(2) == 0 { "k_alpha" } else { "k_beta" }.to_owned();
        let val = (rng.next_u64() % 100) as i64;
        let layer = if rng.pick(2) == 0 {
            PolicyLayer::Admin
        } else {
            PolicyLayer::Organization
        };
        let locked_anc = self
            .ancestors_of(&target)
            .into_iter()
            .rev()
            .find(|anc| self.locked_policy.contains_key(&(anc.clone(), key.clone())));

        let res = locks.push_lock(&PushWorkspaceLockArgs {
            workspace: target.clone(),
            key: key.clone(),
            layer,
            value: json!(val),
            locked: true,
            now_ms: self.now_ms,
            generation: self.now_ms as u64,
        });
        if locked_anc.is_some() {
            assert!(
                matches!(res, Err(PolicyError::ParentLockDominates { .. })),
                "locked ancestor must block descendant policy push"
            );
        } else if res.is_ok() {
            let mut to_clear = Vec::new();
            for (ws_k, key_k) in self.locked_policy.keys() {
                if key_k == &key && ws_k != &target && self.is_descendant_or_self(ws_k, &target) {
                    let child_layer = self.locked_policy[&(ws_k.clone(), key_k.clone())].0;
                    if roam_core::policy_engine::at_least(layer, child_layer) {
                        to_clear.push((ws_k.clone(), key_k.clone()));
                    }
                }
            }
            for k in to_clear {
                self.locked_policy.remove(&k);
            }
            self.locked_policy.insert((target.clone(), key.clone()), (layer, val));
        }

        let eff = locks.effective_policy(&target).expect("effective_policy");
        let mut chain = self.ancestors_of(&target);
        chain.reverse();
        chain.push(target);
        if let Some(winner_ws) = chain
            .iter()
            .find(|w| self.locked_policy.contains_key(&((*w).clone(), key.clone())))
        {
            let expected_val = self.locked_policy[&(winner_ws.clone(), key.clone())].1;
            assert_eq!(
                eff.get(&key).map(|e| (&e.decided_at, &e.value)),
                Some((winner_ws, &json!(expected_val))),
                "effective_policy must honor top-down parent lock dominance"
            );
        }
    }

    fn step_move(&mut self, rng: &mut SplitMix64) {
        let idx = 1 + rng.pick(self.nodes.len() - 1);
        let moved = self.nodes[idx].clone();
        let parent = self.parent_of[&moved].clone().expect("non-root has parent");
        let dest = self.nodes[rng.pick(self.nodes.len())].clone();
        let svc = MoveService::new(&self.world);
        let args = MoveWorkspaceArgs {
            parent,
            workspace: moved.clone(),
            to: dest.clone(),
            caller: Caller::Server,
        };
        if self.is_descendant_or_self(&dest, &moved) {
            assert!(
                matches!(
                    svc.move_workspace(&args),
                    Err(MoveError::MoveIntoSelfOrDescendant { .. })
                ),
                "moving into self or descendant must be refused"
            );
            return;
        }
        let preview = svc.preview_move_workspace(&args).expect("preview valid move");
        let lost_keys: BTreeSet<String> = preview.parties.iter().map(|p| p.party_key.clone()).collect();
        let before_present: BTreeMap<PrincipalId, bool> = self
            .users
            .iter()
            .map(|u| {
                let r = self.world.role_at(&Caller::Person { person: u.clone() }, &moved).role;
                (u.clone(), r != Role::None)
            })
            .collect();
        svc.move_workspace(&args).expect("apply valid move");
        self.parent_of.insert(moved.clone(), Some(dest));

        for u in &self.users {
            let after_present = self.world.role_at(&Caller::Person { person: u.clone() }, &moved).role != Role::None;
            let predicted_lost = lost_keys.contains(u.as_str());
            if predicted_lost {
                assert!(
                    !after_present,
                    "party reported lost by preview must have Role::None after move"
                );
            } else if before_present[u] {
                assert!(
                    after_present,
                    "party present before and not reported lost must remain present"
                );
            }
        }
        let _ = self.ancestors_of(&moved);
    }

    fn step_pulse(&mut self, rng: &mut SplitMix64) {
        let pstore = PulseStore::new(&self.world);
        let target = self.nodes[rng.pick(self.nodes.len())].clone();
        if rng.pick(2) == 0 {
            let rec = pstore
                .record_pulse(
                    &target,
                    "tick",
                    self.owner.as_str(),
                    &json!({ "t": self.now_ms }),
                    self.now_ms,
                )
                .expect("record pulse");
            let seqs = self.pulses_by_ws.entry(target).or_default();
            if let Some(&last) = seqs.last() {
                assert!(rec.seq > last, "pulse seq must strictly increase");
            }
            seqs.push(rec.seq);
        } else {
            let user = self.users[rng.pick(self.users.len())].clone();
            let seqs = self.pulses_by_ws.get(&target).cloned().unwrap_or_default();
            let mark_seq = if seqs.is_empty() {
                rng.next_u64() % 5
            } else {
                seqs[rng.pick(seqs.len())]
            };
            let prev_wm = self
                .watermarks
                .get(&(user.clone(), target.clone()))
                .copied()
                .unwrap_or(0);
            let wm = pstore
                .mark_read(&user, &target, mark_seq, self.now_ms)
                .expect("mark_read");
            let expected_wm = prev_wm.max(mark_seq);
            assert_eq!(wm.last_read_seq, expected_wm, "pulse watermark must be monotonic");
            self.watermarks.insert((user.clone(), target.clone()), expected_wm);

            let expected_unread = seqs.iter().filter(|&&s| s > expected_wm).count() as u64;
            let actual_unread = pstore.unread_count(&user, &target).expect("unread_count");
            assert_eq!(actual_unread, expected_unread, "unread count must match oracle");
        }
    }
}

pub fn run_things_control_property_fuzzer() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260;
    let mut total_ops = 0usize;

    for seed in 0..SEEDS {
        let mut rng = SplitMix64::new(seed);
        let mut st = FuzzState::new(seed);
        for _ in 0..OPS_PER_SEED {
            match rng.pick(6) {
                0 => st.step_raise(&mut rng),
                1 => st.step_respond(&mut rng),
                2 => st.step_expire(&mut rng),
                3 => st.step_policy_lock(&mut rng),
                4 => st.step_move(&mut rng),
                _ => st.step_pulse(&mut rng),
            }
            total_ops += 1;
        }
        assert_eq!(st.ancestors_of(&st.root).len(), 0, "root stays root");
    }

    assert!(
        total_ops >= 15_000,
        "fuzzer must execute at least 15,000 stateful ops (executed {total_ops})"
    );
}

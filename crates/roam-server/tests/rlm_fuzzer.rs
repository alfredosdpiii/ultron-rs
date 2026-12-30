use kernel::{EchoHandler, HostHandler, Signal};
use kernel_apis::scoped_host::{
    CapabilityGate, OutputHandleRegistry, ScopeIdentity, ScopedCapability, ScopedHostHandler,
};
use roam_core::ports::machine::MachineAccess;
use roam_server::rlm::{RlmCapabilityPolicy, RoamCapabilityGate, SessionPolicyState};
use roam_server::things_admin::ShareRole;
use serde_json::{Map, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn pick(&mut self, n: usize) -> usize {
        (self.next_u64() as usize) % n
    }
}

const SESSIONS: [&str; 3] = ["fuzz-a", "fuzz-b", "fuzz-c"];
const CALLBACKS: [(&str, ScopedCapability); 6] = [
    ("files.read", ScopedCapability::FileRead),
    ("files.write", ScopedCapability::FileWrite),
    ("command.run", ScopedCapability::Command),
    ("model.infer", ScopedCapability::Model),
    ("child.spawn", ScopedCapability::Child),
    ("tool.call", ScopedCapability::Tool),
];

fn random_policy(rng: &mut XorShift64, mut state: SessionPolicyState) -> SessionPolicyState {
    state.access.role = match rng.pick(4) {
        0 => ShareRole::None,
        1 => ShareRole::Viewer,
        2 => ShareRole::Editor,
        _ => ShareRole::Admin,
    };
    state.policy = RlmCapabilityPolicy {
        machine_access: match rng.pick(3) {
            0 => MachineAccess::None,
            1 => MachineAccess::Read,
            _ => MachineAccess::Use,
        },
        allow_model: rng.pick(2) == 1,
        allow_child: rng.pick(2) == 1,
        allow_tool: rng.pick(2) == 1,
        allow_output_handle: true,
    };
    state
}

fn check_handle_probe(
    handles: &OutputHandleRegistry,
    owned_handles: &HashMap<String, (String, u64)>,
    rng: &mut XorShift64,
    sid: &str,
    active_epoch: u64,
) {
    if owned_handles.is_empty() {
        return;
    }
    let idx = rng.pick(owned_handles.len());
    let Some((hid, (owner_sid, owner_ep))) = owned_handles.iter().nth(idx) else {
        return;
    };
    let res = handles.resolve(sid, active_epoch, hid);
    let is_owner = sid == owner_sid && active_epoch == *owner_ep;
    assert_eq!(
        res.is_ok(),
        is_owner,
        "handle ownership violation: {sid}:{active_epoch} vs {owner_sid}:{owner_ep}"
    );
}

fn run_fuzz_seed(seed: u64, ops_per_seed: usize) -> usize {
    let mut rng = XorShift64::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let gate = Arc::new(RoamCapabilityGate::new());
    let handles = Arc::new(OutputHandleRegistry::new());
    let mut cancelled_flags: HashMap<(String, u64), Arc<AtomicBool>> = HashMap::new();
    let mut owned_handles: HashMap<String, (String, u64)> = HashMap::new();
    let mut cancelled_epochs: HashSet<(String, u64)> = HashSet::new();

    for &sid in &SESSIONS {
        gate.set_session_policy(sid, SessionPolicyState::default());
        cancelled_flags.insert((sid.to_owned(), 1), Arc::new(AtomicBool::new(false)));
    }

    for step in 0..ops_per_seed {
        let sid = SESSIONS[rng.pick(SESSIONS.len())];
        let state = gate.get_session_policy(sid).unwrap();
        let active_epoch = state.active_epoch;

        match rng.pick(7) {
            0 => gate.set_session_policy(sid, random_policy(&mut rng, state)),
            1 => {
                if state.revoked {
                    gate.restore_session(sid);
                } else {
                    gate.revoke_session(sid);
                }
            }
            2 => {
                if let Some(flag) = cancelled_flags.get(&(sid.to_owned(), active_epoch)) {
                    flag.store(true, Ordering::Release);
                }
                cancelled_epochs.insert((sid.to_owned(), active_epoch));
                let new_ep = gate.bump_epoch(sid);
                cancelled_flags.insert((sid.to_owned(), new_ep), Arc::new(AtomicBool::new(false)));
            }
            3 => {
                let probe_epoch = if active_epoch > 1 && rng.pick(3) == 0 {
                    active_epoch - 1
                } else {
                    active_epoch
                };
                let cancel_flag = cancelled_flags
                    .entry((sid.to_owned(), probe_epoch))
                    .or_insert_with(|| {
                        Arc::new(AtomicBool::new(
                            cancelled_epochs.contains(&(sid.to_owned(), probe_epoch)),
                        ))
                    })
                    .clone();
                let handler = ScopedHostHandler::new(
                    ScopeIdentity::new(sid, probe_epoch),
                    Arc::clone(&gate) as Arc<dyn CapabilityGate>,
                    Arc::new(EchoHandler),
                    Arc::clone(&handles),
                    Arc::clone(&cancel_flag),
                );
                let (kind, cap) = CALLBACKS[rng.pick(CALLBACKS.len())];
                let res = handler.handle(kind, Map::new(), &Signal::new());
                let must_fail = cancel_flag.load(Ordering::Acquire)
                    || cancelled_epochs.contains(&(sid.to_owned(), probe_epoch))
                    || probe_epoch != active_epoch
                    || state.revoked
                    || state.access.work_revoked
                    || state.check_capability(cap, kind, &Map::new()).is_err();
                assert_eq!(
                    res.is_err(),
                    must_fail,
                    "seed={seed} step={step} sid={sid} ep={probe_epoch} kind={kind} res={res:?}"
                );
            }
            4 => {
                if !state.revoked && !cancelled_epochs.contains(&(sid.to_owned(), active_epoch)) {
                    let entry = handles.create(sid, active_epoch, format!("payload-{seed}-{step}"));
                    owned_handles.insert(entry.handle_id, (sid.to_owned(), active_epoch));
                }
            }
            5 => check_handle_probe(&handles, &owned_handles, &mut rng, sid, active_epoch),
            _ => {
                if let Some((c_sid, c_ep)) = cancelled_epochs.iter().next().cloned() {
                    let flag = cancelled_flags
                        .get(&(c_sid.clone(), c_ep))
                        .cloned()
                        .unwrap_or_else(|| Arc::new(AtomicBool::new(true)));
                    let handler = ScopedHostHandler::new(
                        ScopeIdentity::new(&c_sid, c_ep),
                        Arc::clone(&gate) as Arc<dyn CapabilityGate>,
                        Arc::new(EchoHandler),
                        Arc::clone(&handles),
                        flag,
                    );
                    let mut payload = Map::new();
                    payload.insert("path".into(), json!("should_never_write.txt"));
                    payload.insert("content".into(), json!("leak"));
                    let res = handler.handle("files.write", payload, &Signal::new());
                    assert!(res.is_err(), "post-cancel write succeeded for {c_sid}:{c_ep}");
                }
            }
        }
    }
    ops_per_seed
}

#[test]
fn rlm_stateful_fuzzer_64_seeds_19200_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 300;
    let total_ops: usize = (1..=SEEDS).map(|seed| run_fuzz_seed(seed, OPS_PER_SEED)).sum();
    assert!(total_ops >= 16_000);
    println!("RLM stateful fuzzer completed {total_ops} ops across {SEEDS} seeds with 0 invariant violations");
}

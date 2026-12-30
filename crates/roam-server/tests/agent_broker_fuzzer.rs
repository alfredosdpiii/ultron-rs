use roam_server::{
    AgentBrokerManager, AgentMessageKind, AgentMessageStatus, RegisterSessionRequest, ReplyMessageRequest,
    SendMessageRequest, StopAgentRequest, UpdateInboxRequest, WorkerSupervisor,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

fn fuzz_tempdir() -> TempDir {
    let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&base).expect("mkdir target tmpdir");
    TempDir::new_in(&base).expect("tempdir")
}

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn pick(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

fn assert_no_cycle_from(start: &str, adj: &BTreeMap<&str, Vec<&str>>) {
    let mut visited = BTreeSet::new();
    let mut q = VecDeque::new();
    for &n in adj.get(start).into_iter().flatten() {
        if visited.insert(n) {
            q.push_back(n);
        }
    }
    while let Some(cur) = q.pop_front() {
        assert_ne!(cur, start, "open ask cycle detected starting at {start}");
        for &n in adj.get(cur).into_iter().flatten() {
            if visited.insert(n) {
                q.push_back(n);
            }
        }
    }
}

fn check_invariants(mgr: &AgentBrokerManager, expected_answers: &BTreeMap<String, String>) {
    let msgs = mgr.list_messages(None).expect("list messages");
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut reply_counts: BTreeMap<&str, usize> = BTreeMap::new();

    for m in &msgs {
        assert_ne!(
            m.sender_session_id, m.recipient_session_id,
            "self-delivery invariant violated for {}",
            m.msg_id
        );
        if m.kind == AgentMessageKind::Ask && m.status.is_open_ask() {
            adj.entry(m.sender_session_id.as_str())
                .or_default()
                .push(m.recipient_session_id.as_str());
        }
        if m.kind == AgentMessageKind::Reply {
            *reply_counts.entry(m.correlation_id.as_str()).or_default() += 1;
        }
        if m.kind == AgentMessageKind::Ask
            && m.status == AgentMessageStatus::Answered
            && let Some(expected) = expected_answers.get(&m.correlation_id)
        {
            assert_eq!(
                m.answer_payload.as_deref(),
                Some(expected.as_str()),
                "recorded answer mutated for {}",
                m.correlation_id
            );
        }
    }
    for &start in adj.keys() {
        assert_no_cycle_from(start, &adj);
    }
    for (corr, count) in reply_counts {
        assert!(count <= 1, "multiple replies ({count}) recorded for {corr}");
    }
}

struct FuzzCtx {
    mgr: AgentBrokerManager,
    workers: Arc<WorkerSupervisor>,
    known_corrs: Vec<(String, String)>,
    expected_answers: BTreeMap<String, String>,
}

async fn run_fuzz_op(
    ctx: &mut FuzzCtx,
    data_dir: &Path,
    rng: &mut Rng,
    sessions: &[&str],
    places: &[&str],
    seed: u64,
    op_idx: usize,
) {
    let s_from = sessions[rng.pick(sessions.len())];
    let s_to = sessions[rng.pick(sessions.len())];
    match rng.pick(10) {
        0 => {
            let place = places[rng.pick(places.len())];
            let _ = ctx.mgr.register_session(RegisterSessionRequest {
                session_id: s_from.to_owned(),
                place_id: place.to_owned(),
                network_id: None,
                display_name: None,
                admin: false,
                is_child: false,
                allow_network_tools: false,
                allow_stop: false,
            });
        }
        1 => {
            let _ = ctx
                .mgr
                .set_inbox(UpdateInboxRequest {
                    session_id: s_to.to_owned(),
                    enabled: Some(rng.pick(5) != 0),
                    held: Some(rng.pick(2) == 0),
                    replies_only: Some(rng.pick(4) == 0),
                })
                .await;
        }
        2 => {
            let _ = ctx
                .mgr
                .send_message(SendMessageRequest {
                    sender_session_id: s_from.to_owned(),
                    recipient_session_id: s_to.to_owned(),
                    payload: format!("m-{seed}-{op_idx}"),
                    correlation_id: None,
                })
                .await;
        }
        3 | 4 => {
            if let Ok(msg) = ctx
                .mgr
                .ask(SendMessageRequest {
                    sender_session_id: s_from.to_owned(),
                    recipient_session_id: s_to.to_owned(),
                    payload: format!("a-{seed}-{op_idx}"),
                    correlation_id: None,
                })
                .await
            {
                ctx.known_corrs.push((msg.correlation_id, msg.recipient_session_id));
            }
        }
        5 | 6 => {
            if ctx.known_corrs.is_empty() {
                return;
            }
            let (corr, recip) = ctx.known_corrs[rng.pick(ctx.known_corrs.len())].clone();
            let ans = format!("r-{seed}-{op_idx}");
            let ok = ctx
                .mgr
                .reply(ReplyMessageRequest {
                    sender_session_id: recip,
                    correlation_id: corr.clone(),
                    payload: ans.clone(),
                })
                .await
                .is_ok();
            if ok {
                let prev = ctx.expected_answers.insert(corr.clone(), ans);
                assert!(prev.is_none(), "duplicate answer succeeded for {corr}");
            }
        }
        7 => {
            let place = places[rng.pick(places.len())];
            let _ = ctx.mgr.leave_network(s_from, &format!("place-net:{place}"));
        }
        8 => {
            let _ = ctx
                .mgr
                .stop_agent(StopAgentRequest {
                    sender_session_id: s_from.to_owned(),
                    recipient_session_id: s_to.to_owned(),
                    reason: Some("fuzz-stop".to_owned()),
                })
                .await;
        }
        _ => {
            ctx.mgr = AgentBrokerManager::open(data_dir, Arc::clone(&ctx.workers)).expect("reload");
            let _ = ctx.mgr.reconcile_redelivery().await;
            if rng.pick(3) == 0 {
                let _ = ctx.mgr.close_session(s_from);
            }
        }
    }
}

#[tokio::test]
async fn agent_broker_stateful_fuzzer_64_seeds_16000_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 256;
    let sessions = ["fz-s0", "fz-s1", "fz-s2", "fz-s3"];
    let places = ["place-a", "place-b"];
    let workers = WorkerSupervisor::with_defaults();

    for s in sessions {
        let sid = roam_core::SessionId::try_from(s).expect("sid");
        workers.ensure_worker(&sid, 1).await.expect("warm fuzzer worker");
    }

    let mut total_ops = 0usize;
    for seed in 1..=SEEDS {
        let tmp = fuzz_tempdir();
        let mgr = AgentBrokerManager::open(tmp.path(), Arc::clone(&workers)).expect("open");
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for s in sessions {
            let place = places[rng.pick(places.len())];
            mgr.register_session(RegisterSessionRequest {
                session_id: s.to_owned(),
                place_id: place.to_owned(),
                network_id: None,
                display_name: None,
                admin: false,
                is_child: false,
                allow_network_tools: false,
                allow_stop: false,
            })
            .expect("init register");
        }
        let mut ctx = FuzzCtx {
            mgr,
            workers: Arc::clone(&workers),
            known_corrs: Vec::new(),
            expected_answers: BTreeMap::new(),
        };

        for op_idx in 0..OPS_PER_SEED {
            total_ops += 1;
            run_fuzz_op(&mut ctx, tmp.path(), &mut rng, &sessions, &places, seed, op_idx).await;
            check_invariants(&ctx.mgr, &ctx.expected_answers);
        }
    }

    assert!(total_ops >= 16_000);
    println!("agent_broker_stateful_fuzzer passed: {SEEDS} seeds, {total_ops} ops, 0 invariant violations");
    workers.stop_all(Duration::from_millis(500)).await;
}

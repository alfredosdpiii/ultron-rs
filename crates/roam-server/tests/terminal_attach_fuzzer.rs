//! Deterministic stateful property fuzzer for PR-46 persistent terminals:
//! 64 seeds x 260 ops = 16,640 randomized operations across open, output burst, split UTF-8,
//! hostile escapes, ticket issue/expire/consume, resize, grant/revoke, restart, and close.

use roam_server::terminal_attach::{
    MAX_TERMINAL_COLS, MAX_TERMINAL_ROWS, MIN_TERMINAL_COLS, MIN_TERMINAL_ROWS, TerminalError, TerminalManager,
    TerminalState,
};
use std::collections::{BTreeMap, BTreeSet};

fn short_tmp_base() -> std::path::PathBuf {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = std::path::PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return path;
            }
        }
    }
    std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn range(&mut self, bound: usize) -> usize {
        usize::try_from(self.next_u64() % (bound as u64)).unwrap_or(0)
    }
}

#[test]
fn terminal_attach_stateful_fuzzer_64_seeds_16640_ops() {
    let principals = ["owner", "alice", "bob", "charlie"];
    let mut total_ops = 0usize;

    for seed in 0..64u64 {
        let mut rng = SplitMix64(0x46_0000_0000u64 ^ (seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)));
        let tmp = tempfile::tempdir_in(short_tmp_base()).expect("fuzz tempdir");
        let mut mgr = TerminalManager::open(tmp.path().to_path_buf(), None);
        let mut now_ms = 10_000u64;

        let mut term_ids: Vec<String> = Vec::new();
        let mut last_seen_seq: BTreeMap<String, u64> = BTreeMap::new();
        let mut known_grants: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut closed_terms: BTreeSet<String> = BTreeSet::new();
        let mut tickets: Vec<(String, String, u64, bool)> = Vec::new();
        let mut viewers: Vec<(String, String)> = Vec::new();

        for _step in 0..260 {
            total_ops += 1;
            now_ms += 10 + (rng.next_u64() % 200);
            let op = rng.range(10);

            if op == 0 || term_ids.is_empty() {
                let id = format!("t-{seed}-{}", term_ids.len());
                let cols = u16::try_from(rng.range(600)).unwrap_or(80);
                let rows = u16::try_from(rng.range(250)).unwrap_or(24);
                let h = mgr
                    .open_synthetic(Some(id.clone()), "local", "owner", (cols, rows), 2048, now_ms)
                    .expect("open synthetic");
                assert!((MIN_TERMINAL_COLS..=MAX_TERMINAL_COLS).contains(&h.cols));
                assert!((MIN_TERMINAL_ROWS..=MAX_TERMINAL_ROWS).contains(&h.rows));
                term_ids.push(id.clone());
                last_seen_seq.insert(id.clone(), 0);
                known_grants.insert(id, BTreeSet::from(["owner".to_owned()]));
                continue;
            }

            let tid = term_ids[rng.range(term_ids.len())].clone();
            let principal = principals[rng.range(principals.len())];
            let is_closed = closed_terms.contains(&tid);

            match op {
                1 | 2 => {
                    // Push output including split UTF-8 and hostile OSC 52.
                    let payload: &[u8] = match rng.range(4) {
                        0 => b"tick-line\n",
                        1 => "🦀".as_bytes(),
                        2 => b"\x1b]52;c;ZXhmaWw=\x07visible\n",
                        _ => b"\x1b[32mcolor\x1b[0m\x1b[8;99;99t\n",
                    };
                    let seq = mgr.push_raw_output(&tid, payload, now_ms).expect("push output");
                    let prev = *last_seen_seq.get(&tid).unwrap_or(&0);
                    assert!(seq >= prev, "InvScrollbackMonotonic violated: {seq} < {prev}");
                    last_seen_seq.insert(tid.clone(), seq);
                    let replay = mgr.read_scrollback(&tid, 0, 0).expect("read");
                    for c in &replay.chunks {
                        assert!(!c.data.contains("ZXhmaWw="), "OSC 52 leaked into scrollback");
                    }
                }
                3 => {
                    let ttl = 50 + (rng.next_u64() % 500);
                    let res = mgr.issue_ticket(&tid, principal, true, now_ms, Some(ttl));
                    if is_closed {
                        assert!(matches!(res, Err(TerminalError::Closed(_))));
                    } else {
                        let t = res.expect("issue ticket");
                        let has_grant = known_grants.get(&tid).is_some_and(|g| g.contains(principal));
                        assert_eq!(t.writable, has_grant, "ticket writability must match grant");
                        tickets.push((t.ticket_id, tid, t.expires_at_ms, false));
                    }
                }
                4 => {
                    if !tickets.is_empty() {
                        let idx = rng.range(tickets.len());
                        let (tkt_id, t_tid, exp, already_used) = tickets[idx].clone();
                        let res = mgr.consume_ticket(&tkt_id, &t_tid, now_ms);
                        if already_used || now_ms > exp {
                            assert!(
                                matches!(res, Err(TerminalError::InvalidTicket(_))),
                                "InvTicketValidToAttach violated"
                            );
                        } else if let Ok(t) = res {
                            tickets[idx].3 = true;
                            if !closed_terms.contains(&t_tid) {
                                let (att, _) = mgr
                                    .attach_viewer(&t_tid, &t.principal, t.writable, (80, 24), 0, now_ms)
                                    .expect("attach");
                                viewers.push((t_tid, att.viewer_id));
                            }
                        }
                    }
                }
                5 => {
                    let res = mgr.write_input(&tid, principal, "echo hi\n", now_ms);
                    let has_grant = known_grants.get(&tid).is_some_and(|g| g.contains(principal));
                    if is_closed {
                        assert!(matches!(res, Err(TerminalError::Closed(_))));
                    } else if !has_grant {
                        assert!(
                            matches!(res, Err(TerminalError::Forbidden(_))),
                            "InvWriteRequiresGrant violated for {principal}"
                        );
                    } else {
                        assert!(res.is_ok());
                    }
                }
                6 => {
                    if rng.range(2) == 0 {
                        mgr.grant_write(&tid, "owner", principal, now_ms).expect("grant");
                        if let Some(g) = known_grants.get_mut(&tid) {
                            g.insert(principal.to_owned());
                        }
                    } else if principal != "owner" {
                        mgr.revoke_viewer(&tid, "owner", principal, now_ms).expect("revoke");
                        if let Some(g) = known_grants.get_mut(&tid) {
                            g.remove(principal);
                        }
                    }
                }
                7 => {
                    // Resize with arbitrary bounds.
                    let cols = u16::try_from(rng.range(700)).unwrap_or(80);
                    let rows = u16::try_from(rng.range(300)).unwrap_or(24);
                    let res = mgr.resize(&tid, None, principal, cols, rows, now_ms);
                    if is_closed {
                        assert!(matches!(res, Err(TerminalError::Closed(_))));
                    } else {
                        let (c, r) = res.expect("resize");
                        assert!((MIN_TERMINAL_COLS..=MAX_TERMINAL_COLS).contains(&c));
                        assert!((MIN_TERMINAL_ROWS..=MAX_TERMINAL_ROWS).contains(&r));
                    }
                }
                8 => {
                    // Simulate server restart: reopen TerminalManager against same state_dir.
                    mgr = TerminalManager::open(tmp.path().to_path_buf(), None);
                    let h = mgr.get(&tid).expect("terminal survives restart");
                    let prev = *last_seen_seq.get(&tid).unwrap_or(&0);
                    assert!(h.seq >= prev, "sequence must not regress across restart");
                }
                _ => {
                    if rng.range(3) == 0 && !is_closed {
                        let h = mgr.close(&tid, "owner", now_ms).expect("close");
                        assert_eq!(h.state, TerminalState::Closed);
                        assert!(!mgr.is_pty_alive(&tid), "InvCloseTerminatesPty violated");
                        closed_terms.insert(tid);
                    } else if let Some((v_tid, vid)) = viewers.pop() {
                        mgr.detach_viewer(&v_tid, &vid, now_ms);
                    }
                }
            }
        }
    }

    assert!(
        total_ops >= 16_000,
        "fuzzer must execute >= 16,000 ops (ran {total_ops})"
    );
}

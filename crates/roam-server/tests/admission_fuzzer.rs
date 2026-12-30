use roam_core::ports::security::{HttpAdmissionDecision, HttpAdmissionRequest};
use roam_server::origin::{HostPolicy, SignInLinks};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const PUBLIC_POOL: [&str; 5] = [
    "alpha.roam.test",
    "beta.roam.test:8443",
    "gamma.roam.test",
    "delta.roam.test:9443",
    "unlisted.roam.test",
];
const LOCAL_HOSTS: [&str; 4] = ["localhost", "127.0.0.1", "[::1]", "LOCALHOST."];
const PORTS: [u16; 3] = [80, 4000, 8443];

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { 0x9e37_79b9_7f4a_7c15 } else { seed })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn pick(&mut self, bound: usize) -> usize {
        usize::try_from(self.next_u64() % u64::try_from(bound.max(1)).unwrap_or(1)).unwrap_or(0)
    }

    fn coin(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }
}

struct FuzzState {
    policy: HostPolicy,
    links: SignInLinks,
    closed_links: Arc<AtomicUsize>,
    model_public: BTreeSet<String>,
    model_temp: Vec<(String, Option<u64>)>,
    model_revoked: BTreeSet<String>,
    model_open_hosts: BTreeSet<String>,
    now_ms: u64,
    admitted: usize,
    rejected: usize,
}

impl FuzzState {
    fn new() -> Self {
        Self {
            policy: HostPolicy::new(),
            links: SignInLinks::new(),
            closed_links: Arc::new(AtomicUsize::new(0)),
            model_public: BTreeSet::new(),
            model_temp: Vec::new(),
            model_revoked: BTreeSet::new(),
            model_open_hosts: BTreeSet::new(),
            now_ms: 1_000,
            admitted: 0,
            rejected: 0,
        }
    }

    fn step_mutation(&mut self, op: usize, rng: &mut XorShift64) {
        match op {
            0..=11 => {
                let host = PUBLIC_POOL[rng.pick(4)];
                self.policy.add_public_host(host).expect("valid public host");
                self.model_public.insert(host.to_owned());
                self.model_revoked.remove(host);
            }
            12..=19 => {
                let host = PUBLIC_POOL[rng.pick(4)];
                self.policy.remove_public_host(host);
                self.model_public.remove(host);
            }
            20..=31 => {
                let host = PUBLIC_POOL[rng.pick(4)];
                let exp = rng.coin().then(|| self.now_ms + 50 + (rng.next_u64() % 200));
                self.policy.add_temp_host(host, exp).expect("valid temp host");
                if let Some(entry) = self.model_temp.iter_mut().find(|(h, _)| h == host) {
                    entry.1 = exp;
                } else {
                    self.model_temp.push((host.to_owned(), exp));
                }
                self.model_revoked.remove(host);
            }
            32..=39 => {
                self.now_ms += 40 + (rng.next_u64() % 180);
                self.policy.expire_temp_hosts(self.now_ms);
                let now = self.now_ms;
                self.model_temp.retain(|(_, exp)| exp.is_none_or(|e| now < e));
            }
            40..=47 => {
                let host = PUBLIC_POOL[rng.pick(4)];
                self.policy.revoke_host(host, Some(&self.links));
                self.model_public.remove(host);
                self.model_temp.retain(|(h, _)| h != host);
                self.model_revoked.insert(host.to_owned());
                self.model_open_hosts.remove(host);
            }
            _ => {
                self.policy.clear_temp_hosts();
                let _ = self.links.close_all();
                self.model_temp.clear();
                self.model_open_hosts.clear();
            }
        }
    }

    fn step_request(&mut self, rng: &mut XorShift64) {
        let is_ws = rng.coin();
        let local_is_loopback = rng.coin();
        let verified_relay = rng.coin();
        let local_port = PORTS[rng.pick(PORTS.len())];
        let has_xff = rng.coin();
        let has_forged_xfh = rng.pick(8) == 0;
        let dup_host = rng.pick(12) == 0;
        let want_dup_origin = rng.pick(12) == 0;
        let target_is_local = rng.pick(3) == 0;

        let (host_header, expected_canonical, explicit_port_ok) = pick_host_header(target_is_local, local_port, rng);
        let origin_mode = rng.pick(4);
        let origin_header = pick_origin_header(origin_mode, target_is_local, &expected_canonical, local_port, rng);

        let mut host_headers = vec![host_header.clone()];
        if dup_host {
            host_headers.push(host_header);
        }
        let mut origin_headers = Vec::new();
        if let Some(o) = &origin_header {
            origin_headers.push(o.clone());
            if want_dup_origin {
                origin_headers.push(o.clone());
            }
        }
        let dup_origin = origin_headers.len() > 1;

        let req = HttpAdmissionRequest {
            host_headers,
            origin_header: origin_header.clone(),
            forwarded_for: has_xff.then(|| "198.51.100.42".to_owned()),
            local_is_loopback,
            verified_relay,
            is_chord_websocket: is_ws,
            local_port,
        };
        let fwd_host = has_forged_xfh.then_some("localhost");
        let decision = self
            .policy
            .admit_extended(&req, &origin_headers, fwd_host, None, false, self.now_ms);

        let now = self.now_ms;
        let model_is_listed = self.model_public.contains(&expected_canonical)
            || self
                .model_temp
                .iter()
                .any(|(h, exp)| h == &expected_canonical && exp.is_none_or(|e| now < e));
        let model_is_revoked = self.model_revoked.contains(&expected_canonical);

        match decision {
            HttpAdmissionDecision::Admit(admitted) => {
                self.admitted += 1;
                assert!(!dup_host, "duplicate Host must not be admitted");
                assert!(!dup_origin, "duplicate Origin must not be admitted");
                assert!(!has_forged_xfh, "forged X-Forwarded-Host must not be admitted");
                if target_is_local {
                    assert!(
                        local_is_loopback && !has_xff && explicit_port_ok,
                        "InvNoRemoteLocalPromotion violated: local={local_is_loopback} xff={has_xff} port_ok={explicit_port_ok}"
                    );
                    assert!(admitted.origin.starts_with("http://"));
                } else {
                    assert!(
                        !model_is_revoked,
                        "InvRevokedHostBlocked violated for {expected_canonical}"
                    );
                    assert!(model_is_listed, "InvUnlistedDenied violated for {expected_canonical}");
                    assert_eq!(admitted.host, expected_canonical);
                    assert_eq!(admitted.origin, format!("https://{expected_canonical}"));
                }
                if is_ws {
                    assert_eq!(origin_mode, 1, "InvOriginMatchesHost violated: {origin_header:?}");
                    if !target_is_local {
                        let cc = Arc::clone(&self.closed_links);
                        let _ = self.links.record(
                            format!("host:{expected_canonical}"),
                            Arc::new(move || {
                                cc.fetch_add(1, Ordering::Relaxed);
                            }),
                        );
                        self.model_open_hosts.insert(expected_canonical);
                    }
                }
            }
            HttpAdmissionDecision::Reject { status, .. } => {
                self.rejected += 1;
                if dup_host {
                    assert_eq!(status, 400);
                } else {
                    assert!(status == 400 || status == 403);
                }
            }
        }

        for revoked in &self.model_revoked {
            assert!(
                !self.model_open_hosts.contains(revoked),
                "InvRevokedHostBlocked violated: open WS link remains for {revoked}"
            );
        }
    }
}

fn pick_host_header(target_is_local: bool, local_port: u16, rng: &mut XorShift64) -> (String, String, bool) {
    if target_is_local {
        let base = LOCAL_HOSTS[rng.pick(LOCAL_HOSTS.len())];
        match rng.pick(3) {
            0 => (format!("{base}:{local_port}"), base.to_ascii_lowercase(), true),
            1 => (base.to_owned(), base.to_ascii_lowercase(), local_port == 80),
            _ => {
                let wrong = if local_port == 4000 { 9999 } else { 4000 };
                (format!("{base}:{wrong}"), base.to_ascii_lowercase(), false)
            }
        }
    } else {
        let candidate = PUBLIC_POOL[rng.pick(PUBLIC_POOL.len())];
        let hdr = if !candidate.contains(':') && rng.coin() {
            format!("{candidate}:443")
        } else {
            candidate.to_owned()
        };
        (hdr, candidate.to_owned(), true)
    }
}

fn pick_origin_header(
    mode: usize,
    target_is_local: bool,
    expected_canonical: &str,
    local_port: u16,
    rng: &mut XorShift64,
) -> Option<String> {
    match mode {
        0 => None,
        1 if target_is_local => {
            let bare = expected_canonical.trim_end_matches('.');
            if local_port == 80 && rng.coin() {
                Some(format!("http://{bare}"))
            } else {
                Some(format!("http://{bare}:{local_port}"))
            }
        }
        1 => Some(format!("https://{expected_canonical}")),
        2 => Some("https://evil-attacker.test".to_owned()),
        _ if target_is_local => {
            let bare = expected_canonical.trim_end_matches('.');
            Some(format!("https://{bare}:{local_port}"))
        }
        _ => Some(format!("http://{expected_canonical}")),
    }
}

#[test]
fn stateful_admission_property_fuzzer_16640_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260;

    let mut total_ops = 0usize;
    let mut total_admitted = 0usize;
    let mut total_rejected = 0usize;

    for seed in 1..=SEEDS {
        let mut rng = XorShift64::new(seed.wrapping_mul(0x517c_c1b7_2722_0a95));
        let mut state = FuzzState::new();
        for _ in 0..OPS_PER_SEED {
            total_ops += 1;
            let op = rng.pick(100);
            if op <= 52 {
                state.step_mutation(op, &mut rng);
            } else {
                state.step_request(&mut rng);
            }
        }
        total_admitted += state.admitted;
        total_rejected += state.rejected;
    }

    assert_eq!(total_ops, 16_640);
    assert!(total_admitted > 500, "fuzzer must exercise admitted paths");
    assert!(total_rejected > 1_000, "fuzzer must exercise rejected paths");
}

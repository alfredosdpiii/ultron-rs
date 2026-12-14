//! Seeded property tests for daemon socket path sizing (104-byte Unix sun_path limit,
//! /tmp avoidance) and dream schedule DST / local-time invariants.

use std::path::PathBuf;

use daemon::{dream, instance};
use jsrt::localtime::Zone;
use serde_json::json;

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

const MAX_UNIX_SUN_PATH: usize = 103;

fn gen_segment(rng: &mut Rng, len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789-_";
    (0..len).map(|_| ALPHABET[rng.below(ALPHABET.len())] as char).collect()
}

#[test]
fn pbt_socket_paths_fit_sun_path_and_avoid_tmp() {
    for seed in 0..300_u64 {
        let mut rng = Rng::new(seed);
        let depth = 1 + rng.below(6);
        let mut server_dir = PathBuf::from("/home/u");
        for _ in 0..depth {
            let seg_len = 2 + rng.below(24);
            server_dir.push(gen_segment(&mut rng, seg_len));
        }

        let agent_len = 1 + rng.below(16);
        let agent_dir = PathBuf::from(format!("/home/u/.{}", gen_segment(&mut rng, agent_len)));
        let socks = instance::sockets_under(&server_dir, &agent_dir);

        assert!(
            !socks.dir.starts_with("/tmp"),
            "seed {seed}: sockets_under placed socket under /tmp: {:?}",
            socks.dir
        );

        let server_id = format!("srv-{}", gen_segment(&mut rng, 8));
        let nonce = gen_segment(&mut rng, 8);
        for sock_path in [
            socks.endpoint(&server_id),
            socks.control(&server_id),
            socks.generation(&server_id, &nonce),
        ] {
            assert!(
                sock_path.as_os_str().len() <= MAX_UNIX_SUN_PATH,
                "seed {seed}: socket path ({} bytes) exceeded {MAX_UNIX_SUN_PATH}: {sock_path:?}",
                sock_path.as_os_str().len()
            );
            assert!(
                !sock_path.starts_with("/tmp"),
                "seed {seed}: socket path under /tmp: {sock_path:?}"
            );
        }

        // Determinism: calling sockets_under twice yields identical Sockets.
        assert_eq!(socks, instance::sockets_under(&server_dir, &agent_dir));
    }
}

#[test]
fn pbt_prompt_schedules_and_dst() {
    let zones = [
        Zone::utc(),
        Zone::from_posix("EST5EDT,M3.2.0/2,M11.1.0/2").expect("EST5EDT"),
        Zone::from_posix("CET-1CEST,M3.5.0/2,M10.5.0/3").expect("CET"),
        Zone::from_env(None),
    ];

    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);

        // dream_at parses valid HH:MM and safely falls back on invalid values without panicking.
        let hour = rng.below(30);
        let minute = rng.below(80);
        let raw = match rng.below(4) {
            0 => format!("{hour:02}:{minute:02}"),
            1 => format!(" {hour}:{minute} "),
            2 => format!("bad-{seed}"),
            _ => String::new(),
        };
        let (ph, pm) = dream::dream_at(&json!({"learn": {"dreamAt": raw}}));
        assert!(
            ph < 24 && pm < 60,
            "seed {seed}: dream_at returned out-of-range ({ph}, {pm})"
        );
        if hour < 24 && minute < 60 && (raw.contains(':')) {
            assert_eq!(
                (ph, pm),
                (hour as u32, minute as u32),
                "seed {seed}: valid dreamAt misparsed"
            );
        }

        // next_slot is strictly in the future and lands within 26 hours (accounting for DST transitions).
        // Span timestamps across an entire year (2026) including March/November DST transition windows.
        let base_2026_ms: i64 = 1_767_225_600_000;
        let offset_ms = (rng.next() % (365 * 86_400_000)) as i64;
        let now = base_2026_ms + offset_ms;
        let target = ((rng.below(24)) as u32, (rng.below(60)) as u32);
        let zone = &zones[rng.below(zones.len())];
        let next = dream::next_slot(now, target, zone);
        assert!(
            next > now,
            "seed {seed}: next_slot ({next}) not strictly after now ({now}) for target {target:?}"
        );
        assert!(
            next - now <= 26 * 3_600_000,
            "seed {seed}: next_slot jumped more than 26h ({} ms) for target {target:?}",
            next - now
        );

        // Advancing from next must produce another strictly later slot (no DST stall / infinite loop).
        let next2 = dream::next_slot(next, target, zone);
        assert!(
            next2 > next,
            "seed {seed}: consecutive next_slot stalled ({next2} <= {next})"
        );
    }
}

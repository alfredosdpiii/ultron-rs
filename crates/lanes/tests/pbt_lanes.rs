//! Seeded property tests for lane naming round-trip and disjointness invariants.

use lanes::lane_names::{LaneOwner, child_lane, frame_lane, parse_lane};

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

#[test]
fn pbt_lane_names_and_invariants() {
    const PARTS: &[&str] = &["a", "0", "-", "_", ".", "worker", "frame", "child", "日本語", ""];
    for seed in 0..300_u64 {
        let mut rng = Rng::new(seed);
        let mut id = String::new();
        for _ in 0..(1 + rng.below(8)) {
            id.push_str(PARTS[rng.below(PARTS.len())]);
        }

        let cl = child_lane(&id);
        let fl = frame_lane(&id);
        assert_ne!(cl, fl, "seed {seed}: child and frame lanes collided for {id:?}");
        assert_eq!(parse_lane(&cl), Some(LaneOwner::Child(id.as_str())));
        assert_eq!(parse_lane(&fl), Some(LaneOwner::Frame(id.as_str())));

        let other = format!("user.{id}");
        assert_eq!(
            parse_lane(&other),
            None,
            "seed {seed}: non-delegated lane wrongly parsed"
        );
    }
}

//! Seeded property tests for lane naming round-trip and disjointness invariants.

use lanes::lane_names::{LaneOwner, child_lane, frame_lane, parse_lane};

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

#[test]
fn pbt_lane_names_and_invariants() {
    const PARTS: &[&str] = &[
        "a", "0", "-", "_", ".", "worker", "frame", "child", "日本語", "",
    ];
    for seed in 0..300_u64 {
        let mut rng = SplitMix64::new(seed);
        let mut task_id = String::new();
        for _ in 0..(1 + rng.below(8)) {
            task_id.push_str(PARTS[rng.below(PARTS.len())]);
        }

        let child = child_lane(&task_id);
        let frame = frame_lane(&task_id);
        assert_ne!(
            child, frame,
            "seed {seed}: child and frame lanes collided for {task_id:?}"
        );
        assert_eq!(parse_lane(&child), Some(LaneOwner::Child(task_id.as_str())));
        assert_eq!(parse_lane(&frame), Some(LaneOwner::Frame(task_id.as_str())));

        let other = format!("user.{task_id}");
        assert_eq!(
            parse_lane(&other),
            None,
            "seed {seed}: non-delegated lane wrongly parsed"
        );
    }
}

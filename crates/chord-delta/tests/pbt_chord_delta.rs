//! Seeded property tests for chord-delta diff/apply round-trips, wire codec, and prototype-pollution guards.

use chord_delta::{Decoder, Encoder, Op, RESERVED_SEGMENTS, apply, apply_immutable, diff_revisions, validate_wire_op};
use serde_json::{Map, Value, json};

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

fn gen_json(rng: &mut Rng, depth: usize) -> Value {
    if depth == 0 {
        return match rng.below(5) {
            0 => Value::Null,
            1 => Value::Bool(rng.below(2) == 0),
            2 => json!((rng.below(50) as i64) - 25),
            3 => json!(format!("val-{} 日本語 🔥", rng.below(8))),
            _ => json!(""),
        };
    }
    match rng.below(5) {
        0 => Value::Array((0..rng.below(6)).map(|_| gen_json(rng, depth - 1)).collect()),
        1..=2 => {
            let mut map = Map::new();
            for _ in 0..rng.below(6) {
                map.insert(format!("f{}", rng.below(6)), gen_json(rng, depth - 1));
            }
            Value::Object(map)
        }
        _ => gen_json(rng, 0),
    }
}

#[test]
fn pbt_diff_apply_roundtrip_and_wire_safety() {
    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);
        let base = gen_json(&mut rng, 3);
        let target = gen_json(&mut rng, 3);

        let ops = diff_revisions(&base, &target);
        let applied = apply(base.clone(), ops.clone()).unwrap();
        assert_eq!(
            applied, target,
            "seed {seed}: apply(base, diff(base, target)) != target"
        );

        let imm = apply_immutable(&base, &ops).unwrap();
        assert_eq!(imm, target, "seed {seed}: apply_immutable diverged from apply");

        let mut enc = Encoder::default();
        let mut dec = Decoder::default();
        let wire = enc.encode(&ops);
        for w in &wire {
            validate_wire_op(w).unwrap();
        }
        let decoded = dec.decode(&wire).unwrap();
        assert_eq!(
            apply(base, decoded).unwrap(),
            target,
            "seed {seed}: wire codec round-trip failed"
        );

        for reserved in RESERVED_SEGMENTS {
            let bad = json!({"op": "set", "path": [reserved], "value": 1});
            assert!(
                validate_wire_op(&bad).is_err(),
                "seed {seed}: reserved segment {reserved} accepted"
            );
            assert!(Op::from_json(&bad).is_err());
        }
    }
}

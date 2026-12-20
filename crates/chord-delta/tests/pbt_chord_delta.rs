//! Seeded property tests for chord-delta diff/apply round-trips, wire codec, and path guards.

use chord_delta::{
    Decoder, Encoder, Op, RESERVED_SEGMENTS, apply, apply_immutable, diff_revisions,
    validate_wire_op,
};
use ultron_json::{JsonMap, JsonValue};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

fn random_json(rng: &mut Rng, depth: usize) -> JsonValue {
    if depth == 0 {
        return match rng.below(5) {
            0 => JsonValue::Null,
            1 => JsonValue::Bool(rng.below(2) == 0),
            2 => JsonValue::from((rng.below(50) as i64) - 25),
            3 => JsonValue::from(format!("val-{} 日本語 🔥", rng.below(8))),
            _ => JsonValue::from(""),
        };
    }

    match rng.below(5) {
        0 => JsonValue::Array((0..rng.below(6)).map(|_| random_json(rng, depth - 1)).collect()),
        1..=2 => {
            let mut map = JsonMap::new();
            for _ in 0..rng.below(6) {
                map.insert(format!("f{}", rng.below(6)), random_json(rng, depth - 1));
            }
            JsonValue::Object(map)
        }
        _ => random_json(rng, 0),
    }
}

#[test]
fn pbt_diff_wire_roundtrip() {
    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);
        let base = random_json(&mut rng, 3);
        let target = random_json(&mut rng, 3);

        let ops = diff_revisions(&base, &target);
        assert_eq!(apply(base.clone(), ops.clone()).unwrap(), target);
        assert_eq!(apply_immutable(&base, &ops).unwrap(), target);

        let mut encoder = Encoder::default();
        let mut decoder = Decoder::default();
        let wire = encoder.encode(&ops);
        for entry in &wire {
            validate_wire_op(entry).unwrap();
        }
        let decoded = decoder.decode(&wire).unwrap();
        assert_eq!(apply(base, decoded).unwrap(), target);

        for reserved in RESERVED_SEGMENTS {
            let mut bad_map = JsonMap::new();
            bad_map.insert("op".to_string(), JsonValue::from("set"));
            bad_map.insert("path".to_string(), JsonValue::Array(vec![JsonValue::from(reserved)]));
            bad_map.insert("value".to_string(), JsonValue::from(1));
            let bad = JsonValue::Object(bad_map);
            assert!(validate_wire_op(&bad).is_err());
            assert!(Op::from_json(&bad).is_err());
        }
    }
}

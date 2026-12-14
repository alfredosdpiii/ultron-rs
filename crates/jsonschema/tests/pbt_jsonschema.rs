//! Seeded property tests for jsonschema axioms, boolean/type/bounds/required invariants, and json_equal equivalence.

use jsonschema::{check, errors, grapheme_count, json_equal, validate_json_schema};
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

fn gen_value(rng: &mut Rng, depth: usize) -> Value {
    if depth == 0 {
        return match rng.below(5) {
            0 => Value::Null,
            1 => Value::Bool(rng.below(2) == 0),
            2 => json!((rng.below(40) as i64) - 20),
            3 => json!(format!("s{}", rng.below(6))),
            _ => json!(["a", "b"][rng.below(2)]),
        };
    }
    match rng.below(6) {
        0 => Value::Null,
        1 => Value::Bool(rng.below(2) == 0),
        2 => json!((rng.below(100) as i64) - 50),
        3 => json!(format!("str-{} café 🔥", rng.below(8))),
        4 => Value::Array((0..rng.below(4)).map(|_| gen_value(rng, depth - 1)).collect()),
        _ => {
            let mut map = Map::new();
            for _ in 0..rng.below(4) {
                map.insert(format!("k{}", rng.below(5)), gen_value(rng, depth - 1));
            }
            Value::Object(map)
        }
    }
}

fn gen_schema(rng: &mut Rng) -> Value {
    match rng.below(6) {
        0 => json!({"type": "integer", "minimum": -10, "maximum": 10}),
        1 => json!({"type": "string", "minLength": 1, "maxLength": 12}),
        2 => json!({"type": "object", "required": ["k0"], "additionalProperties": rng.below(2) == 0}),
        3 => json!({"type": "array", "minItems": 1, "maxItems": 3, "uniqueItems": rng.below(2) == 0}),
        4 => json!({"enum": ["s0", "s1", 0, true, null]}),
        _ => json!({"anyOf": [{"type": "boolean"}, {"type": "null"}]}),
    }
}

#[test]
fn pbt_jsonschema_axioms_and_fuzz() {
    for seed in 0..300_u64 {
        let mut rng = Rng::new(seed);
        let val = gen_value(&mut rng, 2);
        let val2 = gen_value(&mut rng, 2);

        assert!(check(&json!(true), &val), "seed {seed}: true schema rejected value");
        assert!(check(&json!({}), &val), "seed {seed}: empty schema rejected value");
        assert!(!check(&json!(false), &val), "seed {seed}: false schema accepted value");

        assert!(json_equal(&val, &val), "seed {seed}: json_equal not reflexive");
        assert_eq!(
            json_equal(&val, &val2),
            json_equal(&val2, &val),
            "seed {seed}: json_equal not symmetric"
        );

        let schema = gen_schema(&mut rng);
        let _ = validate_json_schema(&schema, "$");
        let ok = check(&schema, &val);
        let errs = errors(&schema, &val);
        assert_eq!(
            ok,
            errs.is_empty(),
            "seed {seed}: check() disagreed with errors().is_empty()"
        );

        if let Some(s) = val.as_str() {
            assert!(grapheme_count(s) <= s.chars().count());
        }
    }
}

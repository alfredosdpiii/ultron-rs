//! Seeded property tests for jsonschema axioms, boolean/type/bounds/required invariants, and
//! `json_equal` equivalence.

use jsonschema::{check, errors, grapheme_count, json_equal, validate_json_schema};
use ultron_json::{JsonMap, JsonValue as Value, json_object, parse};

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
            2 => Value::from((rng.below(40) as i64) - 20),
            3 => Value::from(format!("s{}", rng.below(6))),
            _ => Value::from(["a", "b"][rng.below(2)]),
        };
    }

    match rng.below(6) {
        0 => Value::Null,
        1 => Value::Bool(rng.below(2) == 0),
        2 => Value::from((rng.below(100) as i64) - 50),
        3 => Value::from(format!("str-{} café 🔥", rng.below(8))),
        4 => Value::Array((0..rng.below(4)).map(|_| gen_value(rng, depth - 1)).collect()),
        _ => {
            let mut map = JsonMap::new();
            for _ in 0..rng.below(4) {
                map.insert(format!("k{}", rng.below(5)), gen_value(rng, depth - 1));
            }
            Value::Object(map)
        }
    }
}

fn gen_schema(rng: &mut Rng) -> Value {
    match rng.below(6) {
        0 => json_object!("type" => "integer", "minimum" => -10, "maximum" => 10),
        1 => json_object!("type" => "string", "minLength" => 1, "maxLength" => 12),
        2 => json_object!(
            "type" => "object",
            "required" => Value::Array(vec![Value::from("k0")]),
            "additionalProperties" => rng.below(2) == 0
        ),
        3 => json_object!(
            "type" => "array",
            "minItems" => 1,
            "maxItems" => 3,
            "uniqueItems" => rng.below(2) == 0
        ),
        4 => parse(r#"{"enum": ["s0", "s1", 0, true, null]}"#).unwrap(),
        _ => parse(r#"{"anyOf": [{"type": "boolean"}, {"type": "null"}]}"#).unwrap(),
    }
}

#[test]
fn pbt_jsonschema_axioms_and_fuzz() {
    for seed in 0..300_u64 {
        let mut rng = Rng::new(seed);
        let val = gen_value(&mut rng, 2);
        let val2 = gen_value(&mut rng, 2);

        assert!(check(&Value::Bool(true), &val), "seed {seed}: true schema rejected");
        assert!(check(&json_object!(), &val), "seed {seed}: empty schema rejected");
        assert!(!check(&Value::Bool(false), &val), "seed {seed}: false schema accepted");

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
        assert_eq!(ok, errs.is_empty(), "seed {seed}: check() vs errors()");

        if let Some(text) = val.as_str() {
            assert!(grapheme_count(text) <= text.chars().count());
        }
    }
}

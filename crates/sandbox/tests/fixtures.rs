//! Differential tests against recorded reference output in `fixtures/autoreview-argv.json`.

use sandbox::launcher::{Mechanism, detect};
use std::cell::RefCell;
use std::path::Path;
use ultron_json::{JsonValue, parse};

fn load(name: &str) -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name);
    let raw = std::fs::read_to_string(path).unwrap();
    parse(&raw).unwrap()
}

fn strings(value: &JsonValue) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn detect_matches_autoreview_fixture() {
    let fixture = load("autoreview-argv.json");
    let cases = fixture.get("detect").and_then(JsonValue::as_array).unwrap();
    for case in cases {
        let present = strings(case.get("present").unwrap());
        let working = strings(case.get("working").unwrap());
        let probed = RefCell::new(Vec::new());
        let image = case.get("image").and_then(JsonValue::as_str);
        let only = case
            .get("only")
            .and_then(JsonValue::as_str)
            .and_then(Mechanism::parse);

        let found = detect(
            image,
            only,
            |name| present.iter().any(|item| item == name),
            |mechanism| {
                probed.borrow_mut().push(mechanism.name().to_owned());
                working.iter().any(|item| item == mechanism.name())
            },
        );
        let expected_mech = case.get("mechanism").and_then(JsonValue::as_str);
        assert_eq!(found.map(Mechanism::name), expected_mech, "{case}");
        assert_eq!(
            *probed.borrow(),
            strings(case.get("probed").unwrap()),
            "{case}"
        );
    }
}

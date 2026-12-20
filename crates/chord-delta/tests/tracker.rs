//! Replays mutation scripts recorded through the upstream Chord tracker.

use chord_delta::{Draft, Op, Seg, Tracker, overlap, path};
use ultron_json::JsonValue;

fn fixture() -> JsonValue {
    ultron_json::parse(include_str!("../fixtures/tracker.json")).expect("fixture parses")
}

fn segments(value: &JsonValue) -> Vec<Seg> {
    value
        .as_array()
        .expect("path array")
        .iter()
        .map(|segment| match segment {
            JsonValue::String(key) => Seg::Key(key.clone()),
            JsonValue::Number(index) => Seg::Index(index.as_u64().expect("index") as usize),
            other => panic!("bad segment {other}"),
        })
        .collect()
}

fn step_key(step: &JsonValue) -> Seg {
    match step.get("key").unwrap() {
        JsonValue::String(key) => Seg::Key(key.clone()),
        JsonValue::Number(index) => Seg::Index(index.as_u64().expect("index") as usize),
        other => panic!("bad key {other}"),
    }
}

fn step_items(step: &JsonValue) -> Vec<JsonValue> {
    step.get("items").unwrap().as_array().expect("items").clone()
}

fn run_step(draft: &Draft, step: &JsonValue) {
    let parent = segments(step.get("path").unwrap());
    let child = || {
        let mut target = parent.clone();
        target.push(step_key(step));
        target
    };
    let result = match step.get("m").unwrap().as_str().expect("step name") {
        "set" => draft.set(&child(), step.get("value").unwrap().clone()),
        "delete" => draft.delete(&child()),
        "push" => draft.push(&parent, step_items(step)).map(drop),
        "pop" => draft.pop(&parent).map(drop),
        "shift" => draft.shift(&parent).map(drop),
        "unshift" => draft.unshift(&parent, step_items(step)).map(drop),
        "splice" => {
            let at = |name: &str| step.get(name).unwrap().as_u64().expect("count") as usize;
            draft
                .splice(&parent, at("start"), at("remove"), step_items(step))
                .map(drop)
        }
        "length" => draft.set_len(&parent, step.get("len").unwrap().as_u64().expect("len") as usize),
        other => panic!("unknown step {other}"),
    };
    result.unwrap_or_else(|error| panic!("{step}: {error}"));
}

#[test]
fn replays_tracker_fixtures() {
    let data = fixture();
    for case in data.get("cases").unwrap().as_array().expect("cases") {
        let name = case.get("name").unwrap().as_str().expect("name");
        let mut tracker = Tracker::new(case.get("base").unwrap().clone());
        let batches = case.get("batches").unwrap().as_array().expect("batches");
        for (index, batch) in batches.iter().enumerate() {
            let draft = tracker.begin_change().expect("container root");
            for step in batch.get("steps").unwrap().as_array().expect("steps") {
                run_step(&draft, step);
            }
            let prepared = draft.prepare().expect("prepare");
            let ops: Vec<JsonValue> = prepared.ops.iter().map(Op::to_json).collect();
            assert_eq!(&JsonValue::Array(ops), batch.get("ops").unwrap(), "{name} batch {index}");
            assert_eq!(prepared.value.as_ref(), batch.get("value").unwrap(), "{name} batch {index}");
            tracker.adopt(&prepared).expect("adopt");
        }
    }
}

#[test]
fn revokes_stale_drafts() {
    let mut tracker = Tracker::new(ultron_json::parse(r#"{"count":0,"items":[]}"#).unwrap());
    let draft = tracker.begin_change().unwrap();
    let alias = draft.clone();
    assert!(alias.ptr_eq(&draft));
    draft.set(&path!["count"], JsonValue::from(1)).unwrap();
    assert_eq!(alias.get(&path!["count"]).unwrap(), Some(JsonValue::from(1)));

    let prepared = draft.prepare().unwrap();
    assert_eq!(
        alias.get(&path!["count"]).unwrap_err().to_string(),
        "Cannot use a settled overlay"
    );
    assert_eq!(
        alias.set(&path!["count"], JsonValue::from(2)).unwrap_err().to_string(),
        "Cannot use a settled overlay"
    );
    assert_eq!(
        draft.prepare().unwrap_err().to_string(),
        "Change has already been settled"
    );

    let competing = tracker.begin_change().unwrap();
    competing
        .push(&path!["items"], vec![JsonValue::from("x")])
        .unwrap();
    let competing = competing.prepare().unwrap();

    tracker.adopt(&prepared).unwrap();
    assert_eq!(
        **tracker.value(),
        ultron_json::parse(r#"{"count":1,"items":[]}"#).unwrap()
    );
    assert_eq!(
        tracker.adopt(&competing).unwrap_err().to_string(),
        "Prepared change is stale"
    );
    assert_eq!(tracker.revision(), 1);

    let empty = tracker.begin_change().unwrap().prepare().unwrap();
    assert!(empty.ops.is_empty());
    assert!(std::sync::Arc::ptr_eq(&empty.value, tracker.value()));
}

#[test]
fn rejects_holes_unresolved() {
    let tracker = Tracker::new(ultron_json::parse(r#"{"l":[1],"n":1}"#).unwrap());
    let draft = tracker.begin_change().unwrap();
    assert_eq!(
        draft.set(&path!["l", 2], JsonValue::from(0)).unwrap_err().to_string(),
        "Overlay arrays cannot contain holes"
    );
    assert_eq!(
        draft.delete(&path!["l", 0]).unwrap_err().to_string(),
        "Overlay arrays cannot contain holes"
    );
    assert_eq!(
        draft.set(&path!["n", "x"], JsonValue::from(0)).unwrap_err().to_string(),
        "Draft path [\"n\"] does not resolve"
    );
    assert_eq!(draft.get(&path!["missing", "x"]).unwrap(), None);
}

#[test]
fn overlap_matches_upstream() {
    assert_eq!(overlap("abcdef", "defxyz", 65_536), 3);
    assert_eq!(overlap("a😀b", "😀bc", 65_536), 3);
    assert_eq!(overlap("same", "other", 65_536), 0);
    assert_eq!(overlap("", "x", 65_536), 0);
    assert_eq!(overlap("aaaaaaaaaaaab", "bz", 65_536), 1);
    assert_eq!(overlap("xaxaxaxaxaxaxaxaxaxa", "ay", 65_536), 0);
}

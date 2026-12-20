//! Seeded property tests for jsrt temp-dir /tmp avoidance, UTF-16 slicing,
//! base64/URI round-trips, path normalization, diff invariants, and streaming JSON parsing.

use std::collections::HashMap;
use std::path::PathBuf;

use jsrt::{base64, diff, fs as jfs, json_parse, path as jpath, uri, utf16};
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

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

fn is_under_system_tmp(path: &std::path::Path) -> bool {
    use std::path::Component;
    let mut norm = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                norm.pop();
            }
            Component::CurDir => {}
            other => norm.push(other),
        }
    }
    norm.starts_with("/tmp")
}

#[test]
fn pbt_temp_dir_avoids_tmp() {
    let tmpdir_candidates: &[Option<&str>] = &[
        None,
        Some(""),
        Some("/tmp"),
        Some("/tmp/"),
        Some("/tmp/ultron-sub"),
        Some("/tmp/a/b/.."),
        Some("/var/..//tmp/nested"),
        Some("/tmp/./sub"),
        Some("/var/cache/disk-tmp"),
        Some("/home/tester/custom-tmp/"),
        Some("/tmp2/safe"),
    ];

    let home_candidates: &[Option<&str>] = &[
        None,
        Some(""),
        Some("/home/tester"),
        Some("/var/lib/agent"),
    ];
    let xdg_candidates: &[Option<&str>] = &[None, Some(""), Some("/var/cache/xdg")];
    let agent_candidates: &[Option<&str>] = &[
        None,
        Some(""),
        Some("~/my-agent"),
        Some("/opt/ultron-agent"),
    ];

    for seed in 0..300_u64 {
        let mut rng = Rng::new(seed);
        let mut env = HashMap::<&str, String>::new();
        if let Some(val) = *rng.pick(tmpdir_candidates) {
            env.insert("TMPDIR", val.to_string());
        }
        if let Some(val) = *rng.pick(home_candidates) {
            env.insert("HOME", val.to_string());
        }
        if let Some(val) = *rng.pick(xdg_candidates) {
            env.insert("XDG_CACHE_HOME", val.to_string());
        }
        if let Some(val) = *rng.pick(agent_candidates) {
            env.insert("ULTRON_CODING_AGENT_DIR", val.to_string());
        }

        let resolved = jfs::resolve_temp_dir(&|key| env.get(key).cloned());
        let valid_tmpdir = env
            .get("TMPDIR")
            .filter(|val| !val.is_empty())
            .filter(|val| !is_under_system_tmp(std::path::Path::new(val)));
        let has_home = env.get("HOME").is_some_and(|val| !val.is_empty());
        let has_xdg = env.get("XDG_CACHE_HOME").is_some_and(|val| !val.is_empty());

        if let Some(dir) = &resolved {
            assert!(!is_under_system_tmp(dir), "seed {seed}: resolved under /tmp: {dir:?}");
            if let Some(td) = valid_tmpdir {
                let expected = PathBuf::from(td.trim_end_matches('/'));
                assert_eq!(dir, &expected, "seed {seed}: valid TMPDIR not honored");
            }
        } else {
            assert!(
                valid_tmpdir.is_none() && !has_home && !has_xdg,
                "seed {seed}: returned None despite fallback in {env:?}"
            );
        }
    }
}

#[test]
fn pbt_text_diff_invariants() {
    const CHARS: &[&str] = &[
        "a", "z", "0", " ", "/", ".", "..", "~", "%", "+", "&", "=", "?", "#", "café", "日本語",
        "🔥", "👨‍👩‍👧‍👦", "\n", "\r\n", "\"", "\\", "{", "}", "[", "]", ":", ",",
    ];

    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);
        let len = rng.below(32);
        let mut sample = String::new();
        for _ in 0..len {
            sample.push_str(rng.pick(CHARS));
        }

        check_utf16_and_codecs(&mut rng, &sample, seed);
        check_diff_and_streaming_json(&mut rng, &sample, seed);
    }
}

fn check_utf16_and_codecs(rng: &mut Rng, sample: &str, seed: u64) {
    let u16_len = utf16::len(sample);
    assert_eq!(u16_len, sample.encode_utf16().count());
    let cut = rng.below(u16_len + 5);
    let head = utf16::head(sample, cut);
    let skip = utf16::skip(sample, cut);
    assert!(utf16::len(head) <= cut, "seed {seed}: head exceeded cut");
    assert!(sample.starts_with(head), "seed {seed}: head not prefix");
    assert!(sample.ends_with(skip), "seed {seed}: skip not suffix");
    assert!(sample.ends_with(utf16::tail(sample, cut)), "seed {seed}: tail not suffix");

    let byte_len = rng.below(64);
    let raw_bytes: Vec<u8> = (0..byte_len).map(|_| (rng.next() & 0xFF) as u8).collect();
    let encoded = base64::encode(&raw_bytes);
    assert_eq!(base64::atob(&encoded).as_deref(), Some(raw_bytes.as_slice()));

    let enc_uri = uri::encode_component(sample);
    assert_eq!(uri::decode_component(&enc_uri).as_deref(), Some(sample));

    let normalized = jpath::normalize(sample);
    assert_eq!(jpath::normalize(&normalized), normalized);
}

fn build_sample_object(sample: &str, seed: u64) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("k".to_string(), JsonValue::from(sample));
    map.insert("n".to_string(), JsonValue::from(seed));
    map.insert(
        "arr".to_string(),
        JsonValue::Array(vec![
            JsonValue::from(1),
            JsonValue::Bool(true),
            JsonValue::Null,
            JsonValue::from("café"),
        ]),
    );
    JsonValue::Object(map)
}

fn check_diff_and_streaming_json(rng: &mut Rng, sample: &str, seed: u64) {
    let left = (0..rng.below(10))
        .map(|_| format!("line-{}", rng.below(5)))
        .collect::<Vec<_>>()
        .join("\n");
    let right = (0..rng.below(10))
        .map(|_| format!("line-{}", rng.below(5)))
        .collect::<Vec<_>>()
        .join("\n");
    let changes = diff::diff_lines(&left, &right);

    let mut left_out = String::new();
    let mut right_out = String::new();
    for change in &changes {
        if !change.added {
            left_out.push_str(&change.value);
        }
        if !change.removed {
            right_out.push_str(&change.value);
        }
    }

    assert_eq!(left_out, left, "seed {seed}: left mismatch");
    assert_eq!(right_out, right, "seed {seed}: right mismatch");
    let _ = diff::generate_diff_string(&left, &right, 2);

    let obj = build_sample_object(sample, seed);
    let full = ultron_json::stringify_exact(&obj);
    assert_eq!(json_parse::parse_streaming_json(&full), obj);
    let mut char_cuts: Vec<usize> = full.char_indices().map(|(index, _)| index).collect();
    char_cuts.push(full.len());
    let cut_idx = *rng.pick(&char_cuts);
    let _: JsonValue = json_parse::parse_streaming_json(&full[..cut_idx]);
    let _ = json_parse::partial_parse(sample);
}

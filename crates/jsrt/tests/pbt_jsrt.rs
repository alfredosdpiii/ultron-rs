//! Seeded property tests for jsrt temp-dir /tmp avoidance, atomic writes, UTF-16 slicing,
//! base64/URI round-trips, path normalization, diff invariants, and streaming JSON parsing.

#![allow(clippy::disallowed_methods, reason = "tests may create temp dirs outside /tmp")]

use std::collections::HashMap;
use std::path::PathBuf;

use jsrt::{base64, diff, fs as jfs, json_parse, path as jpath, uri, utf16};
use serde_json::{Value, json};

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

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

fn is_under_system_tmp(p: &std::path::Path) -> bool {
    use std::path::Component;
    let mut norm = PathBuf::new();
    for part in p.components() {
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
fn pbt_temp_dir_never_resolves_under_tmp() {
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
    let home_candidates: &[Option<&str>] = &[None, Some(""), Some("/home/tester"), Some("/var/lib/agent")];
    let xdg_candidates: &[Option<&str>] = &[None, Some(""), Some("/var/cache/xdg")];
    let agent_candidates: &[Option<&str>] = &[None, Some(""), Some("~/my-agent"), Some("/opt/ultron-agent")];

    for seed in 0..300_u64 {
        let mut rng = Rng::new(seed);
        let mut env = HashMap::<&str, String>::new();
        if let Some(v) = *rng.pick(tmpdir_candidates) {
            env.insert("TMPDIR", v.to_string());
        }
        if let Some(v) = *rng.pick(home_candidates) {
            env.insert("HOME", v.to_string());
        }
        if let Some(v) = *rng.pick(xdg_candidates) {
            env.insert("XDG_CACHE_HOME", v.to_string());
        }
        if let Some(v) = *rng.pick(agent_candidates) {
            env.insert("ULTRON_CODING_AGENT_DIR", v.to_string());
        }

        let resolved = jfs::resolve_temp_dir(&|k| env.get(k).cloned());

        let valid_tmpdir = env
            .get("TMPDIR")
            .filter(|v| !v.is_empty())
            .filter(|v| !is_under_system_tmp(std::path::Path::new(v)));
        let has_home = env.get("HOME").is_some_and(|v| !v.is_empty());
        let has_xdg = env.get("XDG_CACHE_HOME").is_some_and(|v| !v.is_empty());

        if let Some(dir) = &resolved {
            assert!(
                !is_under_system_tmp(dir),
                "seed {seed}: resolve_temp_dir resolved under /tmp: {dir:?} with env {env:?}"
            );
            if let Some(td) = valid_tmpdir {
                let expected = PathBuf::from(td.trim_end_matches('/'));
                assert_eq!(dir, &expected, "seed {seed}: valid injected TMPDIR not honored");
            }
        } else {
            assert!(
                valid_tmpdir.is_none() && !has_home && !has_xdg,
                "seed {seed}: returned None despite valid fallback in env {env:?}"
            );
        }
    }
}

#[test]
fn pbt_text_diff_utf16_and_path_invariants() {
    const CHARS: &[&str] = &[
        "a",
        "z",
        "0",
        " ",
        "/",
        ".",
        "..",
        "~",
        "%",
        "+",
        "&",
        "=",
        "?",
        "#",
        "café",
        "日本語",
        "🔥",
        "👨‍👩‍👧‍👦",
        "\n",
        "\r\n",
        "\"",
        "\\",
        "{",
        "}",
        "[",
        "]",
        ":",
        ",",
    ];

    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);
        let len = rng.below(32);
        let mut s = String::new();
        for _ in 0..len {
            s.push_str(rng.pick(CHARS));
        }

        check_utf16_and_codecs(&mut rng, &s, seed);
        check_diff_and_streaming_json(&mut rng, &s, seed);
    }
}

fn check_utf16_and_codecs(rng: &mut Rng, s: &str, seed: u64) {
    let u16_len = utf16::len(s);
    assert_eq!(u16_len, s.encode_utf16().count());
    let cut = rng.below(u16_len + 5);
    let head = utf16::head(s, cut);
    let skip = utf16::skip(s, cut);
    assert!(utf16::len(head) <= cut, "seed {seed}: utf16::head exceeded cut");
    assert!(s.starts_with(head), "seed {seed}: utf16::head not prefix");
    assert!(s.ends_with(skip), "seed {seed}: utf16::skip not suffix");
    assert!(s.ends_with(utf16::tail(s, cut)), "seed {seed}: utf16::tail not suffix");

    let byte_len = rng.below(64);
    let raw_bytes: Vec<u8> = (0..byte_len).map(|_| (rng.next() & 0xFF) as u8).collect();
    let encoded = base64::encode(&raw_bytes);
    assert_eq!(
        base64::atob(&encoded).as_deref(),
        Some(raw_bytes.as_slice()),
        "seed {seed}: base64 round-trip failed"
    );

    let enc_uri = uri::encode_component(s);
    assert_eq!(
        uri::decode_component(&enc_uri).as_deref(),
        Some(s),
        "seed {seed}: URI component round-trip failed for {s:?}"
    );

    let p = jpath::normalize(s);
    assert_eq!(
        jpath::normalize(&p),
        p,
        "seed {seed}: path::normalize not idempotent for {s:?}"
    );
}

fn check_diff_and_streaming_json(rng: &mut Rng, s: &str, seed: u64) {
    let old_text = (0..rng.below(10))
        .map(|_| format!("line-{}", rng.below(5)))
        .collect::<Vec<_>>()
        .join("\n");
    let new_text = (0..rng.below(10))
        .map(|_| format!("line-{}", rng.below(5)))
        .collect::<Vec<_>>()
        .join("\n");
    let changes = diff::diff_lines(&old_text, &new_text);
    let recon_old: String = changes.iter().filter(|c| !c.added).map(|c| c.value.as_str()).collect();
    let recon_new: String = changes
        .iter()
        .filter(|c| !c.removed)
        .map(|c| c.value.as_str())
        .collect();
    assert_eq!(
        recon_old, old_text,
        "seed {seed}: diff_lines old reconstruction mismatch"
    );
    assert_eq!(
        recon_new, new_text,
        "seed {seed}: diff_lines new reconstruction mismatch"
    );
    let _ = diff::generate_diff_string(&old_text, &new_text, 2);

    let obj = json!({"k": s, "n": seed, "arr": [1, true, null, "café"]});
    let full = serde_json::to_string(&obj).unwrap();
    assert_eq!(json_parse::parse_streaming_json(&full), obj);
    let mut char_cuts: Vec<usize> = full.char_indices().map(|(i, _)| i).collect();
    char_cuts.push(full.len());
    let cut_idx = *rng.pick(&char_cuts);
    let _: Value = json_parse::parse_streaming_json(&full[..cut_idx]);
    let _ = json_parse::partial_parse(s);
}

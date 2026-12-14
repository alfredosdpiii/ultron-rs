//! Seeded property tests for session-core memory backend selection (be354a18) and
//! situational skill excerpting caps/empty-heading omission (b4cef45c).

use std::collections::HashMap;

use config::settings::SettingsManager;
use serde_json::json;
use session_core::compose::memory_backend;
use session_core::situational_skills::{MAX_TEXT_CHARS, excerpt, section};
use tempfile::tempdir;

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
fn pbt_memory_selection_and_excerpt_invariants() {
    let dir = tempdir().unwrap();
    let cwd = dir.path().join("work");
    let agent = dir.path().join("agent");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&agent).unwrap();

    // When memory.backend is "memory-log" and ULTRON_MEMORY_LOG_DIR turns it off, choice must NEVER fall back to memorantado.
    let mut mgr = SettingsManager::create(&cwd, &agent, true);
    mgr.set_global("memory", Some(json!({"backend": "memory-log"})));

    for off_val in ["off", "0", "false", "none", "OFF", "FALSE"] {
        let mut env = HashMap::new();
        env.insert("ULTRON_MEMORY_LOG_DIR", off_val.to_string());
        env.insert("ULTRON_HINDSIGHT_URL", "off".to_string());
        env.insert("ULTRON_MEMORANTADO_URL", "off".to_string());
        let choice = memory_backend(&|k| env.get(k).cloned(), &mgr, &agent);
        assert!(
            choice.memory_log.is_none(),
            "ULTRON_MEMORY_LOG_DIR={off_val} should disable memory_log"
        );
        assert!(
            matches!(choice.backend, memorantado::Backend::Off),
            "ULTRON_MEMORY_LOG_DIR={off_val} fell through to memorantado detection"
        );
    }

    // Excerpting arbitrary markdown skills across UTF-8/headings respects caps and omits empty heading lists.
    for seed in 0..200_u64 {
        let mut rng = Rng::new(seed);
        let mut doc = format!("# Skill {seed}\n");
        let sections = 1 + rng.below(10);
        for s in 0..sections {
            if rng.below(3) != 0 {
                doc.push_str(&format!("\n## Section {s}\n"));
            }
            let body_len = 100 + rng.below(2500);
            let ch = if rng.below(3) == 0 { "日" } else { "x" };
            doc.push_str(&ch.repeat(body_len));
            doc.push('\n');
        }

        let out = excerpt(&doc, "SKILL.md");
        assert!(
            !out.contains("[The rest, , is in"),
            "seed {seed}: excerpt emitted empty heading list: {out:?}"
        );
        if doc.chars().count() <= MAX_TEXT_CHARS {
            assert_eq!(out, doc, "seed {seed}: short doc unexpectedly modified");
        } else {
            assert!(
                out.contains("SKILL.md"),
                "seed {seed}: truncated excerpt omitted file pointer"
            );
        }

        let _ = section(&doc, "Section 0");
    }
}

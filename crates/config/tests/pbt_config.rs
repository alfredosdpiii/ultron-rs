//! Seeded property tests for SettingsManager concurrent patch isolation (no clobber of sibling keys)
//! and deep_merge associativity/idempotence.

use config::settings::{Settings, SettingsManager, deep_merge};
use serde_json::{Map, Value, json};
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

fn gen_settings_map(rng: &mut Rng, depth: usize) -> Settings {
    const KEYS: &[&str] = &["a", "b", "c", "d", "nested", "accounts", "enabled"];
    let mut map = Map::new();
    let count = 1 + rng.below(5);
    for _ in 0..count {
        let key = KEYS[rng.below(KEYS.len())].to_string();
        let val = if depth > 0 && rng.below(3) == 0 {
            Value::Object(gen_settings_map(rng, depth - 1))
        } else {
            match rng.below(4) {
                0 => json!(rng.below(100)),
                1 => json!(rng.below(2) == 0),
                2 => json!(format!("v{}", rng.below(10))),
                _ => json!(["x", "y"]),
            }
        };
        map.insert(key, val);
    }
    map
}

#[test]
fn pbt_settings_merge_and_concurrent_patch() {
    for seed in 0..100_u64 {
        let mut rng = Rng::new(seed);
        let a = gen_settings_map(&mut rng, 2);
        let b = gen_settings_map(&mut rng, 2);
        let empty = Map::new();

        assert_eq!(deep_merge(&a, &empty), a, "seed {seed}: right identity failed");
        assert_eq!(deep_merge(&empty, &a), a, "seed {seed}: left identity failed");
        assert_eq!(deep_merge(&a, &a), a, "seed {seed}: idempotence failed");
        let ab = deep_merge(&a, &b);
        assert_eq!(deep_merge(&ab, &b), ab, "seed {seed}: absorbing override failed");

        // Two processes with stale snapshots patching disjoint keys under "autoreview" must not clobber each other.
        let dir = tempdir().unwrap();
        let cwd = dir.path().join("work");
        let agent = dir.path().join("agent");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&agent).unwrap();

        let mut proc_a = SettingsManager::create(&cwd, &agent, true);
        let mut proc_b = SettingsManager::create(&cwd, &agent, true);

        let accounts_val = json!([format!("acct-{seed}-a"), format!("acct-{seed}-b")]);
        let mode_val = json!(if rng.below(2) == 0 { "auto" } else { "deep" });
        let top_val = json!(format!("theme-{seed}"));

        proc_a.patch_global_object("autoreview", &[("accounts", Some(accounts_val.clone()))]);
        proc_b.patch_global_object("autoreview", &[("mode", Some(mode_val.clone()))]);
        proc_a.set_global("theme", Some(top_val.clone()));

        let reader = SettingsManager::create(&cwd, &agent, true);
        let ar = reader
            .global_settings()
            .get("autoreview")
            .and_then(Value::as_object)
            .unwrap();
        assert_eq!(
            ar.get("accounts"),
            Some(&accounts_val),
            "seed {seed}: stale proc_b write clobbered autoreview.accounts"
        );
        assert_eq!(
            ar.get("mode"),
            Some(&mode_val),
            "seed {seed}: proc_a write clobbered autoreview.mode"
        );
        assert_eq!(reader.global_settings().get("theme"), Some(&top_val));
    }
}

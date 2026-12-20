//! Seeded property tests for `SettingsManager` concurrent patch isolation and
//! `deep_merge` associativity/idempotence.

use config::settings::{Settings, SettingsManager, deep_merge};
use ultron_json::{JsonMap, JsonValue};

use crate::common::TempDir;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut val = self.0;
        val = (val ^ (val >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        val = (val ^ (val >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        val ^ (val >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

fn gen_settings_map(rng: &mut Rng, depth: usize) -> Settings {
    const KEYS: &[&str] = &["a", "b", "c", "d", "nested", "accounts", "enabled"];
    let mut map = JsonMap::new();
    let count = 1 + rng.below(5);
    for _ in 0..count {
        let key = KEYS[rng.below(KEYS.len())].to_string();
        let val = if depth > 0 && rng.below(3) == 0 {
            JsonValue::Object(gen_settings_map(rng, depth - 1))
        } else {
            match rng.below(4) {
                0 => JsonValue::from(rng.below(100)),
                1 => JsonValue::Bool(rng.below(2) == 0),
                2 => JsonValue::from(format!("v{}", rng.below(10))),
                _ => JsonValue::Array(vec![JsonValue::from("x"), JsonValue::from("y")]),
            }
        };
        map.insert(key, val);
    }
    map
}

#[test]
fn pbt_settings_merge_and_patch() {
    for seed in 0..100_u64 {
        let mut rng = Rng::new(seed);
        let first = gen_settings_map(&mut rng, 2);
        let second = gen_settings_map(&mut rng, 2);
        let empty = JsonMap::new();

        assert_eq!(deep_merge(&first, &empty), first, "seed {seed}: right identity failed");
        assert_eq!(deep_merge(&empty, &first), first, "seed {seed}: left identity failed");
        assert_eq!(deep_merge(&first, &first), first, "seed {seed}: idempotence failed");
        let merged = deep_merge(&first, &second);
        assert_eq!(deep_merge(&merged, &second), merged, "seed {seed}: absorbing override failed");

        let dir = TempDir::new("pbt-cfg");
        let cwd = dir.path().join("work");
        let agent = dir.path().join("agent");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&agent).unwrap();

        let mut proc_a = SettingsManager::create(&cwd, &agent, true);
        let mut proc_b = SettingsManager::create(&cwd, &agent, true);

        let accounts_val = JsonValue::Array(vec![
            JsonValue::from(format!("acct-{seed}-a")),
            JsonValue::from(format!("acct-{seed}-b")),
        ]);
        let mode_val = JsonValue::from(if rng.below(2) == 0 { "auto" } else { "deep" });
        let top_val = JsonValue::from(format!("theme-{seed}"));

        proc_a.patch_global_object("autoreview", &[("accounts", Some(accounts_val.clone()))]);
        proc_b.patch_global_object("autoreview", &[("mode", Some(mode_val.clone()))]);
        proc_a.set_global("theme", Some(top_val.clone()));

        let reader = SettingsManager::create(&cwd, &agent, true);
        let ar = reader
            .global_settings()
            .get("autoreview")
            .and_then(JsonValue::as_object)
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

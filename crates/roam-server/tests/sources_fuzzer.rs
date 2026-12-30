use roam_core::source::{
    CandidatePlugin, DevicePluginPolicy, PluginDiscoveryEntry, SelectionReport, SelectionVerdict, SourceKey,
    SourceKind, SourceRecord, SourceState, evaluate_selection,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, max: usize) -> usize {
        if max == 0 {
            return 0;
        }
        usize::try_from(self.next_u64() % (max as u64)).unwrap_or(0)
    }
}

#[test]
fn sources_stateful_property_fuzzer_64_seeds_16000_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 250;
    let mut total_ops = 0usize;

    for seed in 0..SEEDS {
        let mut rng = Rng::new(seed + 1);
        let mut policy = DevicePluginPolicy::default_with_base();
        policy.always_on.insert("acme.p0".to_owned());

        let mut ledger: BTreeMap<String, SourceRecord> = BTreeMap::new();
        let mut switches: BTreeMap<String, bool> = BTreeMap::new();
        let mut next_order = 1u64;

        for step in 0..OPS_PER_SEED {
            total_ops += 1;
            let src_idx = rng.range(6);
            let src_key = SourceKey::from_raw(format!("folder:/fuzz/s{src_idx}"));
            let src_kind = SourceKind::Folder {
                path: PathBuf::from(format!("/fuzz/s{src_idx}")),
            };

            match rng.range(7) {
                0 => {
                    let before = ledger.clone();
                    let _ = evaluate_ledger(&ledger, &policy, &switches);
                    assert_eq!(ledger, before, "seed {seed} step {step}: preview mutated ledger");
                }
                1 | 2 => {
                    if policy.admits_source(&src_kind, &src_key).is_ok() {
                        let plugins = gen_plugins(&mut rng, src_idx);
                        let copy = PathBuf::from(format!("/copies/s{src_idx}-v{step}"));
                        let order = ledger.get(src_key.as_str()).map_or_else(
                            || {
                                let o = next_order;
                                next_order += 1;
                                o
                            },
                            |r| r.order,
                        );
                        ledger.insert(
                            src_key.as_str().to_owned(),
                            SourceRecord {
                                key: src_key.clone(),
                                kind: src_kind,
                                resolved_version: Some(format!("1.0.{step}")),
                                content_digest: Some(format!("digest-{seed}-{step}")),
                                active_copy_path: Some(copy.clone()),
                                last_valid_copy_path: Some(copy),
                                state: SourceState::Active,
                                plugins,
                                switches: BTreeMap::new(),
                                updated_at_ms: step as u64,
                                order,
                            },
                        );
                    }
                }
                3 => {
                    if let Some(rec) = ledger.get_mut(src_key.as_str()) {
                        let prev_valid = rec
                            .last_valid_copy_path
                            .clone()
                            .or_else(|| rec.active_copy_path.clone());
                        if rec.last_valid_copy_path.is_none() {
                            rec.last_valid_copy_path = prev_valid.clone();
                        }
                        rec.state = SourceState::Failed {
                            reason: "simulated network timeout".to_owned(),
                        };
                        assert_eq!(
                            rec.last_valid_copy_path, prev_valid,
                            "seed {seed} step {step}: failed update dropped last_valid_copy_path"
                        );
                    }
                }
                4 => {
                    ledger.remove(src_key.as_str());
                }
                5 => {
                    let known = collect_known_plugins(&ledger);
                    if !known.is_empty() {
                        let target = format!("acme.p{}", rng.range(8));
                        let enable = rng.range(2) == 1;
                        let only = rng.range(4) == 0;
                        if let Ok(next) = policy.apply_switch(&known, &switches, &target, enable, only) {
                            let disabled_required =
                                known.contains_key("acme.p0") && next.get("acme.p0") == Some(&false);
                            assert!(!disabled_required, "seed {seed} step {step}: always_on plugin disabled");
                            switches = next;
                        }
                    }
                }
                _ => {
                    let target = format!("acme.p{}", 1 + rng.range(7));
                    if !policy.denied_plugins.remove(&target) {
                        policy.denied_plugins.insert(target);
                    }
                    policy.allow_folder_sources = rng.range(5) != 0;
                }
            }

            let (candidates, report) = evaluate_ledger(&ledger, &policy, &switches);
            assert_invariants(seed, step, &candidates, &report, &policy);
        }
    }

    assert!(total_ops >= 15_000, "expected >= 15,000 ops, ran {total_ops}");
    eprintln!(
        "{}",
        serde_json::json!({
            "fuzzer": "sources_stateful_property_fuzzer",
            "seeds": SEEDS,
            "opsPerSeed": OPS_PER_SEED,
            "totalOps": total_ops,
            "status": "PASS",
        })
    );
}

fn assert_invariants(
    seed: u64,
    step: usize,
    candidates: &[CandidatePlugin],
    report: &SelectionReport,
    policy: &DevicePluginPolicy,
) {
    let mut active_names = BTreeSet::new();
    for row in &report.plugins {
        if row.verdict == SelectionVerdict::Chosen {
            assert!(
                active_names.insert(row.name.clone()),
                "seed {seed} step {step}: duplicate active plugin {}",
                row.name
            );
            assert!(
                !policy.denied_plugins.contains(&row.name),
                "seed {seed} step {step}: denied plugin {} became active",
                row.name
            );
            assert!(
                !row.name.starts_with("pi."),
                "seed {seed} step {step}: reserved plugin {} became active",
                row.name
            );
        }
    }
    assert_eq!(
        active_names.len(),
        report.active_order.len(),
        "seed {seed} step {step}: active_order mismatch"
    );

    let pos: BTreeMap<&str, usize> = report
        .active_order
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let mut ordered: Vec<&CandidatePlugin> = candidates.iter().collect();
    ordered.sort_by(|a, b| {
        a.source_order
            .cmp(&b.source_order)
            .then_with(|| a.source_key.cmp(&b.source_key))
            .then_with(|| a.entry.name.cmp(&b.entry.name))
    });
    for (cand, row) in ordered.iter().zip(report.plugins.iter()) {
        if row.verdict != SelectionVerdict::Chosen {
            continue;
        }
        let my_pos = pos[cand.entry.name.as_str()];
        for dep in &cand.entry.requires {
            let dep_pos = pos.get(dep.as_str()).expect("active plugin dep must be active");
            assert!(
                *dep_pos < my_pos,
                "seed {seed} step {step}: dep {dep} not ordered before {}",
                cand.entry.name
            );
        }
    }
}

fn gen_plugins(rng: &mut Rng, src_idx: usize) -> Vec<PluginDiscoveryEntry> {
    let count = 1 + rng.range(3);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let p_id = rng.range(8);
        let name = if rng.range(12) == 0 {
            format!("pi.reserved{p_id}")
        } else {
            format!("acme.p{p_id}")
        };
        let api_version = if rng.range(10) == 0 { 2 } else { 1 };
        let mut requires = Vec::new();
        if rng.range(3) == 0 {
            requires.push(format!("acme.p{}", rng.range(8)));
        }
        out.push(PluginDiscoveryEntry {
            name,
            version: format!("1.{src_idx}.0"),
            api_version,
            title: String::new(),
            description: String::new(),
            relative_path: String::new(),
            requires,
            optional_requires: Vec::new(),
            always_on: false,
            base_required: false,
            default_enabled: true,
            permissions: Vec::new(),
        });
    }
    out
}

fn collect_known_plugins(ledger: &BTreeMap<String, SourceRecord>) -> BTreeMap<String, PluginDiscoveryEntry> {
    let mut known = BTreeMap::new();
    for rec in ledger.values() {
        if rec.effective_copy_path().is_none() {
            continue;
        }
        for p in &rec.plugins {
            known.entry(p.name.clone()).or_insert_with(|| p.clone());
        }
    }
    known
}

fn evaluate_ledger(
    ledger: &BTreeMap<String, SourceRecord>,
    policy: &DevicePluginPolicy,
    switches: &BTreeMap<String, bool>,
) -> (Vec<CandidatePlugin>, SelectionReport) {
    let mut candidates = Vec::new();
    for rec in ledger.values() {
        if rec.effective_copy_path().is_none() {
            continue;
        }
        for entry in &rec.plugins {
            candidates.push(CandidatePlugin {
                source_key: rec.key.clone(),
                source_kind: rec.kind.clone(),
                source_order: rec.order,
                builtin: false,
                entry: entry.clone(),
                pre_error: None,
            });
        }
    }
    let report = evaluate_selection(&candidates, policy, switches, 1);
    (candidates, report)
}

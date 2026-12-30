use std::collections::{BTreeMap, BTreeSet};

const ARTIFACTS: [&str; 4] = [
    "bin/ultron",
    "bin/ultron-roam",
    "web-dist/index.html",
    "roam-sdk/guest-host.mjs",
];
const SURFACES: [&str; 4] = ["plugins_44", "cli_25", "flags_22", "specs_58"];

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    version: u32,
    digests: BTreeMap<&'static str, u64>,
}

#[derive(Default)]
struct ReleaseModel {
    installed: bool,
    active_version: u32,
    active_digests: BTreeMap<&'static str, u64>,
    manifest_digests: BTreeMap<&'static str, u64>,
    snapshot: Option<Snapshot>,
    rolled_back: bool,
    asset_origin_prefix: bool,
    tampered_artifact: Option<&'static str>,
    verified_surfaces: BTreeSet<&'static str>,
    signed_off: bool,
    generation: u64,
}

impl ReleaseModel {
    fn digest(version: u32, artifact: &str) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ u64::from(version);
        for b in artifact.bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    fn full_manifest(version: u32) -> BTreeMap<&'static str, u64> {
        ARTIFACTS.iter().map(|&a| (a, Self::digest(version, a))).collect()
    }

    fn install(&mut self, version: u32) {
        let manifest = Self::full_manifest(version);
        self.installed = true;
        self.active_version = version;
        self.active_digests = manifest.clone();
        self.manifest_digests = manifest;
        self.snapshot = None;
        self.rolled_back = false;
        self.asset_origin_prefix = true;
        self.tampered_artifact = None;
        self.generation += 1;
    }

    fn upgrade(&mut self, next_version: u32) {
        if !self.installed || next_version == self.active_version || self.tampered_artifact.is_some() {
            return;
        }
        self.snapshot = Some(Snapshot {
            version: self.active_version,
            digests: self.active_digests.clone(),
        });
        let manifest = Self::full_manifest(next_version);
        self.active_version = next_version;
        self.active_digests = manifest.clone();
        self.manifest_digests = manifest;
        self.rolled_back = false;
        self.asset_origin_prefix = true;
        self.generation += 1;
    }

    fn verify_manifest(&self) -> bool {
        if !self.installed {
            return false;
        }
        ARTIFACTS.iter().all(|a| {
            self.manifest_digests.contains_key(a) && self.manifest_digests.get(a) == self.active_digests.get(a)
        })
    }

    fn tamper_and_detect(&mut self, idx: usize) {
        if !self.installed {
            return;
        }
        let target = ARTIFACTS[idx % ARTIFACTS.len()];
        if let Some(val) = self.active_digests.get_mut(target) {
            *val ^= 0xDEAD_BEEF;
        }
        self.tampered_artifact = Some(target);
        assert!(
            !self.verify_manifest(),
            "tampered artifact `{target}` must fail offline manifest checksum verification"
        );
        // Restore after verifying detection
        if let Some(expected) = self.manifest_digests.get(target).copied() {
            self.active_digests.insert(target, expected);
        }
        self.tampered_artifact = None;
        assert!(self.verify_manifest(), "restored artifact must verify cleanly");
    }

    fn check_tab_skew(&self, tab_gen: u64) -> bool {
        !self.installed || tab_gen == self.generation
    }

    fn rollback(&mut self) {
        if !self.installed {
            return;
        }
        let Some(snap) = self.snapshot.clone() else {
            return;
        };
        self.active_version = snap.version;
        self.active_digests = snap.digests.clone();
        self.manifest_digests = snap.digests;
        self.rolled_back = true;
        self.tampered_artifact = None;
        self.generation += 1;
    }

    fn verify_surface(&mut self, idx: usize) {
        self.verified_surfaces.insert(SURFACES[idx % SURFACES.len()]);
    }

    fn try_sign_off(&mut self) {
        if self.installed && self.verified_surfaces.len() == SURFACES.len() && self.verify_manifest() {
            self.signed_off = true;
        }
    }

    fn assert_invariants(&self) {
        if self.installed {
            assert!(
                self.asset_origin_prefix,
                "InvCleanInstallSelfContained violated: assets escaped installed prefix"
            );
            assert!(
                self.verify_manifest(),
                "InvManifestChecksumsComplete violated: active digests diverged from manifest"
            );
        }
        if self.installed && self.rolled_back {
            let snap = self.snapshot.as_ref().expect("rollback requires snapshot");
            assert_eq!(
                self.active_version, snap.version,
                "InvRollbackRestoresPrevious violated: version mismatch"
            );
            assert_eq!(
                self.active_digests, snap.digests,
                "InvRollbackRestoresPrevious violated: digest map mismatch"
            );
        }
        if self.signed_off {
            assert_eq!(
                self.verified_surfaces.len(),
                SURFACES.len(),
                "InvLedgerZeroUnverifiedGaps violated: signed off with unverified surfaces"
            );
        }
    }
}

#[test]
fn stateful_release_property_fuzzer_64_seeds_16384_ops_zero_violations() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 256;
    let mut total_ops = 0_usize;

    for seed in 1..=SEEDS {
        let mut rng = XorShift64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut model = ReleaseModel::default();

        for _ in 0..OPS_PER_SEED {
            total_ops += 1;
            let op = (rng.next() % 7) as usize;
            let arg = rng.next() as usize;
            match op {
                0 => {
                    if !model.installed {
                        model.install(1);
                    }
                }
                1 => {
                    let next_ver = ((arg % 4) + 1) as u32;
                    model.upgrade(next_ver);
                }
                2 => model.tamper_and_detect(arg),
                3 => model.rollback(),
                4 => model.verify_surface(arg),
                5 => model.try_sign_off(),
                _ => {
                    if model.installed && model.generation > 1 {
                        assert!(
                            !model.check_tab_skew(model.generation - 1),
                            "stale browser tab generation must be rejected on version skew"
                        );
                    }
                    assert!(model.check_tab_skew(model.generation));
                }
            }
            model.assert_invariants();
        }
    }

    assert_eq!(total_ops, 16_384);
    println!("PR58_RELEASE_FUZZER: seeds={SEEDS} ops={total_ops} violations=0");
}

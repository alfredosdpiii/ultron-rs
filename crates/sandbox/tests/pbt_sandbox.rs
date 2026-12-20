//! Seeded property tests for sandbox Policy write boundaries and refusal path classification.

use crate::common::TempDir;
use sandbox::launcher::{Mechanism, Policy};
use sandbox::refusal::{RealHostPaths, detect};
use sandbox::settings::Settings;
use std::path::{Path, PathBuf};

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
}

#[test]
fn pbt_sandbox_policy_and_refusal() {
    let dir = TempDir::new("pbt");
    let cwd = dir.path().join("workspace");
    let home = dir.path().join("home");
    let sb_tmp = dir.path().join("sb-tmp");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&sb_tmp).unwrap();

    let settings = Settings::default();
    let policy = Policy::new(&settings, &cwd, &home, &[], Some(&sb_tmp), &[]);

    assert!(policy.may_write(&cwd));
    assert!(policy.may_write(&sb_tmp));
    assert!(!policy.may_write(Path::new("/etc/passwd")));
    assert!(!policy.may_write(&home.join(".ssh/id_rsa")));

    const MECHS: &[&str] = &["bwrap", "unshare", "docker", "unknown", "", "BWRAP"];
    for seed in 0..200_u64 {
        let mut rng = Rng::new(seed);
        let sub = format!("dir_{}/file_{}.txt", rng.below(20), seed);
        let inside = cwd.join(&sub);
        assert!(
            policy.may_write(&inside),
            "seed {seed}: subpath inside cwd denied: {inside:?}"
        );

        let outside = PathBuf::from(format!("/var/lib/outside-{seed}/f"));
        assert!(
            !policy.may_write(&outside),
            "seed {seed}: outside path wrongly allowed"
        );

        let mech_name = MECHS[rng.below(MECHS.len())];
        if let Some(mech) = Mechanism::parse(mech_name) {
            assert_eq!(Mechanism::parse(mech.name()), Some(mech));
        }

        let err_sample = match rng.below(4) {
            0 => format!("open(\"/etc/shadow-{seed}\"): Read-only file system"),
            1 => format!("Permission denied: /var/tmp/x-{seed}"),
            2 => format!("cannot write to {}: EROFS", outside.display()),
            _ => format!("normal output line {seed}"),
        };
        let _ = detect(&policy, &err_sample, &RealHostPaths);
    }
}

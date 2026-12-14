//! Seeded property tests for sandbox Policy write boundaries and refusal path classification.

use std::path::PathBuf;

use sandbox::launcher::{Mechanism, Policy};
use sandbox::refusal::{RealHostPaths, detect};
use sandbox::settings::Settings;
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
fn pbt_sandbox_policy_and_refusal() {
    let dir = tempdir().unwrap();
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
    assert!(!policy.may_write(std::path::Path::new("/etc/passwd")));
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
        assert!(!policy.may_write(&outside), "seed {seed}: outside path wrongly allowed");

        let m_name = MECHS[rng.below(MECHS.len())];
        if let Some(m) = Mechanism::parse(m_name) {
            assert_eq!(Mechanism::parse(m.name()), Some(m));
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

pub mod fuzzer;
pub mod golden_vectors;
pub mod loopback_integration;

use roam_data::things::text::{TextBenchConfig, run_text_bench};
use std::path::PathBuf;
use tempfile::TempDir;

pub fn test_temp_root() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

pub fn make_temp_dir() -> TempDir {
    TempDir::new_in(test_temp_root()).expect("tempdir in CARGO_TARGET_TMPDIR")
}

#[test]
fn text_engine_100k_1000_ops_convergence() {
    let report = run_text_bench(TextBenchConfig {
        iterations: 1,
        cap_ms: None,
        ..TextBenchConfig::default()
    })
    .expect("100 KiB 1,000-op convergence bench");
    assert!(report.doc_bytes >= 100 * 1024);
    assert_eq!(report.ops, 1_000);
    assert_eq!(report.anchors, 200);
    assert_eq!(report.live_resolved, 200);
    assert!(report.gate_pass);
}

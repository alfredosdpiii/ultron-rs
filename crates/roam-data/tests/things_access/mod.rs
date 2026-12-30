pub mod fuzzer;
pub mod golden_vectors;
pub mod world_elevations;

use std::path::PathBuf;
use tempfile::TempDir;

pub fn test_temp_root() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

pub fn make_temp_dir() -> TempDir {
    TempDir::new_in(test_temp_root()).expect("tempdir in CARGO_TARGET_TMPDIR")
}

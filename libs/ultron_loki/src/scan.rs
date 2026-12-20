//! Minimal `.loki/` policy installation (`install_minimal`).

use crate::CheckError;
use std::path::Path;

const MINIMAL_CONFIG: &str = "{\n  \"packs\": [\"core\"]\n}\n";

pub fn init_error_line(error: &CheckError) -> String {
    format!("loki: {}", error.describe())
}

pub fn install_minimal_files(target: &str, force: bool) -> Result<(), CheckError> {
    let root = Path::new(target);
    if !root.is_dir() {
        return Err(CheckError::Value(format!(
            "target directory does not exist: {target}"
        )));
    }

    let loki_dir = root.join(".loki");
    let config_path = loki_dir.join("loki.json");
    if config_path.exists() && !force {
        return Ok(());
    }

    std::fs::create_dir_all(&loki_dir)
        .map_err(|err| CheckError::os(&err, loki_dir.to_str()))?;
    std::fs::write(&config_path, MINIMAL_CONFIG.as_bytes())
        .map_err(|err| CheckError::os(&err, config_path.to_str()))?;
    Ok(())
}

pub fn install_minimal(target: &str, force: bool) -> Result<(), CheckError> {
    install_minimal_files(target, force)
}

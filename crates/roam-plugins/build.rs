#[path = "src/scanner.rs"]
mod scanner;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let Some(manifest_dir) = env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from) else {
        eprintln!("CARGO_MANIFEST_DIR is not set");
        return ExitCode::FAILURE;
    };
    let Some(out_dir) = env::var_os("OUT_DIR").map(PathBuf::from) else {
        eprintln!("OUT_DIR is not set");
        return ExitCode::FAILURE;
    };
    let builtin_dir = manifest_dir.join("src").join("builtin");
    let out_file = out_dir.join("builtin_registry.rs");
    match scanner::generate_runtime_registry(&builtin_dir, &out_file, "src/builtin") {
        Ok(directives) => {
            for line in directives {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("failed to generate builtin plugin registry: {err}");
            ExitCode::FAILURE
        }
    }
}

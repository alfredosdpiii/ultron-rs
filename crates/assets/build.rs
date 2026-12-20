//! Generates `$OUT_DIR/assets.rs` embedding the Python runtime, skills, docs, and changelog
//! from `repo/packages/coding-agent`, hashing paths, modes, and bytes with `ultron_hash::Sha256`.

use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use ultron_hash::Sha256;

type Keep = fn(&str) -> bool;

const TREES: &[(&str, Keep)] = &[
    ("docs", |_| true),
    ("skills", |_| true),
    ("src/ultron/rlm", |name| {
        name.ends_with(".py") || name == "secret-patterns.json"
    }),
];
const SINGLE_FILES: &[&str] = &["CHANGELOG.md"];

fn walk(dir: &Path, keep: Keep, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("read {}: {err}", dir.display()))
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    entries.sort();

    for path in entries {
        let name = path.file_name().expect("file name").to_string_lossy();
        if name.starts_with('.') || name == "__pycache__" || name.ends_with(".pyc") {
            continue;
        }
        let meta = std::fs::symlink_metadata(&path).expect("symlink_metadata");
        if meta.is_dir() {
            if keep("") {
                walk(&path, keep, out);
            }
        } else if meta.is_file() && keep(&name) {
            out.push(path);
        } else if meta.file_type().is_symlink() {
            panic!("asset {} is a symlink; embed real files only", path.display());
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let package = manifest
        .join("../../../repo/packages/coding-agent")
        .canonicalize()
        .expect("repo/packages/coding-agent directory");

    let mut files = Vec::new();
    for (tree, keep) in TREES {
        let dir = package.join(tree);
        println!("cargo:rerun-if-changed={}", dir.display());
        walk(&dir, *keep, &mut files);
    }
    for file in SINGLE_FILES {
        let path = package.join(file);
        println!("cargo:rerun-if-changed={}", path.display());
        files.push(path);
    }

    let mut hash = Sha256::new();
    let mut code = String::from("pub const FILES: &[Asset] = &[\n");
    for path in &files {
        let relative = path
            .strip_prefix(&package)
            .expect("relative path")
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = std::fs::read(path).expect("read asset");
        let perm = std::fs::metadata(path).expect("metadata").permissions().mode();
        let mode: u32 = if perm & 0o111 != 0 { 0o755 } else { 0o644 };

        hash.update(relative.as_bytes());
        hash.update(&mode.to_le_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);

        let abs = path.display().to_string();
        let _ = writeln!(
            code,
            "    Asset {{ path: {relative:?}, mode: {mode:#o}, bytes: include_bytes!({abs:?}) }},"
        );
    }
    code.push_str("];\n");

    let digest = ultron_hash::hex(&hash.finalize());
    let _ = writeln!(code, "pub const HASH: &str = {digest:?};");

    let checkout = match std::env::var("PROFILE").as_deref() {
        Ok("debug") => format!("Some({:?})", package.display().to_string()),
        _ => "None".to_string(),
    };
    let _ = writeln!(code, "pub const CHECKOUT: Option<&str> = {checkout};");

    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("assets.rs");
    std::fs::write(out, code).expect("write assets.rs");
}

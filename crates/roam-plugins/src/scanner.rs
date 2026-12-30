use std::fmt;
use std::fs;
use std::path::Path;

const MAX_SLUG_LEN: usize = 100;
const RESERVED_SLUGS: [&str; 4] = ["pi", "__proto__", "constructor", "prototype"];

#[derive(Debug)]
pub enum ScannerError {
    Io { path: String, source: std::io::Error },
    InvalidSlug { slug: String, reason: &'static str },
}

impl fmt::Display for ScannerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "io error at {path}: {source}"),
            Self::InvalidSlug { slug, reason } => {
                write!(f, "invalid builtin plugin directory {slug:?}: {reason}")
            }
        }
    }
}

impl std::error::Error for ScannerError {}

pub fn validate_slug(slug: &str) -> Result<(), ScannerError> {
    if slug.is_empty() || slug.len() > MAX_SLUG_LEN {
        return Err(ScannerError::InvalidSlug {
            slug: slug.to_owned(),
            reason: "slug must be 1..=100 bytes",
        });
    }
    if RESERVED_SLUGS.contains(&slug) {
        return Err(ScannerError::InvalidSlug {
            slug: slug.to_owned(),
            reason: "slug is reserved",
        });
    }
    let bytes = slug.as_bytes();
    let valid_start = bytes.first().is_some_and(u8::is_ascii_lowercase);
    let valid_end = !bytes.ends_with(b"-");
    let no_double_dash = !bytes.windows(2).any(|w| w == b"--");
    let valid_chars = bytes
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !(valid_start && valid_end && no_double_dash && valid_chars) {
        return Err(ScannerError::InvalidSlug {
            slug: slug.to_owned(),
            reason: "slug must be lowercase kebab-case starting with an ASCII letter",
        });
    }
    Ok(())
}

pub fn scan_builtin_slugs(builtin_dir: &Path) -> Result<Vec<String>, ScannerError> {
    if !builtin_dir.is_dir() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(builtin_dir).map_err(|source| ScannerError::Io {
        path: builtin_dir.display().to_string(),
        source,
    })?;
    let mut slugs = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| ScannerError::Io {
            path: builtin_dir.display().to_string(),
            source,
        })?;
        let path = entry.path();
        if !path.is_dir() || !path.join("plugin.rs").is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(ScannerError::InvalidSlug {
                slug: entry.file_name().to_string_lossy().into_owned(),
                reason: "plugin directory name must be valid UTF-8",
            });
        };
        validate_slug(&name)?;
        slugs.push(name);
    }
    slugs.sort();
    Ok(slugs)
}

pub fn render_registry_source(slugs: &[String], builtin_dir: &Path) -> String {
    let mut out = String::new();
    for slug in slugs {
        let ident = slug.replace('-', "_");
        let plugin_path = builtin_dir.join(slug).join("plugin.rs");
        let path_str = plugin_path.to_string_lossy();
        out.push_str(&format!("#[path = {path_str:?}]\nmod builtin_plugin_{ident};\n"));
    }
    out.push_str("\npub const BUILTIN_PLUGIN_SLUGS: &[&str] = &[\n");
    for slug in slugs {
        out.push_str(&format!("    {slug:?},\n"));
    }
    out.push_str("];\n\npub fn builtin_descriptors() -> Vec<BuiltinPluginDescriptor> {\n    vec![\n");
    for slug in slugs {
        let ident = slug.replace('-', "_");
        out.push_str(&format!("        builtin_plugin_{ident}::descriptor(),\n"));
    }
    out.push_str("    ]\n}\n");
    out
}

pub fn rerun_directives(slugs: &[String], rel_dir: &str) -> Vec<String> {
    let mut lines = Vec::with_capacity(1 + slugs.len() * 2);
    lines.push(format!("cargo:rerun-if-changed={rel_dir}"));
    for slug in slugs {
        lines.push(format!("cargo:rerun-if-changed={rel_dir}/{slug}"));
        lines.push(format!("cargo:rerun-if-changed={rel_dir}/{slug}/plugin.rs"));
    }
    lines
}

pub fn generate_registry(builtin_dir: &Path, out_file: &Path, rel_dir: &str) -> Result<Vec<String>, ScannerError> {
    let slugs = scan_builtin_slugs(builtin_dir)?;
    let source = render_registry_source(&slugs, builtin_dir);
    fs::write(out_file, source).map_err(|source| ScannerError::Io {
        path: out_file.display().to_string(),
        source,
    })?;
    Ok(rerun_directives(&slugs, rel_dir))
}

pub fn render_runtime_factories(slugs: &[String]) -> String {
    let mut out =
        String::from("\npub fn builtin_plugin_entries() -> Vec<crate::runtime::BuiltinPluginEntry> {\n    vec![\n");
    for slug in slugs {
        let ident = slug.replace('-', "_");
        out.push_str(&format!(
            "        crate::runtime::BuiltinPluginEntry {{\n\
             \x20           descriptor: builtin_plugin_{ident}::descriptor(),\n\
             \x20           server_facet: builtin_plugin_{ident}::server_facet,\n\
             \x20           worker_facet: builtin_plugin_{ident}::worker_facet,\n\
             \x20       }},\n"
        ));
    }
    out.push_str(
        "    ]\n}\n\n\
         pub fn builtin_server_facets() -> Vec<Box<dyn crate::runtime::BuiltInServerRuntimeFacet>> {\n\
         \x20   builtin_plugin_entries()\n\
         \x20       .into_iter()\n\
         \x20       .filter_map(|entry| (entry.server_facet)())\n\
         \x20       .collect()\n\
         }\n\n\
         pub fn builtin_worker_facets() -> Vec<Box<dyn crate::runtime::BuiltInWorkerRuntimeFacet>> {\n\
         \x20   builtin_plugin_entries()\n\
         \x20       .into_iter()\n\
         \x20       .filter_map(|entry| (entry.worker_facet)())\n\
         \x20       .collect()\n\
         }\n",
    );
    out
}

pub fn generate_runtime_registry(
    builtin_dir: &Path,
    out_file: &Path,
    rel_dir: &str,
) -> Result<Vec<String>, ScannerError> {
    let directives = generate_registry(builtin_dir, out_file, rel_dir)?;
    let slugs = scan_builtin_slugs(builtin_dir)?;
    let mut source = fs::read_to_string(out_file).map_err(|source| ScannerError::Io {
        path: out_file.display().to_string(),
        source,
    })?;
    source.push_str(&render_runtime_factories(&slugs));
    fs::write(out_file, source).map_err(|source| ScannerError::Io {
        path: out_file.display().to_string(),
        source,
    })?;
    Ok(directives)
}

//! Offline third-party v1 plugin scaffold (`ultron-roam plugin new`).

use crate::paths::PathEnv;
use crate::plugin::check::{MANIFEST_FILE, PACKAGE_FILE, is_reserved_plugin_name};
use roam_core::PluginId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::str::FromStr;

pub const TRUSTED_CODE_WARNING: &str =
    "Third-party JS/TS plugins run as trusted local Node code; only load folders you trust.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScaffoldReport {
    pub ok: bool,
    pub name: String,
    pub dir: PathBuf,
    pub files: Vec<String>,
    pub warning: String,
}

#[derive(Clone, Debug)]
pub struct ScaffoldArgs {
    pub dir: PathBuf,
    pub name: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub roam_version: String,
}

pub fn scaffold_plugin_dir(args: &ScaffoldArgs, env: &PathEnv) -> Result<ScaffoldReport, String> {
    let abs_dir = if args.dir.is_absolute() {
        args.dir.clone()
    } else {
        std::env::current_dir()
            .map_err(|err| format!("cannot resolve working directory: {err}"))?
            .join(&args.dir)
    };

    ensure_outside_forbidden_roots(&abs_dir, env)?;

    let plugin_name = match &args.name {
        Some(explicit) => explicit.clone(),
        None => infer_plugin_name(&abs_dir)?,
    };
    if is_reserved_plugin_name(&plugin_name) {
        return Err(format!(
            "reserved-namespace: third-party plugin name \"{plugin_name}\" cannot use reserved `pi.*` namespace"
        ));
    }
    PluginId::from_str(&plugin_name)
        .map_err(|err| format!("invalid plugin name \"{plugin_name}\" (expected <vendor>.<name>): {err}"))?;

    if abs_dir.join(MANIFEST_FILE).exists() || abs_dir.join(PACKAGE_FILE).exists() {
        return Err(format!(
            "target directory {} already contains plugin.json or package.json",
            abs_dir.display()
        ));
    }

    std::fs::create_dir_all(&abs_dir).map_err(|err| format!("failed to create {}: {err}", abs_dir.display()))?;

    let title = args.title.clone().unwrap_or_else(|| plugin_name.clone());
    let description = args
        .description
        .clone()
        .unwrap_or_else(|| format!("Third-party v1 Roam plugin ({plugin_name})"));

    let files = build_template_files(&plugin_name, &title, &description, &args.roam_version)?;
    let mut written = Vec::with_capacity(files.len());
    for (rel, content) in files {
        let full = abs_dir.join(rel);
        std::fs::write(&full, content).map_err(|err| format!("failed to write {}: {err}", full.display()))?;
        written.push(rel.to_owned());
    }

    Ok(ScaffoldReport {
        ok: true,
        name: plugin_name,
        dir: abs_dir,
        files: written,
        warning: TRUSTED_CODE_WARNING.to_owned(),
    })
}

fn ensure_outside_forbidden_roots(abs_dir: &Path, env: &PathEnv) -> Result<(), String> {
    for ancestor in abs_dir.ancestors() {
        if ancestor.join(MANIFEST_FILE).is_file() {
            return Err(format!(
                "refusing to scaffold inside existing plugin root {}",
                ancestor.display()
            ));
        }
        if ancestor.join(".git").exists()
            && (ancestor.join("packages/roam-sdk").is_dir() || ancestor.join("Cargo.toml").is_file())
        {
            return Err(format!(
                "refusing to scaffold third-party plugin inside repository root {}; pick a folder outside repo roots",
                ancestor.display()
            ));
        }
    }
    if let Ok(resolved) = crate::paths::resolve_instance_paths(&crate::paths::InstanceSelector::Default, env) {
        for root in &resolved.plugin_roots {
            if abs_dir.starts_with(root) {
                return Err(format!(
                    "refusing to scaffold inside Roam plugin root {}",
                    root.display()
                ));
            }
        }
    }
    Ok(())
}

fn infer_plugin_name(abs_dir: &Path) -> Result<String, String> {
    let leaf = abs_dir
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "cannot infer plugin name from target path; pass --name <vendor>.<plugin>".to_owned())?;
    let slug: String = leaf
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        return Err("cannot infer plugin name from target path; pass --name <vendor>.<plugin>".to_owned());
    }
    Ok(format!("acme.{trimmed}"))
}

fn build_template_files(
    name: &str,
    title: &str,
    description: &str,
    roam_version: &str,
) -> Result<Vec<(&'static str, String)>, String> {
    let plugin_json = serde_json::to_string_pretty(&json!({
        "name": name,
        "version": "0.1.0",
        "title": title,
        "description": description,
        "icon": null,
        "requires": [],
        "default": "on",
        "facets": ["server", "worker", "web"]
    }))
    .map_err(|err| format!("failed to format plugin.json: {err}"))?;

    let pkg_name = name.replace('.', "-");
    let package_json = serde_json::to_string_pretty(&json!({
        "name": pkg_name,
        "version": "0.1.0",
        "private": true,
        "type": "module",
        "exports": {
            ".": "./plugin.mjs",
            "./server": "./server.mjs",
            "./worker": "./worker.mjs",
            "./web": "./web.mjs"
        },
        "peerDependencies": {
            "@earendil-works/pi-roam": format!("={roam_version}"),
            "react": "=19.1.0",
            "react-dom": "=19.1.0"
        },
        "dependencies": {}
    }))
    .map_err(|err| format!("failed to format package.json: {err}"))?;

    let plugin_mjs = concat!(
        "import { SUBPATH } from \"@earendil-works/pi-roam/v1\";\n",
        "import { registerServer } from \"./server.mjs\";\n",
        "import { registerWorker } from \"./worker.mjs\";\n\n",
        "export const sdkSubpath = SUBPATH;\n\n",
        "export function register(api) {\n",
        "  registerServer(api);\n",
        "  registerWorker(api);\n",
        "}\n"
    )
    .to_owned();

    let server_mjs = concat!(
        "import { SUBPATH } from \"@earendil-works/pi-roam/v1/server\";\n\n",
        "export const serverSubpath = SUBPATH;\n\n",
        "export function registerServer(api) {\n",
        "  api.registerAction(\"increment\", async (payload, ctx) => {\n",
        "    const delta = typeof payload?.delta === \"number\" ? payload.delta : 1;\n",
        "    const prev = Number((await ctx.read(\"count\")) ?? 0);\n",
        "    const next = prev + delta;\n",
        "    await ctx.call(\"set\", { key: \"count\", value: next });\n",
        "    const summary = await ctx.invokeOffer(\"summarize\", { count: next });\n",
        "    return { count: next, summary };\n",
        "  });\n",
        "}\n"
    )
    .to_owned();

    let worker_mjs = concat!(
        "import { SUBPATH } from \"@earendil-works/pi-roam/v1/worker\";\n\n",
        "export const workerSubpath = SUBPATH;\n\n",
        "export function registerWorker(api) {\n",
        "  api.registerOffer(\"summarize\", async (payload) => {\n",
        "    const count = typeof payload?.count === \"number\" ? payload.count : 0;\n",
        "    return { label: `count=${count}`, count };\n",
        "  });\n",
        "}\n"
    )
    .to_owned();

    let web_mjs = format!(
        "import {{ SUBPATH }} from \"@earendil-works/pi-roam/v1/web\";\n\n\
export const webSubpath = SUBPATH;\n\n\
export function renderView(state, revision) {{\n  \
const count = Number(state.count ?? 0);\n  \
return `<section data-plugin=\"{name}\" data-revision=\"${{revision}}\"><h1>{title}</h1><p data-testid=\"count\">${{count}}</p></section>`;\n\
}}\n"
    );

    let readme =
        format!("# {title} (`{name}`)\n\n{description}\n\n## Commands\n\n- `ultron-roam plugin check . --json`\n");

    Ok(vec![
        (MANIFEST_FILE, format!("{plugin_json}\n")),
        (PACKAGE_FILE, format!("{package_json}\n")),
        ("plugin.mjs", plugin_mjs),
        ("server.mjs", server_mjs),
        ("worker.mjs", worker_mjs),
        ("web.mjs", web_mjs),
        ("README.md", readme),
    ])
}

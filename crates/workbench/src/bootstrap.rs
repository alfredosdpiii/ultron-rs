//! Zero-config hermetic mock & capture bootstrapper: inspects any repo to generate `.ultron/workbench-capture.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::capture::{CaptureConfig, RouteCaptureTarget, save_capture_config};
use crate::model::Error;
use crate::walk::walk_dir;

/// Auto-detects mocked `.env` values, dev server command, and frontend routes for `repo_root`,
/// writing `.ultron/workbench-capture.json` if not already customized.
pub fn bootstrap_capture_config(repo_root: &Path) -> Result<CaptureConfig, Error> {
    let mock_env = build_mock_env(repo_root);
    let (start_command, base_url) = detect_dev_server(repo_root);
    let routes = discover_frontend_routes(repo_root);

    let cfg = CaptureConfig {
        mock_env,
        start_command,
        base_url,
        routes,
        cli_commands: Vec::new(),
    };
    save_capture_config(repo_root, &cfg)?;
    Ok(cfg)
}

fn build_mock_env(repo_root: &Path) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert("NODE_ENV".to_string(), "development".to_string());
    env.insert("ULTRON_MOCK_MODE".to_string(), "1".to_string());

    for candidate in [".env.example", ".env.sample", ".env.template"] {
        let Ok(text) = fs::read_to_string(repo_root.join(candidate)) else {
            continue;
        };
        for line in text.lines() {
            if let Some((key, val)) = parse_mock_env_line(line) {
                env.insert(key, val);
            }
        }
    }
    env
}

fn parse_mock_env_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (key, val) = trimmed.split_once('=')?;
    let k = key.trim();
    let v = val.trim().trim_matches('"').trim_matches('\'');
    let mocked = if v.is_empty() || v.contains("changeme") || v.contains("your_") {
        mock_value_for_key(k)
    } else {
        v.to_string()
    };
    Some((k.to_string(), mocked))
}

fn mock_value_for_key(key: &str) -> String {
    let upper = key.to_ascii_uppercase();
    if upper.contains("URL") || upper.contains("ORIGIN") {
        "http://localhost:5173".to_string()
    } else if upper.contains("PORT") {
        "5173".to_string()
    } else if upper.contains("EMAIL") {
        "demo@ultron.local".to_string()
    } else if upper.contains("BOOL") || upper.starts_with("ENABLE_") || upper.starts_with("FEATURE_") {
        "true".to_string()
    } else {
        "ultron-mock-value".to_string()
    }
}

fn detect_dev_server(repo_root: &Path) -> (Option<String>, Option<String>) {
    let Ok(pkg_text) = fs::read_to_string(repo_root.join("package.json")) else {
        return (None, None);
    };
    let Ok(pkg) = ultron_json::parse(&pkg_text) else {
        return (None, None);
    };
    let dev_script = pkg
        .get("scripts")
        .and_then(|s| s.get("dev"))
        .and_then(|d| d.as_str())
        .unwrap_or("");
    let runner = if repo_root.join("bun.lock").exists() || repo_root.join("bun.lockb").exists() {
        "bun run dev"
    } else if repo_root.join("pnpm-lock.yaml").exists() {
        "pnpm dev"
    } else {
        "npm run dev"
    };
    if dev_script.contains("next") {
        (Some(runner.to_string()), Some("http://localhost:3000".to_string()))
    } else if dev_script.contains("vite") || repo_root.join("vite.config.ts").exists() {
        (
            Some(format!("{runner} -- --port 5173 --strictPort")),
            Some("http://localhost:5173".to_string()),
        )
    } else if !dev_script.is_empty() {
        (Some(runner.to_string()), Some("http://localhost:3000".to_string()))
    } else {
        (None, None)
    }
}

fn discover_frontend_routes(repo_root: &Path) -> Vec<RouteCaptureTarget> {
    let mut seen_paths = BTreeSet::new();
    let mut routes = Vec::new();
    seen_paths.insert("/".to_string());
    routes.push(RouteCaptureTarget {
        name: "home".to_string(),
        path: "/".to_string(),
        component_id: Some("component.pages".to_string()),
    });

    for router_rel in ["src/router.tsx", "src/App.tsx", "src/routes.tsx"] {
        scan_router_file(&repo_root.join(router_rel), &mut seen_paths, &mut routes);
    }

    let pages_dir = repo_root.join("src/pages");
    if pages_dir.is_dir() {
        scan_pages_dir(&pages_dir, &mut seen_paths, &mut routes);
    }

    routes.truncate(24);
    routes
}

fn scan_router_file(
    router_path: &Path,
    seen_paths: &mut BTreeSet<String>,
    routes: &mut Vec<RouteCaptureTarget>,
) {
    let Ok(text) = fs::read_to_string(router_path) else {
        return;
    };
    for line in text.lines() {
        let Some(route_path) = extract_route_path_from_line(line) else {
            continue;
        };
        if route_path.contains(':') || route_path.contains('*') || !seen_paths.insert(route_path.clone()) {
            continue;
        }
        let name = route_path.trim_start_matches('/').replace('/', "-");
        routes.push(RouteCaptureTarget {
            name: if name.is_empty() { "home".to_string() } else { name },
            path: route_path,
            component_id: Some("component.pages".to_string()),
        });
    }
}

fn scan_pages_dir(
    pages_dir: &Path,
    seen_paths: &mut BTreeSet<String>,
    routes: &mut Vec<RouteCaptureTarget>,
) {
    let entries = walk_dir(pages_dir, |path, is_dir| within_max_depth(pages_dir, path, is_dir, 2));
    for entry in entries {
        if !entry.is_file() {
            continue;
        }
        let Some(stem) = entry.path().file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if matches!(stem, "index" | "root-redirect" | "not-found" | "404") || stem.starts_with('[') {
            continue;
        }
        let route_path = format!("/{stem}");
        if seen_paths.insert(route_path.clone()) {
            routes.push(RouteCaptureTarget {
                name: stem.to_string(),
                path: route_path,
                component_id: Some("component.pages".to_string()),
            });
        }
    }
}

fn within_max_depth(root: &Path, path: &Path, is_dir: bool, max_depth: usize) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    let depth = rel.components().count();
    if is_dir { depth < max_depth } else { depth <= max_depth }
}

fn extract_route_path_from_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.contains("path:") && !trimmed.contains("path=") {
        return None;
    }
    for quote in ['"', '\''] {
        let Some(start) = trimmed.find(quote) else {
            continue;
        };
        let rest = &trimmed[start + 1..];
        let Some(end) = rest.find(quote) else {
            continue;
        };
        let candidate = &rest[..end];
        if candidate.starts_with('/') && candidate.len() > 1 {
            return Some(candidate.to_string());
        }
    }
    None
}

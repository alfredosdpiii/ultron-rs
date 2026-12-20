//! Cross-stack action linker: connects frontend pages, backend controllers/routes, and mocked UI screenshots.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::discover::{DiscoveredComponent, DiscoveredFile};
use crate::model::{
    ArchLayer, CaptureMode, CrossFunctionEdge, FlowStep, OverlayEntry, OverlayKind, Provenance,
};
use crate::walk::walk_dir;

struct ScreenshotAsset {
    title: String,
    abs_path: String,
    tokens: Vec<String>,
}

/// Discovers existing screenshots in the repo and links them to matching frontend AND backend components,
/// along with cross-stack action flows (`UI Page -> API Route -> Backend Handler`).
pub fn link_actions_and_screenshots(
    repo_root: &Path,
    components: &BTreeMap<String, DiscoveredComponent>,
    files: &[DiscoveredFile],
    raw_edges: &mut BTreeMap<(String, String), BTreeSet<String>>,
    overlays: &mut Vec<OverlayEntry>,
    cross_function_edges: &mut Vec<CrossFunctionEdge>,
) {
    let screenshots = find_repo_screenshots(repo_root);
    let backend_files: Vec<&DiscoveredFile> =
        files.iter().filter(|f| is_backend_file(f, components)).collect();
    let frontend_files: Vec<&DiscoveredFile> =
        files.iter().filter(|f| is_frontend_file(f, components)).collect();

    link_stack_edges(
        &frontend_files,
        &backend_files,
        raw_edges,
        cross_function_edges,
    );

    for shot in &screenshots {
        let matched_front = best_matching_file(&frontend_files, &shot.tokens);
        let matched_backs = matching_files_per_component(&backend_files, &shot.tokens);
        let primary_back = matched_backs.first().copied();

        let mut flow_steps = Vec::new();
        if let Some(front) = matched_front {
            flow_steps.push(ui_flow_step(front));
        }
        if let Some(back) = primary_back {
            flow_steps.push(backend_flow_step(back));
        }

        if let Some(front) = matched_front {
            overlays.push(OverlayEntry {
                id: format!("screen:ui:{}:{}", front.component_id, sanitize(&shot.title)),
                component_id: front.component_id.clone(),
                symbol_id: Some(front.rel_path.clone()),
                blob_sha: front.blob_sha.clone(),
                kind: OverlayKind::UiScreenshot,
                provenance: Provenance::Heuristic,
                capture_mode: Some(CaptureMode::UiPreview),
                stubbed_deps: vec!["matched from repo screenshot archive".to_string()],
                title: shot.title.clone(),
                route_or_command: front.rel_path.clone(),
                asset_path: Some(shot.abs_path.clone()),
                bboxes: Vec::new(),
                flow_steps,
                cli_flags: Vec::new(),
                stale: false,
            });
        }

        for back in matched_backs {
            let mut back_steps = Vec::new();
            if let Some(front) = matched_front {
                back_steps.push(ui_flow_step(front));
            }
            back_steps.push(backend_flow_step(back));

            overlays.push(OverlayEntry {
                id: format!("screen:be:{}:{}", back.component_id, sanitize(&shot.title)),
                component_id: back.component_id.clone(),
                symbol_id: Some(back.rel_path.clone()),
                blob_sha: back.blob_sha.clone(),
                kind: OverlayKind::UiScreenshot,
                provenance: Provenance::Heuristic,
                capture_mode: Some(CaptureMode::UiPreview),
                stubbed_deps: vec!["matched by domain token to backend module".to_string()],
                title: format!("{} (UI Preview)", shot.title),
                route_or_command: back.rel_path.clone(),
                asset_path: Some(shot.abs_path.clone()),
                bboxes: Vec::new(),
                flow_steps: back_steps,
                cli_flags: Vec::new(),
                stale: false,
            });
        }
    }

    generate_fallback_representations(repo_root, components, raw_edges, overlays);
}

fn ui_flow_step(front: &DiscoveredFile) -> FlowStep {
    FlowStep {
        kind: "ui".to_string(),
        label: basename(&front.rel_path).to_string(),
        file: front.rel_path.clone(),
        line: 1,
    }
}

fn backend_flow_step(back: &DiscoveredFile) -> FlowStep {
    let fn_sym = back.symbols.iter().find(|s| s.kind == "function");
    let action_sym = fn_sym.map_or("handler", |s| s.name.as_str());
    let action_line = fn_sym.map_or(1, |s| s.line);
    FlowStep {
        kind: "backend".to_string(),
        label: format!("{}::{action_sym}", basename(&back.rel_path)),
        file: back.rel_path.clone(),
        line: action_line,
    }
}

fn matching_files_per_component<'a>(
    files: &[&'a DiscoveredFile],
    shot_tokens: &[String],
) -> Vec<&'a DiscoveredFile> {
    let mut best_by_comp: BTreeMap<&str, (&'a DiscoveredFile, usize)> = BTreeMap::new();
    for file in files {
        let file_tokens = semantic_tokens(&file.rel_path);
        let score = shot_tokens
            .iter()
            .filter(|st| file_tokens.iter().any(|ft| ft == *st))
            .count();
        if score == 0 {
            continue;
        }
        best_by_comp
            .entry(file.component_id.as_str())
            .and_modify(|existing| {
                if score > existing.1 {
                    *existing = (*file, score);
                }
            })
            .or_insert((*file, score));
    }
    best_by_comp.into_values().map(|(file, _)| file).collect()
}

fn generate_fallback_representations(
    repo_root: &Path,
    components: &BTreeMap<String, DiscoveredComponent>,
    raw_edges: &BTreeMap<(String, String), BTreeSet<String>>,
    overlays: &mut Vec<OverlayEntry>,
) {
    let has_overlay: BTreeSet<String> = overlays.iter().map(|ov| ov.component_id.clone()).collect();
    let svg_dir = repo_root.join(".ultron/overlays/generated");
    let _ = std::fs::create_dir_all(&svg_dir);

    for comp in components.values() {
        if comp.file_paths.is_empty() || has_overlay.contains(&comp.id) {
            continue;
        }
        let callers: Vec<&str> = raw_edges
            .keys()
            .filter(|(_, dst)| dst == &comp.id)
            .filter_map(|(src, _)| components.get(src).map(|c| c.name.as_str()))
            .take(3)
            .collect();

        let callees: Vec<&str> = raw_edges
            .keys()
            .filter(|(src, _)| src == &comp.id)
            .filter_map(|(_, dst)| components.get(dst).map(|c| c.name.as_str()))
            .take(3)
            .collect();

        let fns: Vec<&str> = comp
            .symbols
            .iter()
            .filter(|s| s.kind == "function" || s.kind == "method")
            .map(|s| s.name.as_str())
            .take(6)
            .collect();

        let svg = render_component_blueprint_svg(comp, &callers, &callees, &fns);
        let svg_path = svg_dir.join(format!("{}.svg", sanitize(&comp.id)));
        if jsrt::fs::atomic_write(&svg_path, svg.as_bytes()).is_err() {
            continue;
        }
        let flow_steps: Vec<FlowStep> = comp
            .symbols
            .iter()
            .filter(|s| s.kind == "function" || s.kind == "method")
            .take(4)
            .map(|sym| FlowStep {
                kind: if comp.layer == ArchLayer::Ui {
                    "ui".to_string()
                } else {
                    "backend".to_string()
                },
                label: format!("{}()", sym.name),
                file: sym.file.clone(),
                line: sym.line,
            })
            .collect();
        overlays.push(OverlayEntry {
            id: format!("blueprint:{}", comp.id),
            component_id: comp.id.clone(),
            symbol_id: comp.file_paths.first().cloned(),
            blob_sha: String::new(),
            kind: OverlayKind::BlueprintSvg,
            provenance: Provenance::Resolved,
            capture_mode: None,
            stubbed_deps: Vec::new(),
            title: format!("{} ({})", comp.name, comp.layer.label()),
            route_or_command: comp.root_path.clone(),
            asset_path: Some(svg_path.to_string_lossy().into_owned()),
            bboxes: Vec::new(),
            flow_steps,
            cli_flags: Vec::new(),
            stale: false,
        });
    }
}

fn render_component_blueprint_svg(
    comp: &DiscoveredComponent,
    callers: &[&str],
    callees: &[&str],
    fns: &[&str],
) -> String {
    let caller_line = if callers.is_empty() {
        "Entrypoint / External".to_string()
    } else {
        callers.join(", ")
    };
    let callee_line = if callees.is_empty() {
        "Leaf / Storage".to_string()
    } else {
        callees.join(", ")
    };
    let mut fn_rows = String::new();
    for (idx, name) in fns.iter().enumerate() {
        let y = 136 + (idx * 20);
        let escaped = xml_escape(name);
        fn_rows.push_str(&format!(
            concat!(
                r##"<text x="36" y="{y}" fill="#9ec2ff" "##,
                r##"font-family="monospace" font-size="11">fn {escaped}()</text>"##,
            ),
            y = y,
            escaped = escaped,
        ));
    }
    if fns.is_empty() {
        fn_rows.push_str(concat!(
            r##"<text x="36" y="136" fill="#78746c" "##,
            r##"font-family="monospace" font-size="11">Module exports &amp; config</text>"##,
        ));
    }

    format!(
        concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="520" height="270" "##,
            r##"viewBox="0 0 520 270">"##,
            "\n",
            r##"<rect width="520" height="270" rx="8" fill="#0f0f0e" stroke="#2c2b28"/>"##,
            "\n",
            r##"<rect x="16" y="14" width="488" height="34" rx="5" "##,
            r##"fill="#181816" stroke="#2f2e2b"/>"##,
            "\n",
            r##"<text x="28" y="35" fill="#ece8e0" font-family="monospace" "##,
            r##"font-size="13" font-weight="bold">{}</text>"##,
            "\n",
            r##"<text x="490" y="35" text-anchor="end" fill="#7dc991" "##,
            r##"font-family="monospace" font-size="10">{}</text>"##,
            "\n",
            r##"<rect x="16" y="60" width="488" height="30" rx="4" "##,
            r##"fill="#13161c" stroke="#243145"/>"##,
            "\n",
            r##"<text x="28" y="79" fill="#9ec2ff" font-family="monospace" "##,
            r##"font-size="10">IN:  {}</text>"##,
            "\n",
            r##"<rect x="16" y="100" width="488" height="122" rx="4" "##,
            r##"fill="#141413" stroke="#272724"/>"##,
            "\n",
            r##"<text x="28" y="116" fill="#8d887f" font-family="monospace" "##,
            r##"font-size="10">ACTIONS / FUNCTIONS ({} files)</text>"##,
            "\n{fn_rows}\n",
            r##"<rect x="16" y="230" width="488" height="28" rx="4" "##,
            r##"fill="#131b16" stroke="#233b2c"/>"##,
            "\n",
            r##"<text x="28" y="248" fill="#92d1a3" font-family="monospace" "##,
            r##"font-size="10">OUT: {}</text>"##,
            "\n</svg>\n",
        ),
        xml_escape(&comp.name),
        xml_escape(comp.layer.label()),
        xml_escape(&caller_line),
        comp.file_paths.len(),
        xml_escape(&callee_line),
        fn_rows = fn_rows,
    )
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn link_stack_edges(
    frontend_files: &[&DiscoveredFile],
    backend_files: &[&DiscoveredFile],
    raw_edges: &mut BTreeMap<(String, String), BTreeSet<String>>,
    cross_function_edges: &mut Vec<CrossFunctionEdge>,
) {
    let mut backend_by_token: BTreeMap<String, Vec<&DiscoveredFile>> = BTreeMap::new();
    for bf in backend_files {
        for tok in semantic_tokens(&bf.rel_path) {
            backend_by_token.entry(tok).or_default().push(*bf);
        }
    }

    let mut seen_fn_edges: BTreeSet<(String, String)> = BTreeSet::new();

    for ff in frontend_files {
        let front_sym = primary_function_symbol(ff);
        for tok in semantic_tokens(&ff.rel_path) {
            let Some(targets) = backend_by_token.get(&tok) else {
                continue;
            };
            record_token_edges(
                ff,
                front_sym,
                &tok,
                targets,
                raw_edges,
                &mut seen_fn_edges,
                cross_function_edges,
            );
        }
    }
}

fn record_token_edges(
    ff: &DiscoveredFile,
    front_sym: Option<&crate::model::SymbolEntry>,
    tok: &str,
    targets: &[&DiscoveredFile],
    raw_edges: &mut BTreeMap<(String, String), BTreeSet<String>>,
    seen_fn_edges: &mut BTreeSet<(String, String)>,
    cross_function_edges: &mut Vec<CrossFunctionEdge>,
) {
    for bf in targets {
        if ff.component_id == bf.component_id {
            continue;
        }
        raw_edges
            .entry((ff.component_id.clone(), bf.component_id.clone()))
            .or_default()
            .insert(ff.rel_path.clone());

        let (Some(src_sym), Some(dst_sym)) = (front_sym, primary_function_symbol(bf)) else {
            continue;
        };
        let edge_pair = (src_sym.id.clone(), dst_sym.id.clone());
        if cross_function_edges.len() >= 120 || !seen_fn_edges.insert(edge_pair) {
            continue;
        }
        cross_function_edges.push(CrossFunctionEdge {
            id: format!("xfn:{}->{}", src_sym.id, dst_sym.id),
            source_component: ff.component_id.clone(),
            source_symbol_id: src_sym.id.clone(),
            target_component: bf.component_id.clone(),
            target_symbol_id: dst_sym.id.clone(),
            provenance: Provenance::Heuristic,
            label: format!("{tok} action"),
            kind: "ui_to_api".to_string(),
        });
    }
}

fn primary_function_symbol(file: &DiscoveredFile) -> Option<&crate::model::SymbolEntry> {
    file.symbols
        .iter()
        .find(|s| s.kind == "function" || s.kind == "method")
        .or_else(|| file.symbols.first())
}

fn find_repo_screenshots(repo_root: &Path) -> Vec<ScreenshotAsset> {
    let candidate_dirs = [
        repo_root.join(".ultron/overlays"),
        repo_root.join("dogfood-output/curated/desktop"),
        repo_root.join("dogfood-output"),
    ];
    let mut seen_names = BTreeSet::new();
    let mut shots = Vec::new();

    for dir in candidate_dirs {
        if !dir.is_dir() {
            continue;
        }
        collect_screenshots_in_dir(&dir, &mut seen_names, &mut shots);
        if !shots.is_empty() {
            break;
        }
    }
    shots.sort_by(|a, b| a.title.cmp(&b.title));
    shots
}

fn collect_screenshots_in_dir(
    dir: &Path,
    seen_names: &mut BTreeSet<String>,
    shots: &mut Vec<ScreenshotAsset>,
) {
    let entries = walk_dir(dir, |path, is_dir| within_max_depth(dir, path, is_dir, 2));
    for entry in entries {
        if !entry.is_file() {
            continue;
        }
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "png" | "webp" | "jpg" | "jpeg") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("screen");
        if !seen_names.insert(stem.to_string()) {
            continue;
        }
        let tokens = semantic_tokens(stem);
        if tokens.is_empty() {
            continue;
        }
        shots.push(ScreenshotAsset {
            title: humanize_screen_name(stem),
            abs_path: path.to_string_lossy().into_owned(),
            tokens,
        });
    }
}

fn within_max_depth(root: &Path, path: &Path, is_dir: bool, max_depth: usize) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    let depth = rel.components().count();
    if is_dir { depth < max_depth } else { depth <= max_depth }
}

fn best_matching_file<'a>(
    files: &[&'a DiscoveredFile],
    shot_tokens: &[String],
) -> Option<&'a DiscoveredFile> {
    let mut best: Option<(&'a DiscoveredFile, usize)> = None;
    for file in files {
        let file_tokens = semantic_tokens(&file.rel_path);
        let score = shot_tokens
            .iter()
            .filter(|st| file_tokens.iter().any(|ft| ft == *st))
            .count();
        if score > 0 && best.is_none_or(|(_, prev)| score > prev) {
            best = Some((*file, score));
        }
    }
    best.map(|(file, _)| file)
}

fn is_backend_file(file: &DiscoveredFile, components: &BTreeMap<String, DiscoveredComponent>) -> bool {
    if file.rel_path.ends_with(".ex")
        || file.rel_path.ends_with(".rs")
        || file.rel_path.ends_with(".py")
        || file.rel_path.ends_with(".go")
    {
        return true;
    }
    components.get(&file.component_id).is_some_and(|c| {
        matches!(
            c.layer,
            ArchLayer::ApiFlow | ArchLayer::DomainFsm | ArchLayer::StorageInfra
        )
    })
}

fn is_frontend_file(file: &DiscoveredFile, components: &BTreeMap<String, DiscoveredComponent>) -> bool {
    if file.rel_path.ends_with(".tsx") || file.rel_path.ends_with(".jsx") {
        return true;
    }
    components
        .get(&file.component_id)
        .is_some_and(|c| c.layer == ArchLayer::Ui)
}

fn semantic_tokens(input: &str) -> Vec<String> {
    let lower = input.to_ascii_lowercase();
    let mut out = Vec::new();
    for raw in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if raw.len() < 2 || raw.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if matches!(
            raw,
            "src"
                | "api"
                | "lib"
                | "web"
                | "pages"
                | "components"
                | "controllers"
                | "controller"
                | "public"
                | "tsx"
                | "ts"
                | "ex"
                | "rs"
                | "py"
                | "index"
                | "mod"
                | "open"
                | "mouth"
                | "clinic"
                | "overview"
                | "list"
                | "mode"
                | "modal"
                | "page"
        ) {
            continue;
        }
        let canonical = canonicalize_token(raw);
        if !out.iter().any(|existing| existing == canonical) {
            out.push(canonical.to_string());
        }
    }
    out
}

fn canonicalize_token(raw: &str) -> &str {
    match raw {
        "login" | "signin" | "auth" | "session" | "accounts" | "account" | "user" | "users" => "auth",
        "invite" | "invitation" | "invitations" => "invite",
        "patient" | "patients" | "profile" => "patient",
        "appointment" | "appointments" | "scheduling" | "calendar" | "booking" => "appointment",
        "finance" | "financial" | "expense" | "expenses" | "payment" | "payments" | "income" => "finance",
        "dental" | "chart" | "charting" | "tooth" | "clinical" => "clinical",
        "treatment" | "treatments" | "plans" | "plan" | "braces" => "treatment",
        "visit" | "visits" | "history" => "visit",
        "service" | "services" | "catalog" | "inventory" => "inventory",
        "qr" | "tenant" | "tenancy" | "organization" => "tenancy",
        "photo" | "photos" | "gallery" | "lightbox" => "photo",
        other => other,
    }
}

fn humanize_screen_name(stem: &str) -> String {
    stem.split(['-', '_'])
        .filter(|part| !part.is_empty() && !part.chars().all(|c| c.is_ascii_digit()))
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn sanitize(input: &str) -> String {
    input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

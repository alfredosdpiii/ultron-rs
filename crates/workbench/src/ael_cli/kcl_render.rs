use super::*;

pub(super) fn build_component_slugs(discovered: &DiscoveredGraph) -> BTreeMap<String, String> {
    let mut used = BTreeSet::new();
    let mut slugs = BTreeMap::new();
    for comp_id in discovered.components.keys() {
        let base = sanitize_slug(comp_id.rsplit('/').next().unwrap_or(comp_id));
        slugs.insert(comp_id.clone(), uniquify_slug(&base, &mut used));
    }
    slugs
}

pub(super) fn render_component_kcl(
    out: &mut String,
    var_name: &str,
    slug: &str,
    comp: &DiscoveredComponent,
    discovered: &DiscoveredGraph,
    comp_slugs: &BTreeMap<String, String>,
    forbidden: Option<&BTreeSet<String>>,
) {
    let title = non_empty_or(&comp.name, slug);
    let fallback_stmt = format!("{} component rooted at `{}`.", title, comp.root_path);
    let statement = non_empty_or(&comp.description, &fallback_stmt);
    let (use_entries, used_ids) = collect_component_uses(&comp.id, discovered, comp_slugs, forbidden);
    let forbid_entries = collect_component_forbids(&comp.id, comp_slugs, forbidden, &used_ids);

    let _ = writeln!(out, "\n{var_name} = ael.Component({}) {{", kcl_str(slug));
    let _ = writeln!(out, "    title = {}", kcl_str(title));
    let _ = writeln!(out, "    statement = {}", kcl_str(statement));
    write_uses_block(out, &use_entries);
    write_forbids_block(out, &forbid_entries);
    let _ = writeln!(out, "}}");
}

pub(super) fn collect_component_uses<'a>(
    comp_id: &str,
    discovered: &DiscoveredGraph,
    comp_slugs: &'a BTreeMap<String, String>,
    forbidden: Option<&BTreeSet<String>>,
) -> (Vec<(&'a str, usize)>, BTreeSet<String>) {
    let mut used = BTreeSet::new();
    let mut entries = Vec::new();
    for ((src, dst), evidence) in &discovered.raw_edges {
        if src != comp_id || dst == comp_id || forbidden.is_some_and(|s| s.contains(dst)) {
            continue;
        }
        if let Some(dst_slug) = comp_slugs.get(dst)
            && used.insert(dst.clone())
        {
            entries.push((dst_slug.as_str(), evidence.len()));
        }
    }
    (entries, used)
}

pub(super) fn collect_component_forbids<'a>(
    comp_id: &str,
    comp_slugs: &'a BTreeMap<String, String>,
    forbidden: Option<&BTreeSet<String>>,
    used_ids: &BTreeSet<String>,
) -> Vec<&'a str> {
    let Some(forbid_set) = forbidden else {
        return Vec::new();
    };
    forbid_set
        .iter()
        .filter(|dst| dst.as_str() != comp_id && !used_ids.contains(dst.as_str()))
        .filter_map(|dst| comp_slugs.get(dst).map(String::as_str))
        .collect()
}

pub(super) fn write_uses_block(out: &mut String, entries: &[(&str, usize)]) {
    if entries.is_empty() {
        return;
    }
    let _ = writeln!(out, "    uses = [");
    for (dst_slug, count) in entries {
        let _ = writeln!(out, "        ael.Use(ref.component({})) {{", kcl_str(dst_slug));
        let _ = writeln!(
            out,
            "            purpose = {}",
            kcl_str(&format!("Discovered dependency ({count} file(s))"))
        );
        let _ = writeln!(out, "        }}");
    }
    let _ = writeln!(out, "    ]");
}

pub(super) fn write_forbids_block(out: &mut String, entries: &[&str]) {
    if entries.is_empty() {
        return;
    }
    let _ = writeln!(out, "    forbids = [");
    for dst_slug in entries {
        let _ = writeln!(out, "        ael.Forbid(ref.component({})) {{", kcl_str(dst_slug));
        let _ = writeln!(
            out,
            "            reason = \"Declared forbidden boundary in architecture spec\""
        );
        let _ = writeln!(out, "        }}");
    }
    let _ = writeln!(out, "    ]");
}

pub(super) fn render_invariants_kcl(
    out: &mut String,
    invariants: &[InvariantItem],
    discovered: &DiscoveredGraph,
    comp_slugs: &BTreeMap<String, String>,
    used_idents: &mut BTreeSet<String>,
) {
    let mut used_inv_slugs = BTreeSet::new();
    for inv in invariants {
        let scopes = resolve_invariant_scopes(inv, discovered, comp_slugs);
        if scopes.is_empty() {
            continue;
        }
        let inv_slug = uniquify_slug(&sanitize_slug(&inv.id), &mut used_inv_slugs);
        let var_name = kcl_ident("inv", &inv_slug, used_idents);
        let title = non_empty_or(&inv.title, &inv_slug);
        let statement = non_empty_or(&inv.description, title);
        let scope_list = scopes
            .iter()
            .map(|s| format!("ref.component({})", kcl_str(s)))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(out, "\n{var_name} = ael.Invariant({}) {{", kcl_str(&inv_slug));
        let _ = writeln!(out, "    title = {}", kcl_str(title));
        let _ = writeln!(out, "    statement = {}", kcl_str(statement));
        let _ = writeln!(out, "    category = \"safety\"");
        let _ = writeln!(out, "    scope = [{scope_list}]");
        let _ = writeln!(out, "}}");
    }
}

pub(super) fn render_all_components_kcl(
    out: &mut String,
    discovered: &DiscoveredGraph,
    comp_slugs: &BTreeMap<String, String>,
    forbids_by_comp: &BTreeMap<String, BTreeSet<String>>,
    used_idents: &mut BTreeSet<String>,
) {
    for comp in discovered.components.values() {
        let slug = &comp_slugs[&comp.id];
        let var_name = kcl_ident("comp", slug, used_idents);
        render_component_kcl(
            out,
            &var_name,
            slug,
            comp,
            discovered,
            comp_slugs,
            forbids_by_comp.get(&comp.id),
        );
    }
}

pub(super) fn render_bindings_kcl(
    out: &mut String,
    discovered: &DiscoveredGraph,
    comp_slugs: &BTreeMap<String, String>,
    paths_by_comp: &BTreeMap<String, Vec<String>>,
    indexed_files: Option<&BTreeSet<String>>,
    used_idents: &mut BTreeSet<String>,
) {
    for comp in discovered.components.values() {
        let globs = component_globs(comp, paths_by_comp.get(&comp.id), indexed_files);
        if globs.is_empty() {
            continue;
        }
        let slug = &comp_slugs[&comp.id];
        let var_name = kcl_ident("bind", slug, used_idents);
        let owns_list = globs
            .iter()
            .map(|g| format!("impl.glob({})", kcl_str(g)))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(out, "\n{var_name} = impl.Bind(ref.component({})) {{", kcl_str(slug));
        let _ = writeln!(out, "    owns = [{owns_list}]");
        let _ = writeln!(out, "}}");
    }
}

pub(super) fn resolve_invariant_scopes(
    inv: &InvariantItem,
    discovered: &DiscoveredGraph,
    comp_slugs: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut scopes = BTreeSet::new();
    for cid in &inv.component_ids {
        if let Some(slug) = comp_slugs.get(cid) {
            scopes.insert(slug.clone());
        }
    }
    if scopes.is_empty()
        && !inv.anchor_file.is_empty()
        && let Some(file) = discovered.files.iter().find(|f| f.rel_path == inv.anchor_file)
        && let Some(slug) = comp_slugs.get(&file.component_id)
    {
        scopes.insert(slug.clone());
    }
    scopes.into_iter().collect()
}

pub(super) fn component_globs(
    comp: &DiscoveredComponent,
    explicit: Option<&Vec<String>>,
    indexed_files: Option<&BTreeSet<String>>,
) -> Vec<String> {
    let raw_patterns = explicit
        .filter(|p| !p.is_empty())
        .cloned()
        .unwrap_or_else(|| default_component_patterns(comp));
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in &raw_patterns {
        for candidate in expand_component_glob(raw, comp, indexed_files) {
            if indexed_files.is_some_and(|files| !glob_matches_any_indexed(&candidate, files)) {
                continue;
            }
            if !candidate.is_empty() && seen.insert(candidate.clone()) {
                out.push(candidate);
            }
        }
    }
    out
}

pub(super) fn default_component_patterns(comp: &DiscoveredComponent) -> Vec<String> {
    let clean_root = clean_rel_glob(&comp.root_path);
    if clean_root.is_empty() || clean_root == "." {
        return vec![".".to_string()];
    }
    if comp.file_paths.len() == 1 && clean_rel_glob(&comp.file_paths[0]) == clean_root {
        return vec![clean_root];
    }
    vec![format!("{clean_root}/**")]
}

pub(super) fn expand_component_glob(
    raw: &str,
    comp: &DiscoveredComponent,
    indexed_files: Option<&BTreeSet<String>>,
) -> Vec<String> {
    let cleaned = clean_rel_glob(raw);
    if cleaned.is_empty() || cleaned == "." || cleaned == "**" {
        return root_level_files(comp, indexed_files);
    }
    if let Some(prefix) = cleaned.strip_suffix("/**") {
        let is_single_file = indexed_files.is_some_and(|files| files.contains(prefix))
            || comp.file_paths.iter().any(|path| clean_rel_glob(path) == prefix);
        if is_single_file {
            return vec![prefix.to_string()];
        }
    }
    vec![cleaned]
}

pub(super) fn root_level_files(
    comp: &DiscoveredComponent,
    indexed_files: Option<&BTreeSet<String>>,
) -> Vec<String> {
    if let Some(files) = indexed_files {
        return files.iter().filter(|f| !f.contains('/')).cloned().collect();
    }
    comp.file_paths
        .iter()
        .map(|f| clean_rel_glob(f))
        .filter(|f| !f.is_empty() && !f.contains('/'))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(super) fn glob_matches_any_indexed(pattern: &str, indexed_files: &BTreeSet<String>) -> bool {
    if pattern == "*" {
        return indexed_files.iter().any(|f| !f.contains('/'));
    }
    indexed_files
        .iter()
        .any(|file| crate::discover::path_matches_glob(file, pattern))
}

pub(super) fn clean_rel_glob(raw: &str) -> String {
    let mut s = raw.trim();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s.trim_start_matches('/').trim_end_matches('/').to_string()
}

pub(super) fn read_ael_dir_sources(repo_root: &Path) -> (Vec<String>, String) {
    let ael_dir = repo_root.join(".ael");
    let mut spec_files = Vec::new();
    if ael_dir.join("kcl.mod").is_file() {
        spec_files.push(".ael/kcl.mod".to_string());
    }
    let k_files = list_k_files(&ael_dir);
    spec_files.extend(k_files.iter().cloned());
    let raw_source = concat_k_files(repo_root, &k_files);
    (spec_files, raw_source)
}

pub(super) fn list_k_files(ael_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(ael_dir) else {
        return Vec::new();
    };
    let mut k_files: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let is_k = path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("k");
            is_k.then(|| path.file_name().and_then(|n| n.to_str()).map(|n| format!(".ael/{n}")))
                .flatten()
        })
        .collect();
    k_files.sort();
    k_files
}

pub(super) fn concat_k_files(repo_root: &Path, k_files: &[String]) -> String {
    if k_files.len() == 1 {
        return fs::read_to_string(repo_root.join(&k_files[0])).unwrap_or_default();
    }
    let mut combined = String::new();
    for rel in k_files {
        let Ok(body) = fs::read_to_string(repo_root.join(rel)) else {
            continue;
        };
        if !combined.is_empty() {
            combined.push('\n');
        }
        let _ = writeln!(combined, "# --- {rel} ---");
        combined.push_str(&body);
        if !body.ends_with('\n') {
            combined.push('\n');
        }
    }
    combined
}

pub(super) fn sanitize_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "item".to_string()
    } else {
        trimmed
    }
}

pub(super) fn uniquify_slug(base: &str, used: &mut BTreeSet<String>) -> String {
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    let mut idx = 2usize;
    loop {
        let candidate = format!("{base}_{idx}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        idx += 1;
    }
}

pub(super) fn kcl_ident(prefix: &str, slug: &str, used: &mut BTreeSet<String>) -> String {
    let clean = sanitize_slug(slug);
    let mut base = format!("{prefix}_{clean}");
    if base.starts_with(|c: char| c.is_ascii_digit()) || KCL_KEYWORDS.contains(&base.as_str()) {
        base = format!("ael_{base}");
    }
    uniquify_slug(&base, used)
}

pub(super) fn kcl_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(super) fn non_empty_or<'a>(raw: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = raw.trim();
    if trimmed.is_empty() { fallback } else { trimmed }
}

pub(super) fn str_field(val: &JsonValue, key: &str) -> String {
    val.get(key).and_then(JsonValue::as_str).unwrap_or("").to_string()
}

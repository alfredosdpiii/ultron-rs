use super::*;

/// Deterministically renders an [`AelSpec`] back to valid AEL syntax that round-trips through [`parse_ael`].
#[must_use]
pub fn render_ael(spec: &AelSpec) -> String {
    let mut out = String::new();
    let sections = [
        (AelPillar::Intent, "# Intent"),
        (AelPillar::Architecture, "# Architecture"),
        (AelPillar::Reasoning, "# Reasoning"),
    ];

    for (pillar, header) in sections {
        let items: Vec<&AelEntity> = spec.entities.iter().filter(|e| e.pillar == pillar).collect();
        if items.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(header);
        out.push('\n');
        for entity in items {
            render_entity(entity, &mut out);
        }
    }

    if !spec.bindings.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("# Code Bindings\n");
        for binding in &spec.bindings {
            render_binding(binding, &mut out);
        }
    }
    out
}

pub(super) fn render_entity(entity: &AelEntity, out: &mut String) {
    out.push_str(&format!(
        "ael.{}({}) {{\n",
        entity.kind.keyword(),
        quote_str(&entity.id)
    ));

    render_opt_str_field("title", &entity.title, out);
    if let Some(cat) = &entity.category {
        out.push_str(&format!("    category = {},\n", quote_str(cat)));
    }
    render_opt_str_field("statement", &entity.statement, out);
    render_opt_str_field("description", &entity.description, out);
    render_opt_str_field("rationale", &entity.rationale, out);

    render_ref_list_field("scope", &entity.scope, out);
    render_ref_list_field("governs", &entity.governs, out);
    render_ref_list_field("assumes", &entity.assumes, out);
    render_ref_list_field("implements", &entity.implements, out);

    render_uses_field(&entity.uses, out);
    render_forbids_field(&entity.forbids, out);
    if !entity.when_conditions.is_empty() {
        let items: Vec<String> = entity.when_conditions.iter().map(|s| quote_str(s)).collect();
        out.push_str(&format!("    when = [{}],\n", items.join(", ")));
    }

    out.push_str("}\n\n");
}

pub(super) fn render_opt_str_field(name: &str, value: &str, out: &mut String) {
    if !value.is_empty() {
        out.push_str(&format!("    {name} = {},\n", quote_str(value)));
    }
}

pub(super) fn render_ref_list_field(name: &str, refs: &[AelRef], out: &mut String) {
    if refs.is_empty() {
        return;
    }
    let items: Vec<String> = refs.iter().map(AelRef::render).collect();
    out.push_str(&format!("    {name} = [{}],\n", items.join(", ")));
}

pub(super) fn render_uses_field(uses: &[AelUseRule], out: &mut String) {
    if uses.is_empty() {
        return;
    }
    out.push_str("    uses = [\n");
    for u in uses {
        let mut args = vec![u.target.render()];
        if !u.purpose.is_empty() {
            args.push(format!("purpose = {}", quote_str(&u.purpose)));
        }
        if !u.via.is_empty() {
            let via: Vec<String> = u.via.iter().map(AelRef::render).collect();
            args.push(format!("via = [{}]", via.join(", ")));
        }
        out.push_str(&format!("        ael.Use({}),\n", args.join(", ")));
    }
    out.push_str("    ],\n");
}

pub(super) fn render_forbids_field(forbids: &[AelForbidRule], out: &mut String) {
    if forbids.is_empty() {
        return;
    }
    out.push_str("    forbids = [\n");
    for f in forbids {
        let mut args = vec![f.target.render()];
        if !f.reason.is_empty() {
            args.push(format!("reason = {}", quote_str(&f.reason)));
        }
        out.push_str(&format!("        ael.Forbid({}),\n", args.join(", ")));
    }
    out.push_str("    ],\n");
}

pub(super) fn render_binding(binding: &AelCodeBinding, out: &mut String) {
    out.push_str(&format!("impl.Bind({}) {{\n", binding.target.render()));
    render_binding_owns(&binding.owns, out);
    if !binding.code.is_empty() {
        out.push_str("    code = [\n");
        for sym in &binding.code {
            out.push_str(&format!(
                "        impl.Symbol({}, file = {}),\n",
                quote_str(&sym.symbol),
                quote_str(&sym.file)
            ));
        }
        out.push_str("    ],\n");
    }
    if !binding.verified_by.is_empty() {
        let files: Vec<String> = binding
            .verified_by
            .iter()
            .map(|f| format!("impl.File({})", quote_str(f)))
            .collect();
        out.push_str(&format!("    verified_by = [{}],\n", files.join(", ")));
    }
    out.push_str("}\n\n");
}

fn render_binding_owns(owns: &[AelGlobBind], out: &mut String) {
    if owns.is_empty() {
        return;
    }
    out.push_str("    owns = [\n");
    for glob in owns {
        let pat = quote_str(&glob.pattern);
        if glob.purpose.is_empty() {
            out.push_str(&format!("        impl.Glob({pat}),\n"));
        } else {
            let purpose = quote_str(&glob.purpose);
            out.push_str(&format!("        impl.Glob({pat}, purpose = {purpose}),\n"));
        }
    }
    out.push_str("    ],\n");
}

pub(super) fn quote_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

pub(super) struct AelDrafter<'a> {
    discovered: &'a DiscoveredGraph,
    arch_spec: Option<&'a ArchitectureSpec>,
    forbids_by_comp: BTreeMap<String, BTreeSet<String>>,
    paths_by_comp: BTreeMap<String, Vec<String>>,
    files_by_path: BTreeMap<&'a str, &'a DiscoveredFile>,
    comp_ids: BTreeSet<String>,
    entities: Vec<AelEntity>,
    bindings: Vec<AelCodeBinding>,
}

impl<'a> AelDrafter<'a> {
    fn new(discovered: &'a DiscoveredGraph, arch_spec: Option<&'a ArchitectureSpec>) -> Self {
        let mut forbids_by_comp: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut paths_by_comp: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for rule in arch_spec.iter().flat_map(|s| &s.components) {
            forbids_by_comp
                .entry(rule.id.clone())
                .or_default()
                .extend(rule.forbids.iter().cloned());
            paths_by_comp.insert(rule.id.clone(), rule.paths.clone());
        }
        let files_by_path = discovered.files.iter().map(|f| (f.rel_path.as_str(), f)).collect();
        let comp_ids = discovered.components.keys().cloned().collect();
        Self {
            discovered,
            arch_spec,
            forbids_by_comp,
            paths_by_comp,
            files_by_path,
            comp_ids,
            entities: Vec::new(),
            bindings: Vec::new(),
        }
    }

    fn add_components(&mut self) {
        for comp in self.discovered.components.values() {
            self.add_one_component(comp);
        }
    }

    fn add_one_component(&mut self, comp: &DiscoveredComponent) {
        let mut entity = AelEntity::new(short_component_id(&comp.id), AelEntityKind::Component);
        entity.title = comp.name.clone();
        entity.category = Some(comp.layer.label().to_string());
        entity.statement = if comp.description.is_empty() {
            format!("{} component rooted at `{}`.", comp.name, comp.root_path)
        } else {
            comp.description.clone()
        };

        let forbidden = self.forbids_by_comp.get(&comp.id);
        let mut used = BTreeSet::new();
        for ((src, dst), evidence) in &self.discovered.raw_edges {
            let is_forbidden = forbidden.is_some_and(|s| s.contains(dst));
            if src != &comp.id || !self.comp_ids.contains(dst) || is_forbidden {
                continue;
            }
            used.insert(dst.clone());
            entity.uses.push(AelUseRule {
                target: AelRef::new("component", short_component_id(dst)),
                purpose: format!("Discovered dependency ({} file(s))", evidence.len()),
                via: Vec::new(),
            });
        }

        for dst in forbidden.into_iter().flatten() {
            if !self.comp_ids.contains(dst) || used.contains(dst) {
                continue;
            }
            entity.forbids.push(AelForbidRule {
                target: AelRef::new("component", short_component_id(dst)),
                reason: "Declared forbidden boundary in architecture spec".to_string(),
            });
        }

        self.entities.push(entity);
        self.bindings.push(self.build_component_binding(comp));
    }

    fn build_component_binding(&self, comp: &DiscoveredComponent) -> AelCodeBinding {
        let owns = self.build_component_owns(comp);
        let code = comp
            .symbols
            .iter()
            .filter(|sym| {
                self.files_by_path
                    .get(sym.file.as_str())
                    .is_some_and(|file| is_public_symbol(file, sym))
            })
            .take(8)
            .map(|sym| AelSymbolBind {
                symbol: sym.name.clone(),
                file: sym.file.clone(),
            })
            .collect();

        AelCodeBinding {
            target: AelRef::new("component", short_component_id(&comp.id)),
            owns,
            code,
            verified_by: Vec::new(),
        }
    }

    fn build_component_owns(&self, comp: &DiscoveredComponent) -> Vec<AelGlobBind> {
        if let Some(patterns) = self.paths_by_comp.get(&comp.id).filter(|p| !p.is_empty()) {
            return patterns
                .iter()
                .map(|p| AelGlobBind {
                    pattern: p.clone(),
                    purpose: format!("{} sources", comp.name),
                })
                .collect();
        }
        let pattern = if comp.root_path == "." || comp.root_path.is_empty() {
            "**".to_string()
        } else {
            format!("{}/**", comp.root_path.trim_end_matches('/'))
        };
        vec![AelGlobBind {
            pattern,
            purpose: format!("{} sources", comp.name),
        }]
    }

    fn add_architecture_hints(&mut self) {
        let mut seen_ids = BTreeSet::new();
        for comp in self.discovered.components.values() {
            self.add_component_hints(comp, &mut seen_ids);
        }
    }

    fn add_component_hints(
        &mut self,
        comp: &DiscoveredComponent,
        seen_ids: &mut BTreeSet<(AelEntityKind, String)>,
    ) {
        let comp_short = short_component_id(&comp.id);
        for sym in &comp.symbols {
            let Some(kind) = classify_hint_kind(sym) else {
                continue;
            };
            let id = sanitize_ael_id(&format!("{comp_short}_{}", sym.name));
            if seen_ids.len() >= 24 || !seen_ids.insert((kind, id.clone())) {
                continue;
            }
            let mut entity = AelEntity::new(id, kind);
            entity.title = sym.name.clone();
            entity.statement = format!("{} `{}` defined in `{}`.", kind.keyword(), sym.name, sym.file);
            entity.scope.push(AelRef::new("component", comp_short.clone()));
            self.entities.push(entity);
        }
    }

    fn add_invariants(&mut self, invariants: &[InvariantItem]) {
        let mut seen_inv = BTreeSet::new();
        for inv in invariants {
            let id = sanitize_ael_id(&inv.id);
            if !seen_inv.insert(id.clone()) {
                continue;
            }
            let mut entity = AelEntity::new(id.clone(), AelEntityKind::Invariant);
            entity.title = inv.title.clone();
            entity.category = Some(format!("{:?}", inv.tier).to_ascii_lowercase());
            entity.statement = inv.description.clone();
            entity.scope = inv
                .component_ids
                .iter()
                .filter(|cid| self.comp_ids.contains(*cid))
                .map(|cid| AelRef::new("component", short_component_id(cid)))
                .collect();
            self.entities.push(entity);
            if inv.anchor_file.is_empty() {
                continue;
            }
            self.bindings.push(AelCodeBinding {
                target: AelRef::new("invariant", id),
                owns: Vec::new(),
                code: Vec::new(),
                verified_by: vec![inv.anchor_file.clone()],
            });
        }
    }

    fn add_decisions(&mut self) {
        let Some(spec) = self.arch_spec else {
            return;
        };
        if !spec.strict_boundaries && spec.cross_cutting.is_empty() {
            return;
        }
        let mut decision = AelEntity::new("boundary_enforcement", AelEntityKind::Decision);
        decision.title = "Architectural Boundary Policy".to_string();
        decision.statement = if spec.strict_boundaries {
            String::from(
                "Strict module boundaries are enforced; \
                 undeclared cross-component imports are forbidden.",
            )
        } else {
            String::from("Explicit forbid rules guard architectural boundaries across components.")
        };
        decision.rationale =
            String::from("Prevents accidental architectural coupling and dependency cycles.");
        decision.governs = self
            .discovered
            .components
            .values()
            .map(|comp| AelRef::new("component", short_component_id(&comp.id)))
            .collect();
        self.entities.push(decision);
    }
}

#[must_use]
pub fn draft_ael_from_scan(
    discovered: &DiscoveredGraph,
    arch_spec: Option<&ArchitectureSpec>,
    invariants: &[InvariantItem],
) -> AelSpec {
    let mut drafter = AelDrafter::new(discovered, arch_spec);
    drafter.add_components();
    drafter.add_architecture_hints();
    drafter.add_invariants(invariants);
    drafter.add_decisions();
    AelSpec {
        source_path: None,
        entities: drafter.entities,
        bindings: drafter.bindings,
    }
}

pub(super) fn classify_hint_kind(sym: &SymbolEntry) -> Option<AelEntityKind> {
    let lower = sym.name.to_ascii_lowercase();
    if sym.kind == "enum" && (lower.contains("state") || lower.contains("status")) {
        return Some(AelEntityKind::State);
    }
    if sym.kind == "trait" || sym.kind == "interface" {
        return Some(AelEntityKind::Interface);
    }
    if (sym.kind == "struct" || sym.kind == "class") && lower.contains("config") {
        return Some(AelEntityKind::Config);
    }
    None
}

pub(super) struct AelAuditor<'a> {
    repo_root: &'a Path,
    discovered: &'a DiscoveredGraph,
    spec: &'a AelSpec,
    declared: BTreeSet<(String, String)>,
    files_by_path: BTreeMap<&'a str, &'a DiscoveredFile>,
    diagnostics: Vec<AelDiagnostic>,
}

impl<'a> AelAuditor<'a> {
    fn new(repo_root: &'a Path, discovered: &'a DiscoveredGraph, spec: &'a AelSpec) -> Self {
        let declared = spec
            .entities
            .iter()
            .map(|e| (e.kind.ref_kind().to_string(), e.id.clone()))
            .collect();
        let files_by_path = discovered.files.iter().map(|f| (f.rel_path.as_str(), f)).collect();
        Self {
            repo_root,
            discovered,
            spec,
            declared,
            files_by_path,
            diagnostics: Vec::new(),
        }
    }

    fn check_ref(&mut self, owner_id: &str, r: &AelRef) {
        if !self.declared.contains(&(r.kind.clone(), r.id.clone())) {
            self.diagnostics.push(AelDiagnostic::builtin(
                AelDiagnosticKind::DanglingRef,
                "error",
                Some(owner_id.to_string()),
                None,
                format!("Dangling reference `{}` in `{owner_id}`", r.render()),
            ));
        }
    }

    fn audit_refs_and_boundaries(&mut self) {
        for entity in &self.spec.entities {
            self.audit_entity_refs(entity);
        }
        for binding in &self.spec.bindings {
            self.check_ref(&binding.target.id, &binding.target);
        }
    }

    fn audit_entity_refs(&mut self, entity: &AelEntity) {
        for r in entity
            .scope
            .iter()
            .chain(&entity.governs)
            .chain(&entity.assumes)
            .chain(&entity.implements)
        {
            self.check_ref(&entity.id, r);
        }

        let mut used_keys: BTreeSet<(String, String)> = BTreeSet::new();
        for u in &entity.uses {
            self.check_ref(&entity.id, &u.target);
            used_keys.insert((u.target.kind.clone(), u.target.id.clone()));
            for via in &u.via {
                self.check_ref(&entity.id, via);
            }
        }

        for f in &entity.forbids {
            self.check_ref(&entity.id, &f.target);
            if !used_keys.contains(&(f.target.kind.clone(), f.target.id.clone())) {
                continue;
            }
            self.diagnostics.push(AelDiagnostic::builtin(
                AelDiagnosticKind::ContradictoryBoundary,
                "error",
                Some(entity.id.clone()),
                None,
                format!("`{}` both uses and forbids `{}`", entity.id, f.target.render()),
            ));
        }
    }

    fn audit_bindings_and_invariants(&mut self) {
        for binding in &self.spec.bindings {
            self.audit_binding_globs(binding);
            self.audit_binding_symbols_and_tests(binding);
        }
        self.audit_unverified_invariants();
    }

    fn audit_binding_globs(&mut self, binding: &AelCodeBinding) {
        for glob in &binding.owns {
            let matched = self
                .discovered
                .files
                .iter()
                .any(|f| glob_matches(&f.rel_path, &glob.pattern));
            if matched {
                continue;
            }
            self.diagnostics.push(AelDiagnostic::builtin(
                AelDiagnosticKind::MissingBindingTarget,
                "error",
                Some(binding.target.id.clone()),
                Some(glob.pattern.clone()),
                format!(
                    "Glob `{}` on `{}` matches no files",
                    glob.pattern, binding.target.id
                ),
            ));
        }
    }

    fn audit_unverified_invariants(&mut self) {
        let verified_ids: BTreeSet<&str> = self
            .spec
            .bindings
            .iter()
            .filter(|b| b.target.kind == "invariant" && !b.verified_by.is_empty())
            .map(|b| b.target.id.as_str())
            .collect();

        for entity in &self.spec.entities {
            if entity.kind != AelEntityKind::Invariant || verified_ids.contains(entity.id.as_str()) {
                continue;
            }
            self.diagnostics.push(AelDiagnostic::builtin(
                AelDiagnosticKind::UnverifiedInvariant,
                "warning",
                Some(entity.id.clone()),
                None,
                format!("Invariant `{}` has no `verified_by` binding", entity.id),
            ));
        }
    }

    fn audit_binding_symbols_and_tests(&mut self, binding: &AelCodeBinding) {
        for sym in &binding.code {
            let found = match self.files_by_path.get(sym.file.as_str()) {
                Some(file) => {
                    file.symbols.iter().any(|s| s.name == sym.symbol)
                        || file.content.contains(&sym.symbol)
                }
                None => self.repo_root.join(&sym.file).exists(),
            };
            if found {
                continue;
            }
            let msg = format!(
                "Symbol `{}` in `{}` not found for `{}`",
                sym.symbol, sym.file, binding.target.id
            );
            self.diagnostics.push(AelDiagnostic::builtin(
                AelDiagnosticKind::MissingBindingTarget,
                "error",
                Some(binding.target.id.clone()),
                Some(sym.file.clone()),
                msg,
            ));
        }

        for verified in &binding.verified_by {
            let in_index = self.files_by_path.contains_key(verified.as_str());
            if in_index || self.repo_root.join(verified).exists() {
                continue;
            }
            let msg = format!(
                "Verification file `{verified}` does not exist for `{}`",
                binding.target.id
            );
            self.diagnostics.push(AelDiagnostic::builtin(
                AelDiagnosticKind::MissingBindingTarget,
                "error",
                Some(binding.target.id.clone()),
                Some(verified.clone()),
                msg,
            ));
        }
    }

    fn audit_ownership(&mut self) -> OwnershipStats {
        let mut globs = Vec::new();
        let mut bound_files = BTreeSet::new();
        let mut bound_symbols = BTreeSet::new();
        for binding in &self.spec.bindings {
            globs.extend(binding.owns.iter().map(|g| g.pattern.as_str()));
            for s in &binding.code {
                bound_files.insert(s.file.as_str());
                bound_symbols.insert((s.file.as_str(), s.symbol.as_str()));
            }
            bound_files.extend(binding.verified_by.iter().map(String::as_str));
        }

        let mut stats = OwnershipStats {
            total_files: self.discovered.files.len(),
            ..OwnershipStats::default()
        };
        for file in &self.discovered.files {
            let owned = bound_files.contains(file.rel_path.as_str())
                || globs.iter().any(|pat| glob_matches(&file.rel_path, pat));
            if owned {
                stats.owned_files += 1;
            } else {
                stats.unowned_files.push(file.rel_path.clone());
                self.push_unowned_file_diag(&file.rel_path);
            }

            let pub_syms: Vec<&SymbolEntry> = file
                .symbols
                .iter()
                .filter(|sym| is_public_symbol(file, sym))
                .collect();
            stats.total_public_symbols += pub_syms.len();
            let owned_syms = pub_syms
                .iter()
                .filter(|sym| {
                    owned || bound_symbols.contains(&(file.rel_path.as_str(), sym.name.as_str()))
                })
                .count();
            stats.owned_public_symbols += owned_syms;
        }
        stats.unowned_files.sort();
        stats
    }

    fn push_unowned_file_diag(&mut self, rel_path: &str) {
        self.diagnostics.push(AelDiagnostic::builtin(
            AelDiagnosticKind::UnownedFile,
            "warning",
            None,
            Some(rel_path.to_string()),
            format!("File `{rel_path}` is not owned by any AEL component binding"),
        ));
    }
}

#[derive(Default)]
pub(super) struct OwnershipStats {
    owned_files: usize,
    total_files: usize,
    unowned_files: Vec<String>,
    owned_public_symbols: usize,
    total_public_symbols: usize,
}

#[must_use]
pub fn audit_ael(repo_root: &Path, discovered: &DiscoveredGraph, spec: &AelSpec) -> AelAuditSummary {
    let spec_present = spec.source_path.is_some();
    let spec_path = spec
        .source_path
        .clone()
        .unwrap_or_else(|| AEL_SPEC_REL_PATH.to_string());
    let raw_source = if spec_present {
        fs::read_to_string(repo_root.join(&spec_path)).unwrap_or_else(|_| render_ael(spec))
    } else {
        render_ael(spec)
    };

    let mut entity_counts: BTreeMap<String, usize> = BTreeMap::new();
    for entity in &spec.entities {
        *entity_counts.entry(entity.kind.ref_kind().to_string()).or_insert(0) += 1;
    }

    let mut auditor = AelAuditor::new(repo_root, discovered, spec);
    auditor.audit_refs_and_boundaries();
    auditor.audit_bindings_and_invariants();
    let stats = auditor.audit_ownership();

    let spec_files = if spec_present {
        vec![spec_path.clone()]
    } else {
        Vec::new()
    };
    AelAuditSummary {
        spec_present,
        spec_path,
        entity_counts,
        owned_files: stats.owned_files,
        total_files: stats.total_files,
        unowned_files: stats.unowned_files,
        owned_public_symbols: stats.owned_public_symbols,
        total_public_symbols: stats.total_public_symbols,
        diagnostics: auditor.diagnostics,
        entities: spec.entities.clone(),
        bindings: spec.bindings.clone(),
        raw_source,
        engine: default_engine(),
        cli_available: false,
        cli_version: None,
        lock_status: None,
        coverage_label: None,
        spec_files,
    }
}

#[must_use]
pub(crate) fn is_public_symbol(file: &DiscoveredFile, sym: &SymbolEntry) -> bool {
    let line_idx = sym.line.saturating_sub(1) as usize;
    let line = file.content.lines().nth(line_idx).unwrap_or("").trim_start();
    if file.rel_path.ends_with(".rs") {
        return line.starts_with("pub ")
            || line.starts_with("pub(")
            || line.starts_with("pub async ")
            || line.starts_with("pub unsafe ");
    }
    if file.rel_path.ends_with(".ts")
        || file.rel_path.ends_with(".tsx")
        || file.rel_path.ends_with(".js")
        || file.rel_path.ends_with(".jsx")
    {
        return line.starts_with("export ");
    }
    if file.rel_path.ends_with(".py") {
        return sym.parent.is_none() && !sym.name.starts_with('_');
    }
    if file.rel_path.ends_with(".go") {
        return sym.name.chars().next().is_some_and(char::is_uppercase);
    }
    sym.parent.is_none()
}

#[must_use]
pub(crate) fn glob_matches(path: &str, pattern: &str) -> bool {
    if pattern == "**" || pattern == "*" {
        return true;
    }
    let path_segs: Vec<&str> = path.split('/').collect();
    let pat_segs: Vec<&str> = pattern.split('/').collect();
    match_segments(&path_segs, &pat_segs)
}

pub(super) fn match_segments(path: &[&str], pat: &[&str]) -> bool {
    let mut dp = vec![vec![false; path.len() + 1]; pat.len() + 1];
    dp[0][0] = true;
    for i in 1..=pat.len() {
        if pat[i - 1] == "**" {
            dp[i][0] = dp[i - 1][0];
            for j in 1..=path.len() {
                dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
            }
        } else {
            for j in 1..=path.len() {
                dp[i][j] = dp[i - 1][j - 1] && segment_matches(path[j - 1], pat[i - 1]);
            }
        }
    }
    dp[pat.len()][path.len()]
}

pub(super) fn segment_matches(text: &str, pat: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pat.chars().collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub(super) fn short_component_id(id: &str) -> String {
    id.strip_prefix("component.").unwrap_or(id).to_string()
}

pub(super) fn sanitize_ael_id(raw: &str) -> String {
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
    out.trim_end_matches('_').to_string()
}

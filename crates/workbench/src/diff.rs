//! Checkout-free Git revision metadata and PR architectural diff (`base..head`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use proc_shim::command::{Command, Stdio};

use knowledge::extract::{Extractor, language, vendored};

use crate::ael::{self, AEL_SPEC_REL_PATH};
use crate::discover::{DiscoveredComponent, DiscoveredFile, DiscoveredGraph};
use crate::effects;
use crate::fsm;
use crate::model::{
    ArchitectureEdge, BehaviorChangeCard, BehaviorChangeCategory, EdgeStatus, Error, Provenance,
    RevisionDiff, SymbolEntry, WorkbenchSnapshot,
};
use crate::projections::{
    self,
    GraphProjectionInput,
    ProjectionComparison,
    ProjectionExtraction,
    ProjectionKind,
};
use crate::reflexion;
use crate::spec::ArchitectureSpec;

/// Git HEAD metadata for the top bar (`branch`, `revision`, `is_dirty`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHead {
    pub branch: String,
    pub revision: String,
    pub is_dirty: bool,
}

/// Reads current branch name, short commit SHA, and dirty state from `repo_root`.
#[must_use]
pub fn read_git_head(repo_root: &Path) -> GitHead {
    let branch = git_stdout(repo_root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .unwrap_or_else(|| "detached".to_string());
    let revision = git_stdout(repo_root, &["rev-parse", "--short", "HEAD"])
        .unwrap_or_else(|| "working-tree".to_string());
    let is_dirty = git_stdout(repo_root, &["status", "--porcelain"])
        .is_some_and(|out| !out.trim().is_empty());
    GitHead {
        branch,
        revision,
        is_dirty,
    }
}

/// Computes the structural architecture delta between `base_rev` and `head_rev` without touching the working tree.
pub fn compute_revision_diff(
    repo_root: &Path,
    base_rev: &str,
    head_rev: &str,
    spec: Option<&ArchitectureSpec>,
    live_snapshot: &WorkbenchSnapshot,
) -> Result<RevisionDiff, Error> {
    let changed_files = list_changed_files(repo_root, base_rev, head_rev)?;
    let mut cache = GitDiffCache::default();
    let base_tree = extract_git_tree_data(repo_root, base_rev, spec, &mut cache)?;
    let head_tree = extract_git_tree_data(repo_root, head_rev, spec, &mut cache)?;

    let base_eval = reflexion::evaluate(&base_tree.graph, spec, &[]);
    let head_eval = reflexion::evaluate(&head_tree.graph, spec, &[]);
    let base_projs = base_tree.extract_projections(repo_root, base_rev, spec, &base_eval);
    let head_projs = head_tree.extract_projections(repo_root, head_rev, spec, &head_eval);
    let projections: Vec<ProjectionComparison> = base_projs
        .iter()
        .zip(head_projs.iter())
        .map(|(base, head)| projections::compare_extractions(base, head))
        .collect();

    let base_comps: BTreeSet<String> = base_eval.components.iter().map(|c| c.id.clone()).collect();
    let head_comps: BTreeSet<String> = head_eval.components.iter().map(|c| c.id.clone()).collect();
    let added_components: Vec<String> = head_comps.difference(&base_comps).cloned().collect();
    let removed_components: Vec<String> = base_comps.difference(&head_comps).cloned().collect();

    let changed_set: BTreeSet<&str> = changed_files.iter().map(String::as_str).collect();
    let touched_components: Vec<String> = live_snapshot
        .components
        .iter()
        .filter(|comp| comp.file_paths.iter().any(|path| changed_set.contains(path.as_str())))
        .map(|comp| comp.id.clone())
        .collect();

    let base_edges: BTreeMap<(String, String), ArchitectureEdge> = base_eval
        .edges
        .into_iter()
        .map(|edge| ((edge.source.clone(), edge.target.clone()), edge))
        .collect();
    let head_edges: BTreeMap<(String, String), ArchitectureEdge> = head_eval
        .edges
        .into_iter()
        .map(|edge| ((edge.source.clone(), edge.target.clone()), edge))
        .collect();

    let added_edges: Vec<ArchitectureEdge> = head_edges
        .iter()
        .filter(|(key, _)| !base_edges.contains_key(*key))
        .map(|(_, edge)| edge.clone())
        .collect();
    let removed_edges: Vec<ArchitectureEdge> = base_edges
        .iter()
        .filter(|(key, _)| !head_edges.contains_key(*key))
        .map(|(_, edge)| edge.clone())
        .collect();

    let new_violations: Vec<ArchitectureEdge> = head_edges
        .iter()
        .filter(|(key, edge)| {
            edge.status == EdgeStatus::Divergent
                && base_edges
                    .get(*key)
                    .is_none_or(|prev| prev.status != EdgeStatus::Divergent)
        })
        .map(|(_, edge)| edge.clone())
        .collect();

    let resolved_violations: Vec<ArchitectureEdge> = base_edges
        .iter()
        .filter(|(key, edge)| {
            edge.status == EdgeStatus::Divergent
                && head_edges
                    .get(*key)
                    .is_none_or(|next| next.status != EdgeStatus::Divergent)
        })
        .map(|(_, edge)| edge.clone())
        .collect();

    let touched_set: BTreeSet<&str> = touched_components.iter().map(String::as_str).collect();
    let impacted_invariants: Vec<String> = live_snapshot
        .invariants
        .iter()
        .filter(|inv| {
            changed_set.contains(inv.anchor_file.as_str())
                || inv.component_ids.iter().any(|cid| touched_set.contains(cid.as_str()))
        })
        .map(|inv| inv.id.clone())
        .collect();

    let impacted_state_machines: Vec<String> = live_snapshot
        .state_machines
        .iter()
        .filter(|fsm| {
            changed_set.contains(fsm.anchor_file.as_str())
                || touched_set.contains(fsm.component_id.as_str())
        })
        .map(|fsm| fsm.id.clone())
        .collect();

    let touched_symbols: Vec<String> = live_snapshot
        .components
        .iter()
        .flat_map(|comp| comp.symbols.iter())
        .filter(|sym| changed_set.contains(sym.file.as_str()))
        .map(|sym| sym.id.clone())
        .collect();

    let affected_screens: Vec<String> = live_snapshot
        .overlays
        .iter()
        .filter(|overlay| {
            touched_set.contains(overlay.component_id.as_str())
                || overlay
                    .symbol_id
                    .as_deref()
                    .is_some_and(|path| changed_set.contains(path))
        })
        .map(|overlay| overlay.title.clone())
        .collect();

    let behavior_cards =
        build_behavior_cards(&touched_components, &changed_set, &new_violations, live_snapshot);

    Ok(RevisionDiff {
        base_rev: base_rev.to_string(),
        head_rev: head_rev.to_string(),
        changed_files,
        added_components,
        removed_components,
        touched_components,
        added_edges,
        removed_edges,
        new_violations,
        resolved_violations,
        impacted_invariants,
        impacted_state_machines,
        touched_symbols,
        affected_screens,
        behavior_cards,
        projections,
    })
}

/// Checkout-free comparison of a single [`ProjectionKind`] between `base_rev` and `head_rev`.
pub fn compare_projection_revisions(
    repo_root: &Path,
    base_rev: &str,
    head_rev: &str,
    spec: Option<&ArchitectureSpec>,
    kind: ProjectionKind,
) -> Result<ProjectionComparison, Error> {
    let mut cache = GitDiffCache::default();
    let base = load_single_projection(repo_root, base_rev, spec, kind, &mut cache)?;
    let head = load_single_projection(repo_root, head_rev, spec, kind, &mut cache)?;
    Ok(projections::compare_extractions(&base, &head))
}

fn load_single_projection(
    repo_root: &Path,
    rev: &str,
    spec: Option<&ArchitectureSpec>,
    kind: ProjectionKind,
    cache: &mut GitDiffCache,
) -> Result<ProjectionExtraction, Error> {
    let tree = extract_git_tree_data(repo_root, rev, spec, cache)?;
    let eval = reflexion::evaluate(&tree.graph, spec, &[]);
    tree.extract_projections(repo_root, rev, spec, &eval)
        .into_iter()
        .find(|proj| proj.kind == kind)
        .ok_or_else(|| Error(format!("missing projection {} at {rev}", kind.as_str())))
}

struct RevTreeData {
    graph: DiscoveredGraph,
    ael_raw: Option<String>,
    ci_files: Vec<(String, String)>,
}

impl RevTreeData {
    fn audit_ael(&self, repo_root: &Path, spec: Option<&ArchitectureSpec>) -> ael::AelAuditSummary {
        let mut ael_spec = self
            .ael_raw
            .as_deref()
            .and_then(|raw| ael::parse_ael(raw).ok())
            .unwrap_or_else(|| ael::draft_ael_from_scan(&self.graph, spec, &[]));
        if self.ael_raw.is_some() {
            ael_spec.source_path = Some(AEL_SPEC_REL_PATH.to_string());
        }
        ael::audit_ael(repo_root, &self.graph, &ael_spec)
    }

    fn extract_projections(
        &self,
        repo_root: &Path,
        rev: &str,
        spec: Option<&ArchitectureSpec>,
        eval: &reflexion::ReflexionResult,
    ) -> Vec<ProjectionExtraction> {
        let effects_idx = effects::extract_effects_and_flows(&self.graph.files, &[]);
        let fsms = fsm::extract_state_machines(&self.graph.files);
        let ael_audit = self.audit_ael(repo_root, spec);
        projections::extract_projections_for_graph(&GraphProjectionInput {
            revision: rev,
            graph: &self.graph,
            eval,
            ael: &ael_audit,
            fsms: &fsms,
            effects: &effects_idx.effects,
            auth: &effects_idx.auth_boundaries,
            ci_files: &self.ci_files,
        })
    }
}

fn build_behavior_cards(
    touched_components: &[String],
    changed_files: &BTreeSet<&str>,
    new_violations: &[ArchitectureEdge],
    live: &WorkbenchSnapshot,
) -> Vec<BehaviorChangeCard> {
    let mut cards = Vec::new();
    for comp_id in touched_components.iter().take(7) {
        let Some(comp) = live.components.iter().find(|comp| &comp.id == comp_id) else {
            continue;
        };
        let added_effects: Vec<String> = live
            .effects
            .iter()
            .filter(|eff| eff.component_id == comp.id && changed_files.contains(eff.file.as_str()))
            .map(|eff| format!("{}: {}", eff.kind, eff.target))
            .take(5)
            .collect();
        let screens: Vec<String> = live
            .overlays
            .iter()
            .filter(|overlay| overlay.component_id == comp.id)
            .map(|overlay| overlay.title.clone())
            .take(3)
            .collect();
        let unprotected_route = live
            .auth_boundaries
            .iter()
            .find(|route| route.component_id == comp.id && !route.protected)
            .map(|route| format!("Unprotected route {} {}", route.method, route.route));
        let has_violation = new_violations.iter().any(|edge| edge.source == comp.id);
        let category = if has_violation || !added_effects.is_empty() {
            BehaviorChangeCategory::PredictedImpact
        } else {
            BehaviorChangeCategory::NotExercised
        };
        let first_divergence = if has_violation {
            "New architectural boundary violation introduced in this module.".to_string()
        } else if !added_effects.is_empty() {
            format!("Modified side effects: {}", added_effects.join(", "))
        } else {
            "Files modified; run scenario replay to verify runtime behaviour.".to_string()
        };

        cards.push(BehaviorChangeCard {
            id: format!("card:{}", comp.id),
            category,
            title: format!("{} behaviour change", comp.name),
            entry_point: comp.root_path.clone(),
            first_divergence,
            provenance: if has_violation || !added_effects.is_empty() {
                Provenance::Resolved
            } else {
                Provenance::Heuristic
            },
            added_effects,
            removed_effects: Vec::new(),
            affected_screens: screens,
            auth_warning: unprotected_route,
        });
    }
    cards
}

fn list_changed_files(repo_root: &Path, base_rev: &str, head_rev: &str) -> Result<Vec<String>, Error> {
    let range = format!("{base_rev}..{head_rev}");
    let out = git_stdout(repo_root, &["diff", "--name-only", &range])
        .ok_or_else(|| Error(format!("git diff failed for {range}")))?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

#[derive(Clone)]
struct ParsedBlobEntry {
    content: String,
    symbols: Vec<SymbolEntry>,
    imports: Vec<String>,
    constructs: Vec<String>,
}

#[derive(Default)]
struct GitDiffCache {
    blobs: HashMap<String, String>,
    parsed: HashMap<(String, String), ParsedBlobEntry>,
    extractor: Option<Extractor>,
}

impl GitDiffCache {
    fn prefetch_blobs(&mut self, repo_root: &Path, shas: &[String]) -> Result<(), Error> {
        let missing: Vec<String> = shas
            .iter()
            .filter(|sha| !sha.is_empty() && !self.blobs.contains_key(sha.as_str()))
            .cloned()
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let fetched = batch_read_git_blobs(repo_root, &missing)?;
        self.blobs.extend(fetched);
        Ok(())
    }

    fn parse_blob(
        &mut self,
        rel_path: &str,
        blob_sha: &str,
        lang: knowledge::extract::Lang,
    ) -> Result<Option<ParsedBlobEntry>, Error> {
        let key = (rel_path.to_string(), blob_sha.to_string());
        if let Some(cached) = self.parsed.get(&key) {
            return Ok(Some(cached.clone()));
        }
        let Some(content) = self.blobs.get(blob_sha).cloned() else {
            return Ok(None);
        };
        let extractor = match self.extractor.as_mut() {
            Some(ext) => ext,
            None => self.extractor.insert(Extractor::new().map_err(Error)?),
        };
        let extracted = extractor.extract(lang, &content);
        let symbols: Vec<SymbolEntry> = extracted
            .symbols
            .into_iter()
            .map(|sym| SymbolEntry {
                id: format!("{rel_path}::{}", sym.name),
                name: sym.name,
                kind: sym.kind,
                file: rel_path.to_string(),
                line: sym.line,
                end_line: sym.end_line,
                parent: sym.parent,
                blob_sha: blob_sha.to_string(),
            })
            .collect();
        let entry = ParsedBlobEntry {
            content,
            symbols,
            imports: extracted.imports.into_iter().map(|imp| imp.module).collect(),
            constructs: extracted.constructs.into_iter().map(|con| con.kind).collect(),
        };
        self.parsed.insert(key, entry.clone());
        Ok(Some(entry))
    }
}

/// Reads UTF-8 Git blobs in a single `git cat-file --batch` subprocess without pipe deadlock.
pub fn batch_read_git_blobs(
    repo_root: &Path,
    shas: &[String],
) -> Result<HashMap<String, String>, Error> {
    let unique = deduplicate_shas(shas);
    if unique.is_empty() {
        return Ok(HashMap::new());
    }
    let mut child = Command::new("git")
        .args(["cat-file", "--batch"])
        .current_dir(repo_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| Error(format!("failed to spawn git cat-file --batch: {err}")))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| Error("git cat-file --batch missing stdin".to_string()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error("git cat-file --batch missing stdout".to_string()))?;

    let read_result = std::thread::scope(|scope| {
        let writer_handle = scope.spawn(move || -> std::io::Result<()> {
            let mut writer = BufWriter::new(stdin);
            for sha in &unique {
                writeln!(writer, "{sha}")?;
            }
            writer.flush()
        });
        let mut reader = BufReader::new(stdout);
        let parsed = read_batch_blobs_stdout(&mut reader);
        drop(writer_handle.join());
        parsed
    });

    let status = child
        .wait()
        .map_err(|err| Error(format!("git cat-file --batch wait error: {err}")))?;
    let blobs = read_result?;
    if !status.success() {
        return Err(Error(format!("git cat-file --batch exited with {status}")));
    }
    Ok(blobs)
}

fn deduplicate_shas(shas: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for sha in shas {
        let trimmed = sha.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn read_batch_blobs_stdout<R: BufRead>(reader: &mut R) -> Result<HashMap<String, String>, Error> {
    let mut blobs = HashMap::new();
    let mut header = String::new();
    loop {
        header.clear();
        let bytes_read = reader
            .read_line(&mut header)
            .map_err(|err| Error(format!("git cat-file --batch read error: {err}")))?;
        if bytes_read == 0 {
            break;
        }
        let line = header.trim_end_matches(['\r', '\n']);
        if let Some((sha, obj_type, size)) = parse_batch_header(line) {
            let mut buf = vec![0u8; size];
            reader
                .read_exact(&mut buf)
                .map_err(|err| Error(format!("git cat-file --batch body read error: {err}")))?;
            let mut trailing = [0u8; 1];
            reader
                .read_exact(&mut trailing)
                .map_err(|err| Error(format!("git cat-file --batch newline read error: {err}")))?;
            if obj_type == "blob"
                && let Ok(text) = String::from_utf8(buf)
            {
                blobs.insert(sha.to_string(), text);
            }
        }
    }
    Ok(blobs)
}

fn parse_batch_header(line: &str) -> Option<(&str, &str, usize)> {
    let mut parts = line.split_whitespace();
    let sha = parts.next()?;
    let kind_or_missing = parts.next()?;
    if kind_or_missing == "missing" {
        return None;
    }
    let size = parts.next()?.parse::<usize>().ok()?;
    Some((sha, kind_or_missing, size))
}

struct TreeEntry<'a> {
    rel_path: &'a str,
    blob_sha: &'a str,
    is_ael: bool,
    is_ci: bool,
    lang: Option<knowledge::extract::Lang>,
}

fn collect_tree_entries(listing: &str) -> Vec<TreeEntry<'_>> {
    let mut entries = Vec::new();
    for line in listing.lines() {
        let Some((meta, rel_path)) = line.split_once('\t') else {
            continue;
        };
        if vendored(rel_path) {
            continue;
        }
        let blob_sha = meta.split_whitespace().nth(2).unwrap_or("");
        let is_ael = rel_path == AEL_SPEC_REL_PATH;
        let is_ci = !is_ael && projections::is_ci_or_verify_path(rel_path);
        let lang = if is_ael { None } else { language(rel_path) };
        if is_ael || is_ci || lang.is_some() {
            entries.push(TreeEntry {
                rel_path,
                blob_sha,
                is_ael,
                is_ci,
                lang,
            });
        }
    }
    entries
}

struct TreeScanner<'a> {
    spec: Option<&'a ArchitectureSpec>,
    components: BTreeMap<String, DiscoveredComponent>,
    aliases: BTreeMap<String, String>,
    raw_edges: BTreeMap<(String, String), BTreeSet<String>>,
    files: Vec<DiscoveredFile>,
    ael_raw: Option<String>,
    ci_files: Vec<(String, String)>,
}

impl<'a> TreeScanner<'a> {
    fn new(spec: Option<&'a ArchitectureSpec>) -> Self {
        let mut components = BTreeMap::new();
        let mut aliases = BTreeMap::new();
        if let Some(spec) = spec {
            seed_spec_components(spec, &mut components, &mut aliases);
        }
        Self {
            spec,
            components,
            aliases,
            raw_edges: BTreeMap::new(),
            files: Vec::new(),
            ael_raw: None,
            ci_files: Vec::new(),
        }
    }

    fn ingest_entry(&mut self, entry: &TreeEntry<'_>, cache: &mut GitDiffCache) -> Result<(), Error> {
        if entry.is_ael {
            self.ael_raw = cache.blobs.get(entry.blob_sha).cloned();
            return Ok(());
        }
        let Some(content) = cache.blobs.get(entry.blob_sha) else {
            return Ok(());
        };
        if entry.is_ci {
            self.ci_files.push((entry.rel_path.to_string(), content.clone()));
        }
        if let Some(lang) = entry.lang
            && let Some(parsed) = cache.parse_blob(entry.rel_path, entry.blob_sha, lang)?
        {
            self.ingest_parsed_file(entry.rel_path, entry.blob_sha.to_string(), parsed);
        }
        Ok(())
    }

    fn ingest_parsed_file(&mut self, rel_path: &str, blob_sha: String, parsed: ParsedBlobEntry) {
        let comp_id =
            component_for_rev_path(rel_path, self.spec, &mut self.components, &mut self.aliases);
        for module in &parsed.imports {
            let root_ident = module
                .trim_start_matches('@')
                .split([':', '/'])
                .next()
                .unwrap_or("");
            let Some(target) = self.aliases.get(root_ident) else {
                continue;
            };
            if target == &comp_id {
                continue;
            }
            self.raw_edges
                .entry((comp_id.clone(), target.clone()))
                .or_default()
                .insert(rel_path.to_string());
        }
        if let Some(comp) = self.components.get_mut(&comp_id) {
            comp.file_paths.push(rel_path.to_string());
            comp.symbols.extend(parsed.symbols.iter().cloned());
        }
        self.files.push(DiscoveredFile {
            rel_path: rel_path.to_string(),
            component_id: comp_id,
            blob_sha,
            content: parsed.content,
            symbols: parsed.symbols,
            imports: parsed.imports,
            constructs: parsed.constructs,
        });
    }

    fn finish(self) -> RevTreeData {
        RevTreeData {
            graph: DiscoveredGraph {
                components: self.components,
                files: self.files,
                raw_edges: self.raw_edges,
                cross_function_edges: Vec::new(),
                static_overlays: Vec::new(),
            },
            ael_raw: self.ael_raw,
            ci_files: self.ci_files,
        }
    }
}

fn seed_spec_components(
    spec: &ArchitectureSpec,
    components: &mut BTreeMap<String, DiscoveredComponent>,
    aliases: &mut BTreeMap<String, String>,
) {
    for rule in &spec.components {
        let root_path = rule
            .paths
            .first()
            .map_or_else(
                || rule.id.clone(),
                |pat| pat.trim_end_matches("/**").to_string(),
            );
        let folder = root_path.rsplit('/').next().unwrap_or(&root_path);
        aliases.insert(folder.to_string(), rule.id.clone());
        aliases.insert(folder.replace('-', "_"), rule.id.clone());

        let comp = DiscoveredComponent {
            id: rule.id.clone(),
            name: rule.name.clone(),
            layer: rule.layer,
            description: rule.description.clone(),
            root_path,
            file_paths: Vec::new(),
            symbols: Vec::new(),
            function_edges: Vec::new(),
        };
        components.insert(rule.id.clone(), comp);
    }
}

fn extract_git_tree_data(
    repo_root: &Path,
    rev: &str,
    spec: Option<&ArchitectureSpec>,
    cache: &mut GitDiffCache,
) -> Result<RevTreeData, Error> {
    let listing = git_stdout(repo_root, &["ls-tree", "-r", "--full-tree", rev])
        .ok_or_else(|| Error(format!("git ls-tree failed for {rev}")))?;
    let entries = collect_tree_entries(&listing);
    let shas: Vec<String> = entries.iter().map(|entry| entry.blob_sha.to_string()).collect();
    cache.prefetch_blobs(repo_root, &shas)?;
    let mut scanner = TreeScanner::new(spec);
    for entry in &entries {
        scanner.ingest_entry(entry, cache)?;
    }
    Ok(scanner.finish())
}

fn component_for_rev_path(
    rel_path: &str,
    spec: Option<&ArchitectureSpec>,
    components: &mut BTreeMap<String, DiscoveredComponent>,
    aliases: &mut BTreeMap<String, String>,
) -> String {
    if let Some(spec) = spec {
        for rule in &spec.components {
            if rule
                .paths
                .iter()
                .any(|pat| crate::discover::path_matches_glob(rel_path, pat))
            {
                return rule.id.clone();
            }
        }
    }
    let parts: Vec<&str> = rel_path.split('/').collect();
    let (group, root_path) =
        if parts.len() >= 2 && matches!(parts[0], "crates" | "packages" | "apps" | "services") {
            (parts[1].to_string(), format!("{}/{}", parts[0], parts[1]))
        } else if parts.len() >= 2 {
            (parts[0].to_string(), parts[0].to_string())
        } else {
            ("root".to_string(), ".".to_string())
        };
    let id = format!(
        "component.{}",
        group
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            })
            .collect::<String>()
    );
    components.entry(id.clone()).or_insert_with(|| {
        aliases.insert(group.clone(), id.clone());
        aliases.insert(group.replace('-', "_"), id.clone());
        DiscoveredComponent {
            id: id.clone(),
            name: group.clone(),
            layer: crate::discover::classify_layer(&group, &root_path),
            description: String::new(),
            root_path,
            file_paths: Vec::new(),
            symbols: Vec::new(),
            function_edges: Vec::new(),
        }
    });
    id
}

fn git_stdout(repo_root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).current_dir(repo_root).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|text| text.trim_end().to_string())
}

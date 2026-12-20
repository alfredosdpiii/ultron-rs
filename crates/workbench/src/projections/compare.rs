use super::*;

pub(super) struct ProjectionComparator<'a> {
    base: &'a ProjectionExtraction,
    head: &'a ProjectionExtraction,
    entities: Vec<ProjectionEntityDelta>,
    unmatched_base: Vec<&'a ProjectionEntity>,
    unmatched_head: Vec<&'a ProjectionEntity>,
    rename_map: BTreeMap<String, String>,
}

impl<'a> ProjectionComparator<'a> {
    fn new(base: &'a ProjectionExtraction, head: &'a ProjectionExtraction) -> Self {
        Self {
            base,
            head,
            entities: Vec::new(),
            unmatched_base: Vec::new(),
            unmatched_head: Vec::new(),
            rename_map: BTreeMap::new(),
        }
    }

    fn match_exact_ids(&mut self) {
        let base_map: BTreeMap<&str, &ProjectionEntity> = self
            .base
            .entities
            .iter()
            .map(|e| (e.id.as_str(), e))
            .collect();
        let head_map: BTreeMap<&str, &ProjectionEntity> = self
            .head
            .entities
            .iter()
            .map(|e| (e.id.as_str(), e))
            .collect();

        for (id, b) in &base_map {
            let Some(h) = head_map.get(id) else {
                self.unmatched_base.push(b);
                continue;
            };
            self.record_exact_match(b, h);
        }

        for (id, h) in &head_map {
            if !base_map.contains_key(id) {
                self.unmatched_head.push(h);
            }
        }
    }

    fn record_exact_match(&mut self, b: &ProjectionEntity, h: &ProjectionEntity) {
        let what_changed = diff_entity_fields(b, h);
        let status = if what_changed.is_empty() {
            DeltaStatus::Unchanged
        } else {
            DeltaStatus::Modified
        };
        self.entities.push(ProjectionEntityDelta {
            id: h.id.clone(),
            kind: h.kind.clone(),
            label: h.label.clone(),
            group: h.group.clone(),
            status,
            before: Some(b.clone()),
            after: Some(h.clone()),
            what_changed,
        });
    }

    fn resolve_renames(&mut self) {
        let mut candidates = self.score_rename_candidates();
        candidates.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let mut used_base = BTreeSet::new();
        let mut used_head = BTreeSet::new();
        for (_, bi, hi) in candidates {
            if used_base.contains(&bi) || used_head.contains(&hi) {
                continue;
            }
            used_base.insert(bi);
            used_head.insert(hi);
            self.record_rename(self.unmatched_base[bi], self.unmatched_head[hi]);
        }

        self.entities.extend(
            self.unmatched_base
                .iter()
                .enumerate()
                .filter(|(bi, _)| !used_base.contains(bi))
                .map(|(_, b)| make_unmatched_delta(b, DeltaStatus::Removed)),
        );
        self.entities.extend(
            self.unmatched_head
                .iter()
                .enumerate()
                .filter(|(hi, _)| !used_head.contains(hi))
                .map(|(_, h)| make_unmatched_delta(h, DeltaStatus::Added)),
        );
    }

    fn score_rename_candidates(&self) -> Vec<(usize, usize, usize)> {
        let mut out = Vec::new();
        for (bi, b) in self.unmatched_base.iter().enumerate() {
            self.score_base_candidates(bi, b, &mut out);
        }
        out
    }

    fn score_base_candidates(
        &self,
        bi: usize,
        base: &ProjectionEntity,
        out: &mut Vec<(usize, usize, usize)>,
    ) {
        for (hi, head) in self.unmatched_head.iter().enumerate() {
            if base.kind != head.kind {
                continue;
            }
            let score = rename_similarity_millis(base, head);
            if score >= 450 {
                out.push((score, bi, hi));
            }
        }
    }

    fn record_rename(&mut self, b: &ProjectionEntity, h: &ProjectionEntity) {
        self.rename_map.insert(b.id.clone(), h.id.clone());
        let mut what_changed = vec![FieldDiff {
            field: "id".to_string(),
            before: Some(b.id.clone()),
            after: Some(h.id.clone()),
        }];
        what_changed.extend(diff_entity_fields(b, h));
        self.entities.push(ProjectionEntityDelta {
            id: h.id.clone(),
            kind: h.kind.clone(),
            label: h.label.clone(),
            group: h.group.clone(),
            status: DeltaStatus::Renamed {
                previous_id: b.id.clone(),
            },
            before: Some(b.clone()),
            after: Some(h.clone()),
            what_changed,
        });
    }

    fn build_relation_deltas(&self) -> Vec<ProjectionRelationDelta> {
        let remap = |id: &str| {
            self.rename_map
                .get(id)
                .cloned()
                .unwrap_or_else(|| id.to_string())
        };
        let base_map: BTreeMap<(String, String, String), &ProjectionRelation> = self
            .base
            .relations
            .iter()
            .map(|r| ((remap(&r.source), remap(&r.target), r.kind.clone()), r))
            .collect();
        let head_map: BTreeMap<(String, String, String), &ProjectionRelation> = self
            .head
            .relations
            .iter()
            .map(|r| ((r.source.clone(), r.target.clone(), r.kind.clone()), r))
            .collect();

        let mut out: Vec<ProjectionRelationDelta> = head_map
            .iter()
            .map(|(key, h)| match base_map.get(key) {
                Some(b) => {
                    make_relation_delta(h, Some(b), Some(h), RelationDeltaStatus::Unchanged)
                }
                None => make_relation_delta(h, None, Some(h), RelationDeltaStatus::Added),
            })
            .collect();
        out.extend(
            base_map
                .iter()
                .filter(|(key, _)| !head_map.contains_key(*key))
                .map(|(_, b)| make_relation_delta(b, Some(b), None, RelationDeltaStatus::Removed)),
        );
        out
    }

    fn finish(mut self) -> ProjectionComparison {
        self.match_exact_ids();
        self.resolve_renames();
        let relations = self.build_relation_deltas();
        let summary = compute_summary(&self.entities, &relations);
        let rules = evaluate_projection_rules(self.head.kind, &self.entities, &relations);
        ProjectionComparison {
            kind: self.head.kind,
            title: self.head.title.clone(),
            description: self.head.description.clone(),
            base_rev: self.base.revision.clone(),
            head_rev: self.head.revision.clone(),
            entities: self.entities,
            relations,
            rules,
            summary,
        }
    }
}

/// Deterministically compares two extractions of the same projection, detecting renames, field-level diffs,
/// relation changes, and rule verdicts.
#[must_use]
pub fn compare_extractions(
    base: &ProjectionExtraction,
    head: &ProjectionExtraction,
) -> ProjectionComparison {
    ProjectionComparator::new(base, head).finish()
}

pub(super) fn rename_similarity_millis(a: &ProjectionEntity, b: &ProjectionEntity) -> usize {
    let label_a: BTreeSet<String> = split_ident_tokens(&a.label).into_iter().collect();
    let label_b: BTreeSet<String> = split_ident_tokens(&b.label).into_iter().collect();
    let label_inter = label_a.intersection(&label_b).count();
    if label_inter == 0 {
        return 0;
    }
    let label_union = label_a.union(&label_b).count();
    let label_jaccard_millis = (label_inter * 1000) / label_union;

    let ctx_a = entity_context_tokens(a);
    let ctx_b = entity_context_tokens(b);
    let ctx_union = ctx_a.union(&ctx_b).count();
    if ctx_union == 0 {
        return label_jaccard_millis;
    }
    let ctx_jaccard_millis = (ctx_a.intersection(&ctx_b).count() * 1000) / ctx_union;
    (label_jaccard_millis * 6 + ctx_jaccard_millis * 4) / 10
}

pub(super) fn entity_context_tokens(ent: &ProjectionEntity) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    if !ent.group.is_empty() {
        tokens.insert(format!("grp:{}", ent.group));
    }
    if let Some(file) = &ent.file {
        let base = file.rsplit('/').next().unwrap_or(file);
        tokens.insert(format!("file:{base}"));
    }
    for (k, v) in &ent.properties {
        let is_boilerplate =
            matches!(k.as_str(), "component" | "signature_kind" | "visibility" | "signature")
                || (k == "parent" && v.is_empty());
        if !is_boilerplate {
            tokens.insert(format!("prop:{k}={v}"));
        }
    }
    tokens
}

pub(super) fn split_ident_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && !cur.is_empty() {
                out.push(cur.to_ascii_lowercase());
                cur.clear();
            }
            cur.push(ch);
        } else if !cur.is_empty() {
            out.push(cur.to_ascii_lowercase());
            cur.clear();
        }
    }
    if !cur.is_empty() {
        out.push(cur.to_ascii_lowercase());
    }
    out
}

pub(super) fn diff_entity_fields(
    base: &ProjectionEntity,
    head: &ProjectionEntity,
) -> Vec<FieldDiff> {
    let mut diffs = Vec::new();
    if base.label != head.label {
        diffs.push(FieldDiff {
            field: "label".to_string(),
            before: Some(base.label.clone()),
            after: Some(head.label.clone()),
        });
    }
    if base.group != head.group {
        diffs.push(FieldDiff {
            field: "group".to_string(),
            before: Some(base.group.clone()),
            after: Some(head.group.clone()),
        });
    }
    if base.file != head.file {
        diffs.push(FieldDiff {
            field: "file".to_string(),
            before: base.file.clone(),
            after: head.file.clone(),
        });
    }
    let keys: BTreeSet<&str> = base
        .properties
        .keys()
        .chain(head.properties.keys())
        .map(String::as_str)
        .collect();
    for key in keys {
        let bv = base.properties.get(key);
        let hv = head.properties.get(key);
        if bv != hv {
            diffs.push(FieldDiff {
                field: key.to_string(),
                before: bv.cloned(),
                after: hv.cloned(),
            });
        }
    }
    diffs
}

pub(super) fn compute_summary(
    entities: &[ProjectionEntityDelta],
    relations: &[ProjectionRelationDelta],
) -> ProjectionDeltaSummary {
    let mut summary = ProjectionDeltaSummary::default();
    for ent in entities {
        match ent.status {
            DeltaStatus::Added => summary.added += 1,
            DeltaStatus::Removed => summary.removed += 1,
            DeltaStatus::Modified => summary.modified += 1,
            DeltaStatus::Renamed { .. } => summary.renamed += 1,
            DeltaStatus::Unchanged => summary.unchanged += 1,
        }
    }
    for rel in relations {
        match rel.status {
            RelationDeltaStatus::Added => summary.added_relations += 1,
            RelationDeltaStatus::Removed => summary.removed_relations += 1,
            RelationDeltaStatus::Unchanged => {}
        }
    }
    summary
}

pub(super) fn evaluate_projection_rules(
    kind: ProjectionKind,
    entities: &[ProjectionEntityDelta],
    relations: &[ProjectionRelationDelta],
) -> Vec<ProjectionRuleVerdict> {
    match kind {
        ProjectionKind::Architecture => vec![rule_no_new_forbid_violations(relations)],
        ProjectionKind::PublicApi => vec![
            rule_no_breaking_api_removals(entities),
            rule_no_auth_downgrade(entities),
        ],
        ProjectionKind::AelSpec => vec![rule_no_unowned_files(entities)],
        ProjectionKind::StateAndFlows => vec![rule_no_auth_downgrade(entities)],
        ProjectionKind::CiAndVerify => vec![rule_no_removed_verify_checks(entities)],
    }
}

pub(super) fn rule_no_breaking_api_removals(
    entities: &[ProjectionEntityDelta],
) -> ProjectionRuleVerdict {
    let affected: Vec<String> = entities
        .iter()
        .filter_map(|e| match &e.status {
            DeltaStatus::Removed => Some(e.id.clone()),
            DeltaStatus::Renamed { previous_id } => Some(previous_id.clone()),
            DeltaStatus::Added | DeltaStatus::Modified | DeltaStatus::Unchanged => None,
        })
        .collect();
    let passed = affected.is_empty();
    ProjectionRuleVerdict {
        rule_id: "no_breaking_api_removals".to_string(),
        title: "No Breaking Public API Removals".to_string(),
        passed,
        severity: if passed { "info" } else { "error" }.to_string(),
        message: if passed {
            "No exported symbols or routes were removed or renamed.".to_string()
        } else {
            format!(
                "{} public API symbol(s) or route(s) removed or renamed.",
                affected.len()
            )
        },
        affected_ids: affected,
    }
}

pub(super) fn rule_no_unowned_files(
    entities: &[ProjectionEntityDelta],
) -> ProjectionRuleVerdict {
    let affected: Vec<String> = entities
        .iter()
        .filter(|e| e.kind == "unowned_file" && e.status != DeltaStatus::Removed)
        .map(|e| e.id.clone())
        .collect();
    let passed = affected.is_empty();
    ProjectionRuleVerdict {
        rule_id: "no_unowned_files".to_string(),
        title: "No Unowned Source Files".to_string(),
        passed,
        severity: if passed { "info" } else { "warning" }.to_string(),
        message: if passed {
            "All source files are owned by an AEL component binding.".to_string()
        } else {
            format!("{} file(s) remain unowned in AEL spec.", affected.len())
        },
        affected_ids: affected,
    }
}

pub(super) fn rule_no_new_forbid_violations(
    relations: &[ProjectionRelationDelta],
) -> ProjectionRuleVerdict {
    let affected: Vec<String> = relations
        .iter()
        .filter(|r| r.status == RelationDeltaStatus::Added && r.kind == "divergent")
        .map(|r| r.id.clone())
        .collect();
    let passed = affected.is_empty();
    ProjectionRuleVerdict {
        rule_id: "no_new_forbid_violations".to_string(),
        title: "No New Boundary Violations".to_string(),
        passed,
        severity: if passed { "info" } else { "error" }.to_string(),
        message: if passed {
            "No new forbidden dependency edges introduced.".to_string()
        } else {
            format!("{} new forbidden boundary edge(s) detected.", affected.len())
        },
        affected_ids: affected,
    }
}

pub(super) fn rule_no_auth_downgrade(
    entities: &[ProjectionEntityDelta],
) -> ProjectionRuleVerdict {
    let affected: Vec<String> = entities
        .iter()
        .filter(|e| {
            let downgraded = e.what_changed.iter().any(|d| {
                d.field == PROP_PROTECTED
                    && d.before.as_deref() == Some(PROP_TRUE)
                    && d.after.as_deref() == Some(PROP_FALSE)
            });
            let added_unprotected = e.status == DeltaStatus::Added
                && (e.kind == "route" || e.kind == "auth_boundary")
                && e.after
                    .as_ref()
                    .and_then(|ent| ent.properties.get(PROP_PROTECTED))
                    .is_some_and(|v| v == PROP_FALSE);
            downgraded || added_unprotected
        })
        .map(|e| e.id.clone())
        .collect();
    let passed = affected.is_empty();
    ProjectionRuleVerdict {
        rule_id: "no_auth_downgrade".to_string(),
        title: "No Auth Protection Downgrades".to_string(),
        passed,
        severity: if passed { "info" } else { "error" }.to_string(),
        message: if passed {
            "All routes maintained or strengthened auth protection.".to_string()
        } else {
            format!(
                "{} route(s) lost auth protection or were added unprotected.",
                affected.len()
            )
        },
        affected_ids: affected,
    }
}

pub(super) fn rule_no_removed_verify_checks(
    entities: &[ProjectionEntityDelta],
) -> ProjectionRuleVerdict {
    let affected: Vec<String> = entities
        .iter()
        .filter(|e| e.status == DeltaStatus::Removed)
        .map(|e| e.id.clone())
        .collect();
    let passed = affected.is_empty();
    ProjectionRuleVerdict {
        rule_id: "no_removed_verify_checks".to_string(),
        title: "No Verification Checks Removed".to_string(),
        passed,
        severity: if passed { "info" } else { "warning" }.to_string(),
        message: if passed {
            "No CI jobs, formal specs, or verification suites were removed.".to_string()
        } else {
            format!("{} verification target(s) removed.", affected.len())
        },
        affected_ids: affected,
    }
}

pub(super) fn edge_status_str(status: EdgeStatus) -> &'static str {
    match status {
        EdgeStatus::Convergent => "convergent",
        EdgeStatus::Divergent => "divergent",
        EdgeStatus::Absent => "absent",
        EdgeStatus::Discovered => "discovered",
    }
}

pub(super) fn make_unmatched_delta(
    ent: &ProjectionEntity,
    status: DeltaStatus,
) -> ProjectionEntityDelta {
    let (before, after) = match status {
        DeltaStatus::Removed => (Some(ent.clone()), None),
        _ => (None, Some(ent.clone())),
    };
    ProjectionEntityDelta {
        id: ent.id.clone(),
        kind: ent.kind.clone(),
        label: ent.label.clone(),
        group: ent.group.clone(),
        status,
        before,
        after,
        what_changed: Vec::new(),
    }
}

pub(super) fn make_relation_delta(
    primary: &ProjectionRelation,
    before: Option<&ProjectionRelation>,
    after: Option<&ProjectionRelation>,
    status: RelationDeltaStatus,
) -> ProjectionRelationDelta {
    let what_changed = match (before, after) {
        (Some(b), Some(a)) if b.label != a.label => vec![FieldDiff {
            field: "label".to_string(),
            before: Some(b.label.clone()),
            after: Some(a.label.clone()),
        }],
        _ => Vec::new(),
    };
    ProjectionRelationDelta {
        id: primary.id.clone(),
        source: primary.source.clone(),
        target: primary.target.clone(),
        kind: primary.kind.clone(),
        label: primary.label.clone(),
        status,
        before: before.cloned(),
        after: after.cloned(),
        what_changed,
    }
}

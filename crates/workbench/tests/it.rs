#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;

use common::{TempDir, tempdir};
use ultron_json::{JsonValue, json_object, parse as parse_json, stringify_exact};
use workbench::capture::{CaptureConfig, CliCaptureTarget, capture_cli_overlays, render_terminal_svg};
use workbench::model::{EdgeStatus, OverlayKind, VerificationTier};
use workbench::{diff_revisions, pin_boundary_rule, scan_repo};

fn write_file(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
}

#[test]
fn discovers_repo_architecture() {
    let repo = TempDir::new().unwrap();
    let agent = TempDir::new().unwrap();

    write_file(
        repo.path(),
        "crates/api/Cargo.toml",
        r#"[package]
name = "demo-api"
description = "HTTP API layer"
[dependencies]
demo-storage = { path = "../storage" }
"#,
    );
    write_file(
        repo.path(),
        "crates/api/src/lib.rs",
        r#"
use demo_storage::Pager;

pub enum RequestState {
    Received,
    Validated,
    Responded,
}

impl RequestState {
    pub fn next(self) -> Self {
        match self {
            RequestState::Received => RequestState::Validated,
            RequestState::Validated => RequestState::Responded,
            RequestState::Responded => RequestState::Responded,
        }
    }
}

pub fn mount_routes() {
    let _ = router.route("/api/v1/health", get(health));
}
"#,
    );
    write_file(
        repo.path(),
        "crates/storage/Cargo.toml",
        r#"[package]
name = "demo-storage"
description = "Page storage engine"
"#,
    );
    write_file(
        repo.path(),
        "crates/storage/src/lib.rs",
        r"
pub struct Pager;

pub fn commit_page(valid: bool) {
    assert!(valid);
}
",
    );
    write_file(
        repo.path(),
        "specs/pager.tla",
        "---- MODULE pager ----\nCrashAtomicCommitInv == TRUE\n====",
    );

    let snapshot = scan_repo(repo.path(), agent.path(), true).unwrap();
    assert_eq!(snapshot.components.len(), 2);
    assert!(snapshot.health.all_checks_pass);
    assert!(
        snapshot.edges.iter().any(|e| e.source == "component.api"
            && e.target == "component.storage"
            && e.status == EdgeStatus::Convergent),
        "edges were: {:?}",
        snapshot.edges
    );
    assert!(
        snapshot
            .state_machines
            .iter()
            .any(|m| m.name == "RequestState" && m.states.len() == 3)
    );
    assert!(
        snapshot
            .invariants
            .iter()
            .any(|inv| inv.tier == VerificationTier::Proven && inv.title.contains("CrashAtomicCommitInv"))
    );
    assert!(
        snapshot
            .overlays
            .iter()
            .any(|ov| ov.kind == OverlayKind::BackendFlow && ov.route_or_command == "/api/v1/health")
    );

    let updated = pin_boundary_rule(
        repo.path(),
        agent.path(),
        "component.api",
        "component.storage",
        true,
    )
    .unwrap();
    assert!(!updated.health.all_checks_pass);
    assert_eq!(updated.health.violation_count, 1);
    assert!(
        updated.edges.iter().any(|e| e.source == "component.api"
            && e.target == "component.storage"
            && e.status == EdgeStatus::Divergent)
    );
}

#[test]
fn diff_revisions_between_commits() {
    let repo = TempDir::new().unwrap();
    let agent = TempDir::new().unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(repo.path())
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };

    git(&["init", "-b", "main"]);
    write_file(repo.path(), "crates/core/src/lib.rs", "pub fn boot() {}\n");
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);

    write_file(
        repo.path(),
        "crates/web/src/lib.rs",
        "use core::boot;\npub fn render() { boot(); }\n",
    );
    git(&["add", "."]);
    git(&["commit", "-m", "add web"]);

    let delta = diff_revisions(repo.path(), agent.path(), "HEAD~1", "HEAD").unwrap();
    assert!(delta.added_components.iter().any(|c| c == "component.web"));
    assert!(
        delta
            .added_edges
            .iter()
            .any(|e| e.source == "component.web" && e.target == "component.core")
    );
}

#[test]
fn captures_cli_svg_preview_overlay() {
    let repo = TempDir::new().unwrap();
    let assets = TempDir::new().unwrap();
    let cfg = CaptureConfig {
        cli_commands: vec![CliCaptureTarget {
            id: "echo-help".to_string(),
            component_id: "component.cli".to_string(),
            symbol_id: Some("crates/cli/src/lib.rs::run".to_string()),
            title: "demo --help".to_string(),
            command: "echo".to_string(),
            args: vec!["Usage: demo --json --verbose".to_string()],
        }],
        ..CaptureConfig::default()
    };
    let overlays = capture_cli_overlays(repo.path(), &cfg, assets.path()).unwrap();
    assert_eq!(overlays.len(), 1);
    assert!(overlays[0].cli_flags.iter().any(|flag| flag == "--json"));
    let svg_path = overlays[0].asset_path.as_deref().unwrap();
    let svg_text = fs::read_to_string(svg_path).unwrap();
    assert!(svg_text.contains("<svg"));
    assert!(render_terminal_svg("t", "a < b").contains("a &lt; b"));
}

#[test]
fn ael_parse_and_render_round_trip() {
    use workbench::ael::{AelEntityKind, AelPillar, parse_ael, render_ael};

    let source = concat!(
        r#"
# Intent pillar
ael.Assumption("fs_durable") {
    title = "Filesystem fsync durability",
    statement = "fsync persists written WAL frames across power loss.",
}

ael.Invariant("crash_atomic_commit") {
    title = "Crash-atomic page commits",
    category = "safety",
    statement = "Every committed transaction is atomic across sudden crashes.",
    description = """
Line one of description.
Line two with details.
""",
    scope = [ref.component("pager"), ref.component("pager").operation("commit")],
    assumes = [ref.assumption("fs_durable")],
    when = ["mode == wal"],
}

// Architecture pillar
ael.Interface("storage_api") {
    title = "Page Storage Interface",
    statement = "Provides transactional page reads and commits.",
}

ael.Component("pager") {
    title = "Pager",
    statement = "Manages durable WAL and page cache.",
    implements = [ref.interface("storage_api")],
}

ael.Component("api") {
    title = "HTTP API",
    statement = "Serves external JSON requests.",
    uses = [ael.Use(ref.component("pager"), purpose = "Read and commit pages", "#,
        r#"via = [ref.interface("storage_api")])],
    forbids = [ael.Forbid(ref.component("raw_disk"), reason = "Must go through pager")],
}

# Reasoning pillar
ael.Decision("wal_default") {
    title = "Default to WAL mode",
    statement = "Enable write-ahead logging on every database open.",
    rationale = "Allows concurrent readers without blocking writers.",
    governs = [ref.component("pager")],
}

impl.Bind(ref.component("pager")) {
    owns = [impl.Glob("crates/pager/**", purpose = "Pager implementation")],
    code = [impl.Symbol("commit_page", file = "crates/pager/src/lib.rs")],
}

impl.Bind(ref.invariant("crash_atomic_commit")) {
    verified_by = [impl.File("crates/pager/tests/crash.rs")],
}
"#,
    );

    let parsed = parse_ael(source).expect("valid AEL spec should parse");
    assert_eq!(parsed.entities.len(), 6);
    assert_eq!(parsed.bindings.len(), 2);

    let inv = parsed
        .entities
        .iter()
        .find(|e| e.id == "crash_atomic_commit")
        .expect("invariant present");
    assert_eq!(inv.kind, AelEntityKind::Invariant);
    assert_eq!(inv.pillar, AelPillar::Intent);
    assert_eq!(inv.category.as_deref(), Some("safety"));
    assert_eq!(inv.scope.len(), 2);
    assert_eq!(inv.scope[1].member.as_deref(), Some("operation:commit"));
    assert_eq!(inv.assumes.len(), 1);
    assert_eq!(inv.when_conditions, vec!["mode == wal".to_string()]);

    let api = parsed
        .entities
        .iter()
        .find(|e| e.id == "api")
        .expect("api component present");
    assert_eq!(api.uses.len(), 1);
    assert_eq!(api.uses[0].purpose, "Read and commit pages");
    assert_eq!(api.uses[0].via.len(), 1);
    assert_eq!(api.forbids.len(), 1);
    assert_eq!(api.forbids[0].reason, "Must go through pager");

    let rendered = render_ael(&parsed);
    let reparsed = parse_ael(&rendered).expect("rendered AEL should round-trip cleanly");
    assert_eq!(parsed.entities, reparsed.entities);
    assert_eq!(parsed.bindings, reparsed.bindings);

    for bad in [
        "ael.Component(",
        "ael.UnknownKind(\"x\") {}",
        "ael.Component(\"unterminated) { title = \"abc\" }",
        "impl.Bind(ref.component(\"x\")) { owns = [",
        "}}} ((( [[[ \"\"\"unclosed",
        "ael.Component(\"x\") { title = \"\\x",
    ] {
        assert!(parse_ael(bad).is_err(), "malformed input should fail: {bad}");
    }
}

#[test]
fn ael_audit_diagnostics_and_draft() {
    use workbench::ael::{AEL_SPEC_REL_PATH, AelDiagnosticKind, audit_ael, parse_ael};
    use workbench::discover::discover_working_tree;
    use workbench::draft_and_save_ael;

    let repo = TempDir::new().unwrap();
    let agent = TempDir::new().unwrap();

    let zero_spec = parse_ael(
        r#"
ael.Component("a") {
    title = "A",
    uses = [ael.Use(ref.component("b"), purpose = "calls b")],
    forbids = [ael.Forbid(ref.component("b"), reason = "cannot call b")],
}
ael.Component("b") { title = "B" }
ael.Invariant("unverified_inv") {
    title = "No tests yet",
    statement = "Must hold",
    scope = [ref.component("ghost")],
}
impl.Bind(ref.component("a")) {
    owns = [impl.Glob("missing_dir/**", purpose = "none")],
    code = [impl.Symbol("missing_fn", file = "crates/a/src/missing.rs")],
}
"#,
    )
    .unwrap();
    let empty_graph = discover_working_tree(repo.path(), None).unwrap();
    let zero_audit = audit_ael(repo.path(), &empty_graph, &zero_spec);
    assert!(
        zero_audit
            .diagnostics
            .iter()
            .any(|d| d.kind == AelDiagnosticKind::ContradictoryBoundary),
        "expected ContradictoryBoundary, got {:?}",
        zero_audit.diagnostics
    );
    assert!(
        zero_audit
            .diagnostics
            .iter()
            .any(|d| d.kind == AelDiagnosticKind::DanglingRef),
        "expected DanglingRef, got {:?}",
        zero_audit.diagnostics
    );
    assert!(
        zero_audit
            .diagnostics
            .iter()
            .any(|d| d.kind == AelDiagnosticKind::MissingBindingTarget),
        "expected MissingBindingTarget, got {:?}",
        zero_audit.diagnostics
    );
    assert!(
        zero_audit
            .diagnostics
            .iter()
            .any(|d| d.kind == AelDiagnosticKind::UnverifiedInvariant),
        "expected UnverifiedInvariant, got {:?}",
        zero_audit.diagnostics
    );

    write_file(
        repo.path(),
        "crates/api/src/lib.rs",
        "pub fn serve() {}\nfn internal_helper() {}\n",
    );
    write_file(repo.path(), "crates/orphan/src/lib.rs", "pub fn unowned_api() {}\n");
    let graph = discover_working_tree(repo.path(), None).unwrap();
    let partial_spec = parse_ael(
        r#"
ael.Component("api") { title = "API" }
impl.Bind(ref.component("api")) {
    owns = [impl.Glob("crates/api/**", purpose = "API crate")],
}
"#,
    )
    .unwrap();
    let partial_audit = audit_ael(repo.path(), &graph, &partial_spec);
    assert_eq!(partial_audit.total_files, 2);
    assert_eq!(partial_audit.owned_files, 1);
    assert_eq!(
        partial_audit.unowned_files,
        vec!["crates/orphan/src/lib.rs".to_string()]
    );
    assert!(
        partial_audit
            .diagnostics
            .iter()
            .any(|d| d.kind == AelDiagnosticKind::UnownedFile)
    );
    assert!(partial_audit.total_public_symbols >= 2);
    assert!(partial_audit.owned_public_symbols < partial_audit.total_public_symbols);

    let saved_snap = draft_and_save_ael(repo.path(), agent.path()).unwrap();
    if workbench::ael_cli::resolve_ael_bin().is_some() {
        assert!(repo.path().join(".ael/kcl.mod").exists());
        assert!(repo.path().join(".ael/system.k").exists());
    } else {
        assert!(repo.path().join(AEL_SPEC_REL_PATH).exists());
    }
    let ael = saved_snap.ael.expect("snapshot should include AEL audit");
    assert!(ael.spec_present);
    assert_eq!(ael.owned_files, ael.total_files);
    assert!(ael.unowned_files.is_empty());
}

#[test]
fn detects_tear_invariants() {
    let repo = TempDir::new().unwrap();
    let agent = TempDir::new().unwrap();

    write_file(
        repo.path(),
        "crates/ledger/src/pbt.rs",
        r#"
#[tear_pbt::test]
pub fn balance_never_negative() {
    let _ = tear_pbt::property("balance");
}
"#,
    );
    write_file(
        repo.path(),
        "apps/sim/account.tear.ts",
        r#"
import { defineSystem } from "@anomaly/tear";
export const sys = defineSystem({});
"#,
    );
    write_file(
        repo.path(),
        "apps/sim/order.system.ts",
        "export function runModel() { return true; }
",
    );

    let snapshot = scan_repo(repo.path(), agent.path(), false).unwrap();
    let pbt = snapshot
        .invariants
        .iter()
        .find(|inv| inv.id == "inv:tear_pbt:crates/ledger/src/pbt.rs")
        .expect("expected Tear Rust PBT invariant");
    assert_eq!(pbt.tier, VerificationTier::Tested);
    assert_eq!(pbt.check_command.as_deref(), Some("cargo test"));

    let mbt = snapshot
        .invariants
        .iter()
        .find(|inv| inv.id == "inv:tear_mbt:apps/sim/account.tear.ts")
        .expect("expected Tear TS MBT invariant");
    assert_eq!(mbt.tier, VerificationTier::Tested);
    assert_eq!(mbt.check_command.as_deref(), Some("tear test apps/sim/account.tear.ts"));

    let sys_mbt = snapshot
        .invariants
        .iter()
        .find(|inv| inv.id == "inv:tear_mbt:apps/sim/order.system.ts")
        .expect("expected *.system.ts Tear MBT invariant");
    assert_eq!(sys_mbt.tier, VerificationTier::Tested);
    assert_eq!(
        sys_mbt.check_command.as_deref(),
        Some("tear test apps/sim/order.system.ts")
    );
}

#[test]
fn compare_projections_rules() {
    use std::collections::BTreeMap;
    use workbench::projections::{
        DeltaStatus,
        ProjectionEntity,
        ProjectionExtraction,
        ProjectionKind,
        ProjectionRelation,
        compare_extractions,
    };

    let props = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    };

    let base = ProjectionExtraction {
        kind: ProjectionKind::PublicApi,
        title: "Public API".to_string(),
        description: "Public symbols and routes".to_string(),
        revision: "base".to_string(),
        entities: vec![
            ProjectionEntity {
                id: "crates/api/src/lib.rs::create_order".to_string(),
                kind: "function".to_string(),
                label: "create_order".to_string(),
                group: "component.api".to_string(),
                file: Some("crates/api/src/lib.rs".to_string()),
                line: Some(10),
                properties: props(&[
                    ("component", "component.api"),
                    ("visibility", "public"),
                    ("signature_kind", "function"),
                ]),
            },
            ProjectionEntity {
                id: "crates/api/src/lib.rs::delete_legacy".to_string(),
                kind: "function".to_string(),
                label: "delete_legacy".to_string(),
                group: "component.api".to_string(),
                file: Some("crates/api/src/lib.rs".to_string()),
                line: Some(25),
                properties: props(&[("component", "component.api"), ("visibility", "public")]),
            },
            ProjectionEntity {
                id: "route:POST:/orders".to_string(),
                kind: "route".to_string(),
                label: "POST /orders".to_string(),
                group: "component.api".to_string(),
                file: Some("crates/api/src/lib.rs".to_string()),
                line: Some(40),
                properties: props(&[("protected", "true"), ("guards", "require_auth")]),
            },
        ],
        relations: vec![ProjectionRelation {
            id: "route:POST:/orders->crates/api/src/lib.rs::create_order".to_string(),
            source: "route:POST:/orders".to_string(),
            target: "crates/api/src/lib.rs::create_order".to_string(),
            kind: "handles".to_string(),
            label: "handles".to_string(),
            properties: BTreeMap::new(),
        }],
    };

    let head = ProjectionExtraction {
        kind: ProjectionKind::PublicApi,
        title: "Public API".to_string(),
        description: "Public symbols and routes".to_string(),
        revision: "head".to_string(),
        entities: vec![
            ProjectionEntity {
                id: "crates/api/src/lib.rs::create_order_v2".to_string(),
                kind: "function".to_string(),
                label: "create_order_v2".to_string(),
                group: "component.api".to_string(),
                file: Some("crates/api/src/lib.rs".to_string()),
                line: Some(12),
                properties: props(&[
                    ("component", "component.api"),
                    ("visibility", "public"),
                    ("signature_kind", "function"),
                ]),
            },
            ProjectionEntity {
                id: "route:POST:/orders".to_string(),
                kind: "route".to_string(),
                label: "POST /orders".to_string(),
                group: "component.api".to_string(),
                file: Some("crates/api/src/lib.rs".to_string()),
                line: Some(40),
                properties: props(&[("protected", "false"), ("guards", "")]),
            },
        ],
        relations: vec![ProjectionRelation {
            id: "route:POST:/orders->crates/api/src/lib.rs::create_order_v2".to_string(),
            source: "route:POST:/orders".to_string(),
            target: "crates/api/src/lib.rs::create_order_v2".to_string(),
            kind: "handles".to_string(),
            label: "handles".to_string(),
            properties: BTreeMap::new(),
        }],
    };

    let cmp = compare_extractions(&base, &head);
    assert_eq!(
        cmp.summary.renamed, 1,
        "expected create_order -> create_order_v2 rename: {:?}",
        cmp.entities
    );
    assert_eq!(cmp.summary.removed, 1, "expected delete_legacy removal");
    assert_eq!(cmp.summary.modified, 1, "expected POST /orders modification");

    let renamed = cmp
        .entities
        .iter()
        .find(|e| e.id == "crates/api/src/lib.rs::create_order_v2")
        .unwrap();
    assert_eq!(
        renamed.status,
        DeltaStatus::Renamed {
            previous_id: "crates/api/src/lib.rs::create_order".to_string()
        }
    );
    assert!(!renamed.what_changed.is_empty());

    let modified = cmp.entities.iter().find(|e| e.id == "route:POST:/orders").unwrap();
    assert_eq!(modified.status, DeltaStatus::Modified);
    assert!(
        modified.what_changed.iter().any(|d| d.field == "protected"
            && d.before.as_deref() == Some("true")
            && d.after.as_deref() == Some("false")),
        "expected explicit field diff on protected: {:?}",
        modified.what_changed
    );

    let breaking = cmp
        .rules
        .iter()
        .find(|r| r.rule_id == "no_breaking_api_removals")
        .expect("no_breaking_api_removals rule verdict");
    assert!(
        !breaking.passed,
        "expected breaking API removal verdict: {:?}",
        cmp.rules
    );
    assert!(
        breaking
            .affected_ids
            .iter()
            .any(|id| id == "crates/api/src/lib.rs::delete_legacy"),
        "expected removed symbol in affected_ids: {:?}",
        breaking.affected_ids
    );
    assert!(
        breaking
            .affected_ids
            .iter()
            .any(|id| id == "crates/api/src/lib.rs::create_order"),
        "expected renamed previous symbol in affected_ids: {:?}",
        breaking.affected_ids
    );
    assert!(
        cmp.rules.iter().any(|r| r.rule_id == "no_auth_downgrade" && !r.passed),
        "expected auth downgrade verdict: {:?}",
        cmp.rules
    );
}

#[test]
fn compare_projections_across_commits() {
    use workbench::compare_projection;
    use workbench::projections::ProjectionKind;

    let repo = TempDir::new().unwrap();
    let agent = TempDir::new().unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(repo.path())
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };

    git(&["init", "-b", "main"]);
    write_file(repo.path(), "crates/core/src/lib.rs", "pub fn alpha() {}\n");
    write_file(
        repo.path(),
        ".github/workflows/ci.yml",
        "name: CI\non: [push]\njobs:\n  test:\n    runs-on: ubuntu-latest\n",
    );
    git(&["add", "."]);
    git(&["commit", "-m", "v1"]);

    write_file(
        repo.path(),
        "crates/core/src/lib.rs",
        "pub fn alpha() {}\npub fn beta() {}\n",
    );
    write_file(
        repo.path(),
        ".github/workflows/ci.yml",
        concat!(
            "name: CI\non: [push]\njobs:\n",
            "  test:\n    runs-on: ubuntu-latest\n",
            "  lint:\n    needs: test\n    runs-on: ubuntu-latest\n",
        ),
    );
    git(&["add", "."]);
    git(&["commit", "-m", "v2"]);

    let snap = scan_repo(repo.path(), agent.path(), false).unwrap();
    assert_eq!(snap.projections.len(), 5);

    let delta = diff_revisions(repo.path(), agent.path(), "HEAD~1", "HEAD").unwrap();
    assert_eq!(delta.projections.len(), 5);

    let api_cmp = compare_projection(
        repo.path(),
        agent.path(),
        "HEAD~1",
        "HEAD",
        ProjectionKind::PublicApi,
    )
    .unwrap();
    assert!(
        api_cmp.entities.iter().any(|e| e.label == "beta"),
        "expected beta symbol in PublicApi projection comparison: {:?}",
        api_cmp.entities
    );

    let ci_cmp = compare_projection(
        repo.path(),
        agent.path(),
        "HEAD~1",
        "HEAD",
        ProjectionKind::CiAndVerify,
    )
    .unwrap();
    assert!(
        ci_cmp.entities.iter().any(|e| e.label.contains("lint")),
        "expected lint job in CiAndVerify projection comparison: {:?}",
        ci_cmp.entities
    );
}

#[test]
fn public_api_projection_diffs() {
    use workbench::compare_projection;
    use workbench::projections::{DeltaStatus, ProjectionKind};

    let repo = TempDir::new().unwrap();
    let agent = TempDir::new().unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(repo.path())
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };

    git(&["init", "-b", "main"]);
    write_file(
        repo.path(),
        "crates/core/src/lib.rs",
        "pub fn delete_all_users() {}
pub fn create_order() {}
pub fn compute(x: i32) -> i32 {
    x
}
",
    );
    git(&["add", "."]);
    git(&["commit", "-m", "v1"]);

    write_file(
        repo.path(),
        "crates/core/src/lib.rs",
        "pub fn render_chart() {}
pub fn create_order() {}
pub fn compute(x: i32) -> i32 {
    x
}
",
    );
    git(&["add", "."]);
    git(&["commit", "-m", "v2"]);

    write_file(
        repo.path(),
        "crates/core/src/lib.rs",
        "pub fn render_chart() {}
pub fn create_order_v2() {}
pub fn compute(x: i32) -> i32 {
    x
}
",
    );
    git(&["add", "."]);
    git(&["commit", "-m", "v3"]);

    write_file(
        repo.path(),
        "crates/core/src/lib.rs",
        "pub fn render_chart() {}
pub fn create_order_v2() {}
pub fn compute(x: i64, y: i64) -> i64 {
    x + y
}
",
    );
    git(&["add", "."]);
    git(&["commit", "-m", "v4"]);

    let replace_cmp = compare_projection(
        repo.path(),
        agent.path(),
        "HEAD~3",
        "HEAD~2",
        ProjectionKind::PublicApi,
    )
    .unwrap();
    assert_eq!(
        replace_cmp.summary.removed, 1,
        "unrelated replacement must remove old symbol: {:?}",
        replace_cmp.entities
    );
    assert_eq!(
        replace_cmp.summary.added, 1,
        "unrelated replacement must add new symbol: {:?}",
        replace_cmp.entities
    );
    assert_eq!(
        replace_cmp.summary.renamed, 0,
        "delete_all_users -> render_chart must never be classified as renamed: {:?}",
        replace_cmp.entities
    );
    let replace_rule = replace_cmp
        .rules
        .iter()
        .find(|r| r.rule_id == "no_breaking_api_removals")
        .expect("no_breaking_api_removals verdict");
    assert!(
        !replace_rule.passed,
        "unrelated replacement must fail no_breaking_api_removals: {replace_rule:?}"
    );
    assert!(
        replace_rule
            .affected_ids
            .iter()
            .any(|id| id.contains("delete_all_users")),
        "expected delete_all_users in affected_ids: {:?}",
        replace_rule.affected_ids
    );

    let rename_cmp = compare_projection(
        repo.path(),
        agent.path(),
        "HEAD~2",
        "HEAD~1",
        ProjectionKind::PublicApi,
    )
    .unwrap();
    assert_eq!(
        rename_cmp.summary.renamed, 1,
        "create_order -> create_order_v2 must be detected as renamed: {:?}",
        rename_cmp.entities
    );
    let rename_rule = rename_cmp
        .rules
        .iter()
        .find(|r| r.rule_id == "no_breaking_api_removals")
        .expect("no_breaking_api_removals verdict");
    assert!(
        !rename_rule.passed,
        "public API rename must fail no_breaking_api_removals: {rename_rule:?}"
    );
    assert!(
        rename_rule.affected_ids.iter().any(|id| id.ends_with("create_order")),
        "expected old create_order ID in affected_ids: {:?}",
        rename_rule.affected_ids
    );

    let sig_cmp = compare_projection(
        repo.path(),
        agent.path(),
        "HEAD~1",
        "HEAD",
        ProjectionKind::PublicApi,
    )
    .unwrap();
    assert_eq!(
        sig_cmp.summary.modified, 1,
        "signature change must be detected as modified: {:?}",
        sig_cmp.entities
    );
    let modified = sig_cmp
        .entities
        .iter()
        .find(|e| e.label == "compute")
        .expect("compute entity");
    assert_eq!(modified.status, DeltaStatus::Modified);
    assert!(
        modified.what_changed.iter().any(|d| {
            d.field == "signature"
                && d.before.as_deref() == Some("pub fn compute(x: i32) -> i32")
                && d.after.as_deref() == Some("pub fn compute(x: i64, y: i64) -> i64")
        }),
        "expected signature FieldDiff on compute: {:?}",
        modified.what_changed
    );
}

#[test]
fn ael_cli_json_parsers() {
    use workbench::ael::{AelDiagnosticKind, AelEntityKind};
    use workbench::ael_cli::{
        parse_check_json,
        parse_contract_json,
        parse_inspect_all_json,
        parse_map_json,
        parse_reconcile_json,
    };

    let inspect_json = r#"{
      "view": "query",
      "matches": [
        {
          "entity": {
            "key": { "kind": "component", "id": "storage" },
            "title": "Storage subsystem",
            "statement": "Owns WAL persistence.",
            "body": {
              "Component": {
                "forbids": [
                  {
                    "target": { "kind": "component", "id": "http" },
                    "reason": "Storage must not import HTTP."
                  }
                ],
                "implements": [{ "kind": "interface", "id": "wal_api" }]
              }
            }
          },
          "impl_binding": {
            "owns": ["src/storage/**"],
            "code": [{ "kind": "symbol", "name": "append", "file": "src/storage/wal.ts" }],
            "verifiers": ["tests/wal.test.ts", { "name": "test_wal", "file": "tests/wal.rs" }]
          }
        },
        {
          "entity": {
            "key": { "kind": "decision", "id": "use_wal" },
            "title": "Use local WAL",
            "statement": "Persist locally.",
            "rationale": "Low latency durability.",
            "body": {
              "Decision": {
                "governs": [{ "kind": "component", "id": "storage" }]
              }
            }
          }
        }
      ]
    }"#;

    let (entities, bindings) = parse_inspect_all_json(inspect_json).expect("valid inspect JSON");
    assert_eq!(entities.len(), 2);
    assert_eq!(entities[0].kind, AelEntityKind::Component);
    assert_eq!(entities[0].forbids.len(), 1);
    assert_eq!(entities[0].forbids[0].target.id, "http");
    assert_eq!(entities[1].kind, AelEntityKind::Decision);
    assert_eq!(entities[1].rationale, "Low latency durability.");
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].owns[0].pattern, "src/storage/**");
    assert_eq!(bindings[0].code[0].symbol, "append");
    assert_eq!(bindings[0].verified_by.len(), 2);

    assert!(parse_inspect_all_json("not json").is_err());
    assert!(parse_inspect_all_json("{}").is_err());

    let check_json = r#"{
      "strict": false,
      "status": "evaluated",
      "diagnostics": [
        {
          "severity": "error",
          "rule": "arch/forbidden-dep",
          "message": "forbidden import",
          "entity": { "kind": "component", "id": "storage" },
          "loc": { "file": "src/storage/wal.ts", "line": 1 },
          "fix_in_code": "Remove import.",
          "escalate_hint": "Revise forbids.",
          "doc": "ael doc arch/forbidden-dep"
        },
        {
          "severity": "warning",
          "rule": "drift/needs-lock",
          "message": "Run ael lock.",
          "entity": null,
          "loc": null
        }
      ],
      "coverage": { "modeled_public_symbols": 2, "total_public_symbols": 4 },
      "coverage_label": "public TypeScript symbols"
    }"#;

    let checked = parse_check_json(check_json).expect("valid check JSON");
    assert_eq!(checked.status, "evaluated");
    assert_eq!(checked.modeled_public_symbols, 2);
    assert_eq!(checked.total_public_symbols, 4);
    assert_eq!(checked.coverage_label.as_deref(), Some("public TypeScript symbols"));
    assert_eq!(checked.diagnostics.len(), 2);
    assert_eq!(checked.diagnostics[0].kind, AelDiagnosticKind::ContradictoryBoundary);
    assert_eq!(checked.diagnostics[0].rule.as_deref(), Some("arch/forbidden-dep"));
    assert_eq!(checked.diagnostics[0].line, Some(1));
    assert_eq!(checked.diagnostics[0].fix_in_code.as_deref(), Some("Remove import."));
    assert_eq!(checked.diagnostics[1].kind, AelDiagnosticKind::CliRule);
    assert!(parse_check_json("{").is_err());

    let reconcile_json = r#"{
      "owned_files": 5,
      "unowned_files": 2,
      "unowned_prefixes": { "total": 2, "items": ["scripts/", { "prefix": "docs/" }] }
    }"#;
    let rec = parse_reconcile_json(reconcile_json).expect("valid reconcile JSON");
    assert_eq!(rec.owned_files, 5);
    assert_eq!(rec.unowned_files, 2);
    assert_eq!(rec.unowned_prefixes, vec!["scripts/", "docs/"]);
    assert!(parse_reconcile_json("{}").is_err());

    assert_eq!(parse_map_json(r#"{"lock_status": "ok"}"#).as_deref(), Some("ok"));
    assert_eq!(parse_map_json(r#"{"lock_status": "present"}"#).as_deref(), Some("ok"));
    assert_eq!(
        parse_map_json(r#"{"lock_status": "missing"}"#).as_deref(),
        Some("missing")
    );
    assert_eq!(parse_map_json("broken"), None);

    let contract_json = r#"{
      "corpus_status": "complete",
      "items": [
        {
          "status": "ok",
          "file": "src/storage/wal.ts",
          "contract": {
            "owners": [{ "entity": "component.storage", "glob": "src/storage/**", "primary": true }],
            "forbids": [{ "target": "component.http", "reason": "No HTTP in storage." }],
            "invariants": [{ "entity": "invariant.append_only_wal", "title": "Append-only WAL" }]
          }
        }
      ]
    }"#;
    let contract = parse_contract_json("src/storage/wal.ts", contract_json, "# Contract".to_string());
    assert!(contract.available);
    assert_eq!(contract.owners, vec!["component.storage (src/storage/**)"]);
    assert_eq!(contract.forbids, vec!["component.http: No HTTP in storage."]);
    assert_eq!(contract.invariants, vec!["invariant.append_only_wal: Append-only WAL"]);

    let bad_contract = parse_contract_json("src/x.ts", "not-json", String::new());
    assert!(!bad_contract.available);
    assert!(bad_contract.error.is_some());
}

#[test]
fn ael_cli_draft_check_lock() {
    if workbench::ael_cli::resolve_ael_bin().is_none() {
        return;
    }

    let repo = TempDir::new().unwrap();
    let agent = TempDir::new().unwrap();

    write_file(
        repo.path(),
        "src/storage/wal.ts",
        "export function append(entry: string): number {\n    return entry.length;\n}\n",
    );
    write_file(
        repo.path(),
        "src/http/routes.ts",
        concat!(
            "import { append } from \"../storage/wal\";\n",
            "export function handle(body: string): number {\n",
            "    return append(body);\n",
            "}\n",
        ),
    );
    write_file(
        repo.path(),
        ".ultron/architecture.toml",
        r#"
[project]
name = "ael-e2e"

[[components]]
id = "storage"
name = "Storage"
layer = "storage_infra"
paths = ["src/storage/**"]
forbids = ["http"]

[[components]]
id = "http"
name = "HTTP"
layer = "api_flow"
paths = ["src/http/**"]
uses = ["storage"]
"#,
    );

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .status()
            .expect("git command should run");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init"]);
    git(&["config", "user.email", "test@ultron.local"]);
    git(&["config", "user.name", "Ultron Test"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);

    let drafted_snap = workbench::draft_and_save_ael(repo.path(), agent.path())
        .expect("draft_and_save_ael");
    assert!(repo.path().join(".ael/kcl.mod").is_file(), ".ael/kcl.mod must exist");
    assert!(repo.path().join(".ael/system.k").is_file(), ".ael/system.k must exist");

    let drafted_ael = drafted_snap.ael.expect("snapshot must include ael audit");
    assert_eq!(drafted_ael.engine, "ael-cli");
    assert!(drafted_ael.spec_present);
    assert!(drafted_ael.cli_available);
    assert!(
        !drafted_ael
            .diagnostics
            .iter()
            .any(|d| matches!(d.rule.as_deref(), Some("ael/check-failed" | "ael/inspect-failed"))),
        "generated .ael/system.k must evaluate cleanly: {:?}",
        drafted_ael.diagnostics
    );

    git(&["add", ".ael/kcl.mod", ".ael/.gitignore", ".ael/system.k"]);
    git(&["commit", "-m", "add ael spec"]);

    write_file(
        repo.path(),
        "src/storage/wal.ts",
        concat!(
            "import { handle } from \"../http/routes\";\n",
            "export function append(entry: string): number {\n",
            "    return handle(entry);\n",
            "}\n",
        ),
    );

    let violation_snap = workbench::run_ael_check(repo.path(), agent.path(), false)
        .expect("run_ael_check");
    let violation_ael = violation_snap.ael.expect("violation snapshot ael");
    let forbidden = violation_ael
        .diagnostics
        .iter()
        .find(|d| d.rule.as_deref() == Some("arch/forbidden-dep"))
        .expect("expected arch/forbidden-dep diagnostic");
    assert_eq!(forbidden.line, Some(1));
    assert!(forbidden.fix_in_code.is_some(), "expected fix_in_code hint");
    assert!(forbidden.escalate_hint.is_some(), "expected escalate_hint");

    let contract = workbench::get_ael_file_contract(repo.path(), "src/storage/wal.ts");
    assert!(contract.available, "contract should be available: {contract:?}");
    assert!(!contract.owners.is_empty(), "contract owners should be populated");
    assert!(!contract.forbids.is_empty(), "contract forbids should be populated");

    let locked_snap = workbench::run_ael_lock(repo.path(), agent.path()).expect("run_ael_lock");
    assert!(repo.path().join(".ael/ael.lock").is_file(), ".ael/ael.lock must exist");
    let locked_ael = locked_snap.ael.expect("locked snapshot ael");
    assert_eq!(locked_ael.lock_status.as_deref(), Some("ok"));
}

#[test]
fn batch_read_git_blobs() {
    let repo = TempDir::new().unwrap();
    write_file(
        repo.path(),
        "src/alpha.rs",
        "pub fn alpha() -> i32 { 1 }
",
    );
    write_file(
        repo.path(),
        "src/beta.rs",
        "pub fn beta() -> i32 { 2 }
",
    );
    std::fs::create_dir_all(repo.path().join("assets")).unwrap();
    std::fs::write(repo.path().join("assets/icon.bin"), [0xff, 0xfe, 0x00, 0x80, 0x81]).unwrap();

    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .output()
            .expect("git command should run");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init"]);
    git(&["config", "user.email", "test@ultron.local"]);
    git(&["config", "user.name", "Ultron Test"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);

    let alpha_sha = git(&["rev-parse", "HEAD:src/alpha.rs"]);
    let beta_sha = git(&["rev-parse", "HEAD:src/beta.rs"]);
    let bin_sha = git(&["rev-parse", "HEAD:assets/icon.bin"]);
    let missing_sha = "0000000000000000000000000000000000000000".to_string();

    let empty = workbench::diff::batch_read_git_blobs(repo.path(), &[]).unwrap();
    assert!(empty.is_empty());

    let blobs = workbench::diff::batch_read_git_blobs(
        repo.path(),
        &[
            alpha_sha.clone(),
            beta_sha.clone(),
            alpha_sha.clone(),
            bin_sha.clone(),
            missing_sha.clone(),
        ],
    )
    .unwrap();
    assert_eq!(
        blobs.get(&alpha_sha).map(String::as_str),
        Some(
            "pub fn alpha() -> i32 { 1 }
"
        )
    );
    assert_eq!(
        blobs.get(&beta_sha).map(String::as_str),
        Some(
            "pub fn beta() -> i32 { 2 }
"
        )
    );
    assert!(!blobs.contains_key(&bin_sha), "non-UTF-8 binary blob must be skipped");
    assert!(!blobs.contains_key(&missing_sha), "missing SHA must be skipped");

    let mut large_batch = Vec::with_capacity(2048);
    large_batch.push(alpha_sha.clone());
    for i in 0..2047u32 {
        large_batch.push(format!("{i:040x}"));
    }
    let large_result = workbench::diff::batch_read_git_blobs(repo.path(), &large_batch).unwrap();
    assert_eq!(
        large_result.get(&alpha_sha).map(String::as_str),
        Some(
            "pub fn alpha() -> i32 { 1 }
"
        )
    );
}

#[test]
fn revision_diff_reuses_blob_cache() {
    use workbench::compare_projection;
    use workbench::projections::ProjectionKind;

    let repo = TempDir::new().unwrap();
    let agent = TempDir::new().unwrap();

    write_file(
        repo.path(),
        "src/core/unchanged.rs",
        "pub fn keep_me() -> bool { true }
",
    );
    write_file(
        repo.path(),
        "src/core/mod.rs",
        "pub fn v1() -> i32 { 1 }
",
    );
    write_file(
        repo.path(),
        "src/legacy/old.rs",
        "pub fn obsolete() {}
",
    );
    std::fs::create_dir_all(repo.path().join("src/core")).unwrap();
    std::fs::write(repo.path().join("src/core/blob.rs"), [0x80, 0x81, 0xff, 0x00]).unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .status()
            .expect("git command should run");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init"]);
    git(&["config", "user.email", "test@ultron.local"]);
    git(&["config", "user.name", "Ultron Test"]);
    git(&["add", "."]);
    git(&["commit", "-m", "commit 1"]);

    write_file(
        repo.path(),
        "src/core/mod.rs",
        "pub fn v1() -> i32 { 1 }
pub fn v2() -> i32 { 2 }
",
    );
    write_file(
        repo.path(),
        "src/api/handler.rs",
        "pub fn handle_request() -> i32 { 200 }
",
    );
    std::fs::remove_file(repo.path().join("src/legacy/old.rs")).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-m", "commit 2"]);

    let delta = diff_revisions(repo.path(), agent.path(), "HEAD~1", "HEAD").expect("diff_revisions");
    assert!(delta.changed_files.iter().any(|p| p == "src/core/mod.rs"));
    assert!(delta.changed_files.iter().any(|p| p == "src/api/handler.rs"));
    assert!(delta.changed_files.iter().any(|p| p == "src/legacy/old.rs"));
    assert!(
        !delta.changed_files.iter().any(|p| p == "src/core/unchanged.rs"),
        "unchanged file should not appear in changed_files"
    );

    let api_cmp = compare_projection(
        repo.path(),
        agent.path(),
        "HEAD~1",
        "HEAD",
        ProjectionKind::PublicApi,
    )
    .expect("compare_projection");
    assert!(
        api_cmp.entities.iter().any(|e| e.label == "v2")
            && api_cmp.entities.iter().any(|e| e.label == "handle_request"),
        "expected added public API symbols in projection comparison: {:?}",
        api_cmp.entities
    );
    assert!(
        api_cmp.entities.iter().any(|e| e.label == "obsolete"),
        "expected deleted symbol `obsolete` in projection comparison: {:?}",
        api_cmp.entities
    );
}
#[test]
fn ael_scan_and_kcl_anchors() {
    use std::collections::{BTreeMap, BTreeSet};
    use workbench::ael_cli::{
        parse_scan_indexed_files_json,
        render_official_kcl_for_indexed_files,
    };
    use workbench::discover::{DiscoveredComponent, DiscoveredGraph, bootstrap_spec};
    use workbench::model::ArchLayer;
    use workbench::spec::{ArchitectureSpec, ComponentRule};

    let scan_json = r#"{
        "groups": {
            "items": [
                {"group": "./config.ts"},
                {"group": "src/main.tsx"},
                {"group": "src/http/routes.ts"},
                {"group": ""}
            ]
        }
    }"#;
    let indexed = parse_scan_indexed_files_json(scan_json).expect("valid scan JSON");
    assert_eq!(
        indexed,
        BTreeSet::from([
            "config.ts".to_string(),
            "src/http/routes.ts".to_string(),
            "src/main.tsx".to_string(),
        ])
    );
    assert!(
        parse_scan_indexed_files_json("{}").is_err(),
        "missing groups must return Err"
    );
    assert!(
        parse_scan_indexed_files_json("not json").is_err(),
        "malformed JSON must return Err"
    );

    let mk_comp = |id: &str, root: &str, files: &[&str]| DiscoveredComponent {
        id: id.to_string(),
        name: id.to_string(),
        layer: ArchLayer::DomainFsm,
        description: format!("{id} component"),
        root_path: root.to_string(),
        file_paths: files.iter().map(|s| (*s).to_string()).collect(),
        symbols: Vec::new(),
        function_edges: Vec::new(),
    };

    let mut components = BTreeMap::new();
    components.insert("root".to_string(), mk_comp("root", ".", &["config.ts"]));
    components.insert("main".to_string(), mk_comp("main", "src/main.tsx", &["src/main.tsx"]));
    components.insert("http".to_string(), mk_comp("http", "src/http", &["src/http/routes.ts"]));
    components.insert("api".to_string(), mk_comp("api", "api", &["api/app.ex"]));
    components.insert("tests".to_string(), mk_comp("tests", "tests", &["tests/app.test.ts"]));

    let graph = DiscoveredGraph {
        components,
        files: Vec::new(),
        raw_edges: BTreeMap::new(),
        cross_function_edges: Vec::new(),
        static_overlays: Vec::new(),
    };

    let bootstrapped = bootstrap_spec(&graph);
    let main_rule = bootstrapped
        .components
        .iter()
        .find(|c| c.id == "main")
        .expect("main rule");
    assert_eq!(
        main_rule.paths,
        vec!["src/main.tsx".to_string()],
        "single-file component must not append /**"
    );
    let http_rule = bootstrapped
        .components
        .iter()
        .find(|c| c.id == "http")
        .expect("http rule");
    assert_eq!(
        http_rule.paths,
        vec!["src/http/**".to_string()],
        "directory component keeps /**"
    );

    let spec = ArchitectureSpec {
        version: 1,
        strict_boundaries: false,
        cross_cutting: Vec::new(),
        components: vec![
            ComponentRule {
                id: "root".to_string(),
                name: "Root".to_string(),
                layer: ArchLayer::DomainFsm,
                description: "Root".to_string(),
                paths: vec!["./**".to_string()],
                uses: Vec::new(),
                forbids: Vec::new(),
            },
            ComponentRule {
                id: "main".to_string(),
                name: "Main".to_string(),
                layer: ArchLayer::DomainFsm,
                description: "Main".to_string(),
                paths: vec!["src/main.tsx/**".to_string()],
                uses: Vec::new(),
                forbids: Vec::new(),
            },
            ComponentRule {
                id: "http".to_string(),
                name: "HTTP".to_string(),
                layer: ArchLayer::ApiFlow,
                description: "HTTP".to_string(),
                paths: vec!["src/http/**".to_string()],
                uses: Vec::new(),
                forbids: Vec::new(),
            },
            ComponentRule {
                id: "api".to_string(),
                name: "API".to_string(),
                layer: ArchLayer::ApiFlow,
                description: "API".to_string(),
                paths: vec!["api/**".to_string()],
                uses: Vec::new(),
                forbids: Vec::new(),
            },
            ComponentRule {
                id: "tests".to_string(),
                name: "Tests".to_string(),
                layer: ArchLayer::DomainFsm,
                description: "Tests".to_string(),
                paths: vec!["tests/**".to_string()],
                uses: Vec::new(),
                forbids: Vec::new(),
            },
        ],
        invariants: Vec::new(),
    };

    let kcl = render_official_kcl_for_indexed_files(&graph, Some(&spec), &[], Some(&indexed));
    assert!(
        kcl.contains(r#"impl.glob("src/main.tsx")"#),
        "single-file glob must strip trailing /**:\n{kcl}"
    );
    assert!(
        !kcl.contains(r#"impl.glob("src/main.tsx/**")"#),
        "broken single-file /** glob must not appear:\n{kcl}"
    );
    assert!(
        !kcl.contains(r#"impl.glob("**")"#),
        "root component must never emit **:\n{kcl}"
    );
    assert!(
        kcl.contains(r#"impl.glob("config.ts")"#),
        "root component must bind exact root-level indexed file:\n{kcl}"
    );
    assert!(
        kcl.contains(r#"ael.Component("api")"#) && kcl.contains(r#"ael.Component("tests")"#),
        "unindexed components must retain ael.Component declarations:\n{kcl}"
    );
    assert!(
        !kcl.contains(r#"impl.Bind(ref.component("api"))"#)
            && !kcl.contains(r#"impl.Bind(ref.component("tests"))"#),
        "unindexed components must omit broken impl.Bind blocks:\n{kcl}"
    );

    let nested_only = BTreeSet::from(["src/main.tsx".to_string(), "src/http/routes.ts".to_string()]);
    let kcl_no_root = render_official_kcl_for_indexed_files(&graph, Some(&spec), &[], Some(&nested_only));
    assert!(
        !kcl_no_root.contains(r#"impl.Bind(ref.component("root"))"#),
        "root component with no root-level indexed files must omit impl.Bind:\n{kcl_no_root}"
    );
}

#[test]
fn ael_cli_mixed_repo_draft() {
    let Some(ael_bin) = workbench::ael_cli::resolve_ael_bin() else {
        return;
    };

    let repo = TempDir::new().unwrap();
    let agent = TempDir::new().unwrap();

    write_file(repo.path(), "config.ts", "export const APP_ENV = \"prod\";\n");
    write_file(
        repo.path(),
        "src/main.tsx",
        concat!(
            "import { route } from \"./http/routes\";\n",
            "export function start(): string {\n",
            "    return route();\n",
            "}\n",
        ),
    );
    write_file(
        repo.path(),
        "src/http/routes.ts",
        "export function route(): string {\n    return \"/health\";\n}\n",
    );
    write_file(
        repo.path(),
        "api/app.ex",
        "defmodule Api.App do\n  def health, do: :ok\nend\n",
    );
    write_file(
        repo.path(),
        "tests/app.test.ts",
        "export function testHealth(): boolean {\n    return true;\n}\n",
    );
    write_file(
        repo.path(),
        ".ultron/architecture.toml",
        r#"
[project]
name = "mixed-ael-e2e"

[[components]]
id = "root"
name = "Root"
layer = "domain_fsm"
paths = ["./**"]

[[components]]
id = "main"
name = "Main"
layer = "domain_fsm"
paths = ["src/main.tsx/**"]
uses = ["http"]

[[components]]
id = "http"
name = "HTTP"
layer = "api_flow"
paths = ["src/http/**"]

[[components]]
id = "api"
name = "API"
layer = "api_flow"
paths = ["api/**"]

[[components]]
id = "tests"
name = "Tests"
layer = "domain_fsm"
paths = ["tests/**"]
"#,
    );

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .status()
            .expect("git command should run");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init"]);
    git(&["config", "user.email", "test@ultron.local"]);
    git(&["config", "user.name", "Ultron Test"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);

    let snap = workbench::draft_and_save_ael(repo.path(), agent.path()).expect("draft_and_save_ael");
    let ael = snap.ael.expect("snapshot must include ael audit");
    assert_eq!(ael.engine, "ael-cli");
    assert_eq!(
        ael.lock_status.as_deref(),
        Some("ok"),
        "expected locked status, diagnostics: {:?}",
        ael.diagnostics
    );
    assert!(repo.path().join(".ael/ael.lock").is_file(), ".ael/ael.lock must exist");
    assert!(
        !ael.diagnostics
            .iter()
            .any(|d| d.rule.as_deref() == Some("bind/broken-anchor")),
        "expected zero bind/broken-anchor diagnostics: {:?}",
        ael.diagnostics
    );

    let reconcile_out = Command::new(&ael_bin)
        .arg("--root")
        .arg(repo.path())
        .arg("--no-daemon")
        .args(["reconcile", "--json"])
        .output()
        .expect("run ael reconcile --json");
    assert!(
        reconcile_out.status.success(),
        "ael reconcile failed: {}",
        String::from_utf8_lossy(&reconcile_out.stderr)
    );
    let reconcile_text = String::from_utf8(reconcile_out.stdout).expect("reconcile utf8");
    let reconcile = parse_json(&reconcile_text).expect("parse reconcile JSON");
    assert_eq!(
        reconcile.get("multi_owned_files").and_then(JsonValue::as_u64),
        Some(0),
        "expected zero multi_owned_files: {reconcile}"
    );
    assert_eq!(
        reconcile.get("unowned_files").and_then(JsonValue::as_u64),
        Some(0),
        "expected zero unowned_files: {reconcile}"
    );
}

#[test]
fn desktop_scan_auto_inits_ael() {
    if workbench::ael_cli::resolve_ael_bin().is_none() {
        return;
    }

    let repo = TempDir::new().unwrap();
    let agent = TempDir::new().unwrap();

    write_file(
        repo.path(),
        "src/main.ts",
        concat!(
            "import { route } from \"./http/routes\";\n",
            "export function start(): string {\n",
            "    return route();\n",
            "}\n",
        ),
    );
    write_file(
        repo.path(),
        "src/http/routes.ts",
        "export function route(): string {\n    return \"/health\";\n}\n",
    );

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(repo.path())
            .args(args)
            .status()
            .expect("git command should run");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init"]);
    git(&["config", "user.email", "test@ultron.local"]);
    git(&["config", "user.name", "Ultron Test"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);

    let plain = workbench::scan_repo(repo.path(), agent.path(), true).expect("plain scan_repo");
    assert!(
        !repo.path().join(".ael/kcl.mod").exists(),
        "plain scan_repo must not auto-initialize .ael/kcl.mod"
    );
    assert_eq!(
        plain.ael.as_ref().map(|a| a.engine.as_str()),
        Some("builtin"),
        "plain scan_repo without .ael/ must use builtin engine"
    );

    let desktop_opts = workbench::ScanOptions {
        write_spec_if_missing: true,
        auto_init_ael: true,
        accept_spec_changes: false,
    };
    let snap = workbench::scan_repo_with_options(repo.path(), agent.path(), desktop_opts)
        .expect("desktop scan_repo_with_options");
    assert!(repo.path().join(".ael/kcl.mod").is_file(), ".ael/kcl.mod must exist");
    assert!(repo.path().join(".ael/system.k").is_file(), ".ael/system.k must exist");
    assert!(repo.path().join(".ael/ael.lock").is_file(), ".ael/ael.lock must exist");

    let ael = snap.ael.expect("desktop snapshot must include ael audit");
    assert_eq!(ael.engine, "ael-cli");
    assert!(ael.spec_present, "expected spec_present == true");
    assert_eq!(
        ael.lock_status.as_deref(),
        Some("ok"),
        "expected lock_status == Some(\"ok\"), diagnostics: {:?}",
        ael.diagnostics
    );
    assert!(
        !ael.diagnostics
            .iter()
            .any(|d| matches!(d.rule.as_deref(), Some("bind/broken-anchor" | "model/readonly-spec"))),
        "expected zero bind/broken-anchor or model/readonly-spec diagnostics: {:?}",
        ael.diagnostics
    );

    let system_k_path = repo.path().join(".ael/system.k");
    let marker = "\n# preserve-existing-system-k\n";
    let mut updated = fs::read_to_string(&system_k_path).expect("read .ael/system.k");
    updated.push_str(marker);
    fs::write(&system_k_path, &updated).expect("write marker to .ael/system.k");

    let second = workbench::scan_repo_with_options(repo.path(), agent.path(), desktop_opts)
        .expect("second desktop scan_repo_with_options");
    let after = fs::read_to_string(&system_k_path).expect("re-read .ael/system.k");
    assert!(
        after.contains(marker),
        "re-running desktop scan with auto_init_ael must preserve existing .ael/system.k"
    );
    assert_eq!(
        second.ael.as_ref().map(|a| a.engine.as_str()),
        Some("ael-cli"),
        "second desktop scan must still use ael-cli"
    );
}

fn http_exchange(
    addr: std::net::SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String, Vec<u8>) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(addr).expect("connect test http server");
    let mut req = format!(
        "{method} {target} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(k);
        req.push_str(": ");
        req.push_str(v);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).expect("write request headers");
    stream.write_all(body).expect("write request body");
    stream.flush().expect("flush request");

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read http response");
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http response header separator");
    let head = String::from_utf8_lossy(&raw[..sep]).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("parse status code");
    (status, head, raw[sep + 4..].to_vec())
}

fn post_rpc(addr: std::net::SocketAddr, payload: &JsonValue) -> (u16, JsonValue) {
    let body = stringify_exact(payload).into_bytes();
    let (status, _, resp_body) =
        http_exchange(addr, "POST", "/api/rpc", &[("Content-Type", "application/json")], &body);
    let resp_text = String::from_utf8(resp_body).expect("rpc response utf8");
    let json = parse_json(&resp_text).expect("parse rpc json response");
    (status, json)
}

#[test]
fn http_server_spa_rpc_and_assets() {
    let root = TempDir::new().unwrap();
    let repo_dir = root.path().join("repo");
    let agent_dir = root.path().join("agent");
    let dist_dir = root.path().join("dist");
    fs::create_dir_all(&repo_dir).unwrap();
    fs::create_dir_all(&agent_dir).unwrap();
    fs::create_dir_all(&dist_dir).unwrap();

    write_file(root.path(), "secret.txt", "top-secret-outside-root");
    write_file(
        &dist_dir,
        "index.html",
        "<!doctype html><html><body>workbench</body></html>",
    );
    write_file(
        &repo_dir,
        "crates/demo/Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_file(&repo_dir, "crates/demo/src/lib.rs", "pub fn answer() -> u32 { 42 }\n");
    let overlay_png = agent_dir.join("knowledge/overlays/repo/shot.png");
    fs::create_dir_all(overlay_png.parent().unwrap()).unwrap();
    let png_bytes = [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    fs::write(&overlay_png, png_bytes).unwrap();

    let server = workbench::serve::start_server(workbench::serve::ServeConfig {
        bind_addr: "127.0.0.1:0".to_string(),
        default_repo: repo_dir.clone(),
        agent_dir,
        dist_dir,
    })
    .expect("start_server");
    let addr = server.addr();

    let (status, head, body) = http_exchange(addr, "GET", "/", &[], &[]);
    assert_eq!(status, 200, "GET / must return 200");
    assert!(
        head.to_ascii_lowercase().contains("content-type: text/html"),
        "expected text/html: {head}"
    );
    assert!(
        String::from_utf8_lossy(&body).contains("workbench"),
        "expected index.html body"
    );

    let (trav_status, _, _) = http_exchange(addr, "GET", "/../secret.txt", &[], &[]);
    assert!(
        matches!(trav_status, 403 | 404),
        "GET /../secret.txt must be blocked, got {trav_status}"
    );

    let (health_status, _, health_body) = http_exchange(addr, "GET", "/api/health", &[], &[]);
    assert_eq!(health_status, 200, "GET /api/health must return 200");
    let health_text = String::from_utf8(health_body).expect("health utf8");
    let health = parse_json(&health_text).expect("parse health json");
    assert_eq!(health.get("ok").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(health.get("mode").and_then(JsonValue::as_str), Some("http"));
    assert_eq!(
        health.get("default_repo").and_then(JsonValue::as_str),
        Some(repo_dir.to_string_lossy().as_ref())
    );

    let (csrf_status, _, _) = http_exchange(
        addr,
        "POST",
        "/api/rpc",
        &[("Content-Type", "text/plain")],
        br#"{"method":"get_default_repo"}"#,
    );
    assert_eq!(
        csrf_status, 415,
        "POST /api/rpc without application/json must return 415"
    );

    let (repo_status, repo_val) = post_rpc(addr, &json_object! { "method" => "get_default_repo" });
    assert_eq!(repo_status, 200);
    assert_eq!(repo_val.as_str(), Some(repo_dir.to_string_lossy().as_ref()));

    let (snap_status, snap_val) = post_rpc(
        addr,
        &json_object! { "method" => "load_snapshot", "params" => json_object! {} },
    );
    assert_eq!(snap_status, 200, "load_snapshot failed: {snap_val}");
    assert_eq!(snap_val.get("repo_name").and_then(JsonValue::as_str), Some("repo"));

    let (src_status, src_val) = post_rpc(
        addr,
        &json_object! {
            "method" => "read_source_file",
            "params" => json_object! { "relPath" => "crates/demo/src/lib.rs" }
        },
    );
    assert_eq!(src_status, 200);
    assert!(
        src_val.as_str().is_some_and(|s| s.contains("answer() -> u32 { 42 }")),
        "unexpected source content: {src_val}"
    );

    let (bad_src_status, bad_src_val) = post_rpc(
        addr,
        &json_object! {
            "method" => "read_source_file",
            "params" => json_object! { "relPath" => "../secret.txt" }
        },
    );
    assert_eq!(
        bad_src_status, 403,
        "read_source_file traversal must return 403: {bad_src_val}"
    );

    let (asset_rpc_status, asset_url_val) = post_rpc(
        addr,
        &json_object! {
            "method" => "read_asset_data_url",
            "params" => json_object! { "assetPath" => overlay_png.to_string_lossy().into_owned() }
        },
    );
    assert_eq!(asset_rpc_status, 200, "read_asset_data_url failed: {asset_url_val}");
    let asset_url = asset_url_val.as_str().expect("asset url string");
    let (asset_status, asset_head, asset_body) = http_exchange(addr, "GET", asset_url, &[], &[]);
    assert_eq!(asset_status, 200, "GET allowed asset must return 200");
    assert!(asset_head.to_ascii_lowercase().contains("content-type: image/png"));
    assert_eq!(asset_body, png_bytes);

    let (etc_status, _, _) = http_exchange(addr, "GET", "/api/asset?path=%2Fetc%2Fpasswd", &[], &[]);
    assert_eq!(
        etc_status, 403,
        "GET /api/asset?path=/etc/passwd must be rejected with 403"
    );

    server.shutdown();
}

fn git_ok(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_git_repo(dir: &std::path::Path) {
    git_ok(dir, &["init", "-b", "main"]);
    git_ok(dir, &["config", "user.email", "reviewer@example.com"]);
    git_ok(dir, &["config", "user.name", "Reviewer"]);
}

#[test]
fn review_scope_resolution() {
    let tmp = tempdir().expect("tempdir");
    let remote = tmp.path().join("origin.git");
    let repo = tmp.path().join("repo");
    let agent = tmp.path().join("agent");
    std::fs::create_dir_all(&remote).expect("mkdir remote");
    std::fs::create_dir_all(&repo).expect("mkdir repo");

    git_ok(&remote, &["init", "--bare", "-b", "main"]);
    init_git_repo(&repo);
    write_file(&repo, "src/core.ts", "export function boot() { return 1; }\n");
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-m", "chore: initial commit"]);
    git_ok(
        &repo,
        &["remote", "add", "origin", remote.to_str().expect("remote path")],
    );
    git_ok(&repo, &["push", "-u", "origin", "main"]);
    git_ok(&repo, &["remote", "set-head", "origin", "main"]);
    let merge_base = git_ok(&repo, &["rev-parse", "HEAD"]);

    git_ok(&repo, &["checkout", "-b", "feat/payments"]);
    write_file(
        &repo,
        "src/payments.ts",
        "export function pay(amount: number) { return amount > 0; }\n",
    );
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-m", "feat(payments): add base payment helper"]);

    write_file(
        &repo,
        "src/receipts.ts",
        "export function renderReceipt(id: string) { return `receipt:${id}`; }\n",
    );
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-m", "feat(receipts): render visit receipts"]);
    let head_sha = git_ok(&repo, &["rev-parse", "HEAD"]);
    git_ok(&repo, &["update-ref", "refs/pull/42/head", &head_sha]);

    write_file(
        &repo,
        "src/payments.ts",
        concat!(
            "export function pay(amount: number) { ",
            "if (amount <= 0) throw new Error('invalid'); return true; }\n",
        ),
    );
    git_ok(&repo, &["add", "src/payments.ts"]);
    write_file(
        &repo,
        "src/receipts.ts",
        "export function renderReceipt(id: string) { return `v2:${id}`; }\n",
    );
    write_file(&repo, "local-secret.env", "API_KEY=do-not-read\n");

    let default_session =
        workbench::load_review_session(&repo, &agent, workbench::review::ReviewScopeRequest::default())
            .expect("load default branch review session");
    assert_eq!(
        default_session.availability,
        workbench::review::ReviewAvailability::Available
    );
    assert_eq!(default_session.scope.kind, workbench::review::ReviewScopeKind::Branch);
    assert_eq!(
        default_session.scope.resolved_base_sha.as_deref(),
        Some(merge_base.as_str())
    );
    assert_eq!(
        default_session.scope.resolved_head_sha.as_deref(),
        Some(head_sha.as_str())
    );
    assert_eq!(
        default_session.commits.len(),
        2,
        "branch scope should include 2 commits ahead of origin/HEAD"
    );
    assert!(
        default_session
            .available_refs
            .iter()
            .any(|r| r.ref_name == "refs/pull/42/head"),
        "local PR ref must be discoverable without external calls"
    );

    let latest_session = workbench::load_review_session(
        &repo,
        &agent,
        workbench::review::ReviewScopeRequest {
            kind: Some(workbench::review::ReviewScopeKind::Latest),
            ..Default::default()
        },
    )
    .expect("load latest review session");
    assert_eq!(latest_session.commits.len(), 1);
    assert_eq!(latest_session.changed_file_count, 1);
    assert_eq!(latest_session.stories[0].files[0].path, "src/receipts.ts");

    let wt_session = workbench::load_review_session(
        &repo,
        &agent,
        workbench::review::ReviewScopeRequest {
            kind: Some(workbench::review::ReviewScopeKind::WorkingTree),
            ..Default::default()
        },
    )
    .expect("load working tree review session");
    assert_eq!(
        wt_session.availability,
        workbench::review::ReviewAvailability::Available
    );
    let wt_files: std::collections::BTreeMap<_, _> = wt_session
        .stories
        .iter()
        .flat_map(|s| s.files.iter())
        .map(|f| (f.path.clone(), f.worktree_state))
        .collect();
    assert_eq!(
        wt_files.get("src/payments.ts"),
        Some(&Some(workbench::review::WorktreeChangeState::Staged))
    );
    assert_eq!(
        wt_files.get("src/receipts.ts"),
        Some(&Some(workbench::review::WorktreeChangeState::Unstaged))
    );
    assert!(
        !wt_files.contains_key("local-secret.env"),
        "working tree scope must only diff tracked staged/unstaged files, never arbitrary untracked files"
    );

    let ref_session = workbench::load_review_session(
        &repo,
        &agent,
        workbench::review::ReviewScopeRequest {
            kind: Some(workbench::review::ReviewScopeKind::LocalRef),
            base_rev: Some("origin/main".to_string()),
            head_rev: Some("refs/pull/42/head".to_string()),
        },
    )
    .expect("load local PR ref review session");
    assert_eq!(
        ref_session.availability,
        workbench::review::ReviewAvailability::Available
    );
    assert_eq!(ref_session.commits.len(), 2);
}

#[test]
fn review_unavailable_states() {
    let tmp = tempdir().expect("tempdir");
    let non_git = tmp.path().join("plain-dir");
    let agent = tmp.path().join("agent");
    std::fs::create_dir_all(&non_git).expect("mkdir");
    write_file(&non_git, "src/lib.rs", "pub fn ok() {}\n");

    let non_git_session =
        workbench::load_review_session(&non_git, &agent, workbench::review::ReviewScopeRequest::default())
            .expect("non-git returns structured unavailable state");
    assert_eq!(
        non_git_session.availability,
        workbench::review::ReviewAvailability::Unavailable
    );
    assert!(non_git_session.unavailable_reason.is_some());
    assert!(non_git_session.stories.is_empty());

    let single_repo = tmp.path().join("single");
    std::fs::create_dir_all(&single_repo).expect("mkdir");
    init_git_repo(&single_repo);
    write_file(&single_repo, "src/app.ts", "export const v = 1;\n");
    git_ok(&single_repo, &["add", "."]);
    git_ok(&single_repo, &["commit", "-m", "init"]);

    let bad_custom = workbench::load_review_session(
        &single_repo,
        &agent,
        workbench::review::ReviewScopeRequest {
            kind: Some(workbench::review::ReviewScopeKind::Custom),
            base_rev: Some("does-not-exist-ref".to_string()),
            head_rev: Some("HEAD".to_string()),
        },
    )
    .expect("bad custom ref returns structured unavailable state");
    assert_eq!(
        bad_custom.availability,
        workbench::review::ReviewAvailability::Unavailable
    );
    assert!(bad_custom.unavailable_reason.is_some());
}

#[test]
fn review_story_detail_extraction() {
    let tmp = tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let agent = tmp.path().join("agent");
    std::fs::create_dir_all(&repo).expect("mkdir");
    init_git_repo(&repo);

    write_file(
        &repo,
        "src/billing.ts",
        concat!(
            "export async function recordInvoice(db: any, row: any) {\n",
            "  return db.execute('INSERT INTO invoices VALUES (1)');\n",
            "}\n",
        ),
    );
    write_file(
        &repo,
        "src/payments.ts",
        concat!(
            "export function formatCurrency(n: number) {\n",
            "  return `$${n.toFixed(2)}`;\n",
            "}\n\n",
            "export async function submitPackagePayment(method: string | null, amount: number) {\n",
            "  try {\n",
            "    if (!method) return null;\n",
            "    return { ok: true, amount };\n",
            "  } catch {\n",
            "    return null;\n",
            "  }\n",
            "}\n",
        ),
    );
    write_file(
        &repo,
        "src/checkout.ts",
        concat!(
            "import { submitPackagePayment } from './payments';\n",
            "export async function completeVisit(method: string | null, amount: number) {\n",
            "  return submitPackagePayment(method, amount);\n",
            "}\n",
        ),
    );
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-m", "chore: baseline billing and payments"]);

    write_file(
        &repo,
        "src/payments.ts",
        concat!(
            "export function formatCurrency(n: number) {\n",
            "  return `$${n.toFixed(2)}`;\n",
            "}\n\n",
            "export async function submitPackagePayment(method: string | null, amount: number) {\n",
            "  if (!method) {\n",
            "    throw new Error('Payment method is required');\n",
            "  }\n",
            "  const res = await fetch('/api/payments', ",
            "{ method: 'POST', body: JSON.stringify({ method, amount }) });\n",
            "  if (!res.ok) {\n",
            "    throw new Error('Payment submission failed');\n",
            "  }\n",
            "  return res.json();\n",
            "}\n",
        ),
    );
    write_file(
        &repo,
        "tests/payments.test.ts",
        concat!(
            "import { submitPackagePayment } from '../src/payments';\n",
            "test('rejects missing payment method', async () => {\n",
            "  await expect(submitPackagePayment(null, 50)).rejects.toThrow('Payment method');\n",
            "});\n",
        ),
    );
    git_ok(&repo, &["add", "."]);
    git_ok(
        &repo,
        &[
            "commit",
            "-m",
            concat!(
                "fix(visits): prevent silent drop of package payments\n\n",
                "- Throw when payment method is missing instead of returning null.\n",
                "- Submit payment via POST /api/payments and rethrow failures.",
            ),
        ],
    );

    let ael_available = workbench::ael_cli::resolve_ael_bin().is_some();
    if ael_available {
        let init = Command::new("ael")
            .arg("--root")
            .arg(&repo)
            .arg("init")
            .output()
            .expect("ael init");
        assert!(
            init.status.success(),
            "ael init failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        write_file(
            &repo,
            ".ael/system.k",
            concat!(
                "import ael\nimport ael.ref\nimport ael.impl\n\n",
                "ael.Component(\"payments_core\") {\n",
                "    title = \"Payments Core\"\n",
                "    statement = \"Validates and posts treatment package payments.\"\n",
                "    preserves = [ref.invariant(\"payment_method_required\")]\n",
                "}\n",
                "ael.Operation(ref.component(\"payments_core\"), \"submit_package_payment\") {\n",
                "    title = \"Submit package payment\"\n",
                "    statement = \"Posts a package payment.\"\n",
                "}\n",
                "ael.Invariant(\"payment_method_required\") {\n",
                "    title = \"Payment method required\"\n",
                "    statement = \"Package payment submission must reject missing payment method.\"\n",
                "    category = \"consistency\"\n",
                "    scope = [ref.component(\"payments_core\").operation(\"submit_package_payment\")]\n",
                "}\n",
                "impl.Bind(ref.component(\"payments_core\")) {\n",
                "    owns = [impl.glob(\"src/payments.ts\")]\n",
                "}\n",
                "impl.Bind(ref.component(\"payments_core\").operation(\"submit_package_payment\")) {\n",
                "    code = [impl.symbol(\"submitPackagePayment\", file=\"src/payments.ts\")]\n",
                "}\n",
            ),
        );
    }

    let session = workbench::load_review_session(
        &repo,
        &agent,
        workbench::review::ReviewScopeRequest {
            kind: Some(workbench::review::ReviewScopeKind::Latest),
            ..Default::default()
        },
    )
    .expect("load latest review session");
    assert_eq!(session.availability, workbench::review::ReviewAvailability::Available);
    assert!(!session.stories.is_empty());
    let story = &session.stories[0];
    assert!(
        story.intent.contains("prevent silent drop") || story.title.contains("prevent silent drop"),
        "story intent must be grounded in commit message: title={} intent={}",
        story.title,
        story.intent
    );

    let detail = workbench::load_review_story_detail(
        &repo,
        &agent,
        workbench::review::ReviewScopeRequest {
            kind: Some(workbench::review::ReviewScopeKind::Latest),
            ..Default::default()
        },
        &story.id,
    )
    .expect("load story detail");

    assert!(
        detail.changed_symbols.iter().any(|s| s.name == "submitPackagePayment"),
        "changed symbols must include intersecting submitPackagePayment: {:?}",
        detail.changed_symbols
    );
    assert!(
        !detail.changed_symbols.iter().any(|s| s.name == "formatCurrency"),
        "untouched formatCurrency in same file must not be listed as changed"
    );

    let pay_diff = detail
        .file_diffs
        .iter()
        .find(|f| f.path == "src/payments.ts")
        .expect("payments diff");
    assert!(!pay_diff.hunks.is_empty());
    assert!(
        pay_diff
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .any(|l| {
                l.kind == workbench::review::DiffLineKind::Add
                    && l.text.contains("Payment method is required")
            })
    );

    assert!(
        detail
            .trace_edges
            .iter()
            .any(|e| e.source_file == "src/checkout.ts" && e.target_symbol == "submitPackagePayment"),
        "caller src/checkout.ts must connect to submitPackagePayment: {:?}",
        detail.trace_edges
    );

    assert!(
        detail
            .effect_deltas
            .iter()
            .any(|d| d.change_kind == workbench::review::DeltaKind::Added && d.category == "http_call"),
        "added fetch must be detected as added http_call delta: {:?}",
        detail.effect_deltas
    );
    assert!(
        detail
            .effect_deltas
            .iter()
            .any(|d| d.category == "failure_path" && d.file == "src/payments.ts"),
        "failure path change (throw/catch) must be detected: {:?}",
        detail.effect_deltas
    );
    assert!(
        !detail.effect_deltas.iter().any(|d| d.file == "src/billing.ts"),
        "unchanged effect in untouched billing.ts must not be labeled added"
    );

    let linked_test = detail
        .linked_tests
        .iter()
        .find(|t| t.path == "tests/payments.test.ts")
        .expect("linked test bound via import/symbol");
    assert_eq!(
        linked_test.execution_status,
        workbench::review::TestExecutionStatus::NotRun,
        "test existence must never claim passed"
    );
    assert!(!linked_test.binding_evidence.is_empty());

    if ael_available {
        assert_eq!(
            detail.ael.revision_status,
            workbench::review::AelRevisionStatus::LocalOnly,
            "untracked .ael must be explicitly marked local_only"
        );
        let contracts = &detail.ael.matched_contracts;
        let bound = contracts
            .iter()
            .find(|c| c.entity_id == "payments_core::submit_package_payment")
            .expect("operation bound by symbol to src/payments.ts");
        assert_eq!(bound.role, workbench::review::AelContractRole::Bound, "{contracts:?}");
        let invariant = contracts
            .iter()
            .find(|c| c.entity_id == "payment_method_required")
            .expect("invariant scoped to the bound operation must be linked");
        assert_eq!(
            invariant.role,
            workbench::review::AelContractRole::Linked,
            "{contracts:?}"
        );
        assert!(!invariant.links.is_empty());
    }
    assert!(!detail.evidence_gaps.is_empty(), "gaps must be explicit");

    let err = workbench::load_review_file_diff(
        &repo,
        &agent,
        workbench::review::ReviewScopeRequest {
            kind: Some(workbench::review::ReviewScopeKind::Latest),
            ..Default::default()
        },
        "src/billing.ts",
    );
    assert!(err.is_err(), "out-of-diff file must be rejected by review file diff");

    let traversal_err = workbench::load_review_file_diff(
        &repo,
        &agent,
        workbench::review::ReviewScopeRequest {
            kind: Some(workbench::review::ReviewScopeKind::Latest),
            ..Default::default()
        },
        "../secret.txt",
    );
    assert!(traversal_err.is_err(), "path traversal must be rejected");
}

#[test]
fn review_progress_persistence() {
    let tmp = tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let agent = tmp.path().join("agent");
    std::fs::create_dir_all(&repo).expect("mkdir");
    init_git_repo(&repo);

    write_file(&repo, "src/a.ts", "export const a = 1;\n");
    write_file(&repo, "src/b.ts", "export const b = 1;\n");
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-m", "chore: base"]);
    let base_sha = git_ok(&repo, &["rev-parse", "HEAD"]);

    git_ok(&repo, &["checkout", "-b", "feat/review-progress"]);
    write_file(&repo, "src/a.ts", "export const a = 2;\n");
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-m", "feat(a): update a"]);
    let head1 = git_ok(&repo, &["rev-parse", "HEAD"]);

    let req = workbench::review::ReviewScopeRequest {
        kind: Some(workbench::review::ReviewScopeKind::Custom),
        base_rev: Some(base_sha.clone()),
        head_rev: Some("HEAD".to_string()),
    };
    let s1 = workbench::load_review_session(&repo, &agent, req.clone()).expect("s1");
    let story_id = s1.stories[0].id.clone();

    let saved = workbench::save_review_progress(
        &repo,
        &agent,
        workbench::review::SaveReviewProgressRequest {
            progress_key: s1.progress.progress_key,
            scope_key: s1.progress.scope_key,
            base_sha,
            head_sha: head1.clone(),
            item_kind: workbench::review::ReviewProgressItemKind::Story,
            item_id: story_id.clone(),
            reviewed: true,
            note: Some("Checked logic".to_string()),
        },
    )
    .expect("save progress");
    assert!(saved.reviewed_story_ids.contains(&story_id));

    let s1_reloaded = workbench::load_review_session(&repo, &agent, req.clone()).expect("s1 reload");
    assert!(s1_reloaded.progress.reviewed_story_ids.contains(&story_id));

    write_file(&repo, "src/b.ts", "export const b = 2;\n");
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-m", "feat(b): update b"]);
    let head2 = git_ok(&repo, &["rev-parse", "HEAD"]);

    let s2 = workbench::load_review_session(&repo, &agent, req).expect("s2");
    assert_eq!(s2.scope.resolved_head_sha.as_deref(), Some(head2.as_str()));
    assert!(
        !s2.progress.reviewed_story_ids.contains(&story_id),
        "progress is keyed to (base_sha, head_sha) so new head does not silently reuse stale signoff"
    );
    let since = s2.since_last_review.as_ref().expect("since_last_review populated");
    assert_eq!(since.previous_head_sha, head1);
    assert!(since.changed_files.iter().any(|p| p == "src/b.ts"));
    assert!(!since.changed_files.iter().any(|p| p == "src/a.ts"));
}

fn working_tree_progress_key(repo: &Path, agent: &Path) -> String {
    let req = workbench::review::ReviewScopeRequest {
        kind: Some(workbench::review::ReviewScopeKind::WorkingTree),
        base_rev: None,
        head_rev: None,
    };
    workbench::load_review_session(repo, agent, req)
        .expect("session")
        .progress
        .progress_key
}

#[test]
fn review_working_tree_progress_key() {
    let tmp = tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let mut keys = Vec::new();
    for parent in ["one", "two"] {
        let repo = tmp.path().join(parent).join("app");
        std::fs::create_dir_all(&repo).expect("mkdir");
        init_git_repo(&repo);
        write_file(&repo, "src/a.ts", "export const a = 1;\n");
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-m", "chore: base"]);
        write_file(&repo, "src/a.ts", "export const a = 2;\n");
        keys.push((repo.clone(), working_tree_progress_key(&repo, &agent)));
    }
    assert_ne!(
        keys[0].1, keys[1].1,
        "same basename in different directories must not share progress"
    );

    let (repo, first) = &keys[0];
    assert_eq!(
        &working_tree_progress_key(repo, &agent),
        first,
        "unchanged content keeps the key"
    );
    write_file(repo, "src/a.ts", "export const a = 3;\n");
    let edited = working_tree_progress_key(repo, &agent);
    assert_ne!(
        &edited, first,
        "editing a tracked file changes the working-tree revision key"
    );
    git_ok(repo, &["add", "src/a.ts"]);
    assert_ne!(
        working_tree_progress_key(repo, &agent),
        edited,
        "staging changes the key"
    );
    assert!(!edited.contains("WORKING_TREE|WORKING_TREE"));
}

#[test]
fn review_context_questions() {
    let tmp = tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let agent = tmp.path().join("agent");
    std::fs::create_dir_all(&repo).expect("mkdir");
    init_git_repo(&repo);

    write_file(
        &repo,
        "src/auth.ts",
        "export function verifySession(tok: string) { return tok.length > 0; }\n",
    );
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-m", "chore: init auth"]);

    write_file(
        &repo,
        "src/auth.ts",
        concat!(
            "export function verifySession(tok: string) { ",
            "if (!tok.startsWith('v2_')) throw new Error('bad token'); return true; }\n",
        ),
    );
    git_ok(&repo, &["add", "."]);
    git_ok(
        &repo,
        &[
            "commit",
            "-m",
            "fix(auth): require v2 token prefix to block legacy replay",
        ],
    );

    let req = workbench::review::ReviewScopeRequest {
        kind: Some(workbench::review::ReviewScopeKind::Latest),
        ..Default::default()
    };
    let session = workbench::load_review_session(&repo, &agent, req.clone()).expect("session");
    let story_id = session.stories[0].id.clone();

    let why_ans = workbench::ask_review_question(
        &repo,
        &agent,
        req.clone(),
        Some(&story_id),
        Some("src/auth.ts"),
        "Why was verifySession changed?",
    )
    .expect("why question");
    assert!(
        why_ans.answer.contains("legacy replay")
            || why_ans.citations.iter().any(|c| c.snippet.contains("legacy replay")),
        "answer should cite commit intent: {:?}",
        why_ans
    );
    assert!(!why_ans.citations.is_empty());

    let risk_ans = workbench::ask_review_question(
        &repo,
        &agent,
        req,
        Some(&story_id),
        Some("src/auth.ts"),
        "What could fail here?",
    )
    .expect("risk question");
    assert!(
        risk_ans.answer.to_ascii_lowercase().contains("throw")
            || risk_ans.citations.iter().any(|c| c.snippet.contains("throw")),
        "failure question should cite throw delta: {:?}",
        risk_ans
    );
}

#[test]
fn review_http_rpc_endpoints() {
    let tmp = tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let agent = tmp.path().join("agent");
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&repo).expect("mkdir repo");
    std::fs::create_dir_all(&dist).expect("mkdir dist");
    write_file(&dist, "index.html", "<!doctype html><html><body>ok</body></html>");

    init_git_repo(&repo);
    write_file(&repo, "src/keep.ts", "export const keep = 1;\n");
    write_file(&repo, "src/pay.ts", "export function pay() { return false; }\n");
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-m", "chore: base"]);
    write_file(&repo, "src/pay.ts", "export function pay() { return true; }\n");
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-m", "fix(pay): enable payment return"]);

    let server = workbench::serve::start_server(workbench::serve::ServeConfig {
        bind_addr: "127.0.0.1:0".to_string(),
        default_repo: repo,
        agent_dir: agent,
        dist_dir: dist,
    })
    .expect("start review server");
    let addr = server.addr();

    let (st, sess) = post_rpc(
        addr,
        &json_object! {
            "method" => "load_review_session",
            "params" => json_object! { "scopeKind" => "latest" }
        },
    );
    assert_eq!(st, 200, "load_review_session failed: {sess}");
    assert_eq!(sess.get("availability").and_then(JsonValue::as_str), Some("available"));
    let story_id = sess
        .get("stories")
        .and_then(|stories| stories.get_index(0))
        .and_then(|story| story.get("id"))
        .and_then(JsonValue::as_str)
        .expect("story id");

    let (dst, detail) = post_rpc(
        addr,
        &json_object! {
            "method" => "load_review_story_detail",
            "params" => json_object! { "scopeKind" => "latest", "storyId" => story_id }
        },
    );
    assert_eq!(dst, 200, "load_review_story_detail failed: {detail}");
    assert_eq!(detail.get("story_id").and_then(JsonValue::as_str), Some(story_id));

    let (fst, fdiff) = post_rpc(
        addr,
        &json_object! {
            "method" => "load_review_file_diff",
            "params" => json_object! { "scopeKind" => "latest", "relPath" => "src/pay.ts" }
        },
    );
    assert_eq!(fst, 200, "load_review_file_diff failed: {fdiff}");
    assert!(
        !fdiff
            .get("hunks")
            .and_then(JsonValue::as_array)
            .expect("hunks")
            .is_empty()
    );

    let (bad_st, _) = post_rpc(
        addr,
        &json_object! {
            "method" => "load_review_file_diff",
            "params" => json_object! { "scopeKind" => "latest", "relPath" => "src/keep.ts" }
        },
    );
    assert_eq!(bad_st, 403, "out-of-diff file must be rejected over HTTP RPC");

    let (qst, qans) = post_rpc(
        addr,
        &json_object! {
            "method" => "ask_review_question",
            "params" => json_object! {
                "scopeKind" => "latest",
                "storyId" => story_id,
                "question" => "Why was pay changed?"
            }
        },
    );
    assert_eq!(qst, 200, "ask_review_question failed: {qans}");
    assert!(
        !qans
            .get("citations")
            .and_then(JsonValue::as_array)
            .expect("citations")
            .is_empty()
    );

    server.shutdown();
}

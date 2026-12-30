//! Human-readable formatting for `RoamMigrationReport`.

use roam_server::import::RoamMigrationReport;
use std::fmt::Write as _;

/// Formats a human-readable summary of a `RoamMigrationReport`.
pub fn format_migrate_report_text(report: &RoamMigrationReport) -> String {
    let mut out = String::new();
    let mode = if report.dry_run { "dry-run" } else { "migrated" };
    let _ = writeln!(&mut out, "status    {mode}");
    let _ = writeln!(&mut out, "source    {}", report.source_dir);
    let _ = writeln!(&mut out, "target    {}", report.target_dir);
    if report.already_migrated {
        let _ = writeln!(&mut out, "note      already on v1 schema; nothing to migrate");
    }
    if report.resumed_interrupted_swap {
        let _ = writeln!(&mut out, "note      finished previously interrupted swap");
    }
    if let Some(backup) = &report.backup_dir {
        let _ = writeln!(&mut out, "backup    {backup}");
    }
    for store in &report.stores {
        let _ = writeln!(
            &mut out,
            "store     {} (migrated={}, dropped={}, outbox_cleared={}, collisions={}, user_preserved={})",
            store.store,
            store.migrated_tables,
            store.dropped_tables,
            store.outbox_rows_cleared,
            store.id_collisions_resolved,
            store.user_plugin_items_preserved,
        );
        for line in &store.lines {
            let _ = writeln!(&mut out, "  - {line}");
        }
    }
    for gap in &report.owner_gaps {
        let _ = writeln!(
            &mut out,
            "gap       owner={} count={} {}",
            gap.owner, gap.count, gap.redacted_reason
        );
    }
    out
}

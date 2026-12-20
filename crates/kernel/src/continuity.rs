//! Kernel state continuity: checkpoints after cells and automatic recovery after kernel death.

use std::time::Duration;

use ultron_json::{JsonEncode, JsonMap, JsonValue};

use crate::snapshot::{RestoreReport, SnapshotReport};

/// Policy governing how the supervisor keeps REPL state recoverable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContinuityPolicy {
    /// Minimum time between checkpoints; zero snapshots after every cell.
    pub min_interval: Duration,
}

/// A name that did not come back after recovery, with its reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LostName {
    pub name: String,
    pub reason: String,
}

impl JsonEncode for LostName {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("name".into(), JsonValue::from(self.name.clone()));
        map.insert("reason".into(), JsonValue::from(self.reason.clone()));
        JsonValue::Object(map)
    }
}

/// Recovery report attached to the first cell result after a kernel restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContinuityReport {
    pub reason: String,
    pub snapshot_path: String,
    pub restored: Vec<String>,
    pub lost: Vec<LostName>,
    pub interrupted_cell: bool,
    pub unsaved_cells: u64,
    pub restore_error: Option<String>,
}

impl JsonEncode for ContinuityReport {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("reason".into(), JsonValue::from(self.reason.clone()));
        map.insert(
            "snapshotPath".into(),
            JsonValue::from(self.snapshot_path.clone()),
        );
        map.insert("restored".into(), self.restored.to_json());
        map.insert("lost".into(), self.lost.to_json());
        map.insert(
            "interruptedCell".into(),
            JsonValue::from(self.interrupted_cell),
        );
        map.insert("unsavedCells".into(), JsonValue::from(self.unsaved_cells));
        if let Some(error) = &self.restore_error {
            map.insert("restoreError".into(), JsonValue::from(error.clone()));
        }
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Crash {
    pub reason: String,
    pub interrupted_cell: bool,
    pub unsaved_cells: u64,
    pub restore_error: Option<String>,
}

fn lost_from(names: &[String], reason: impl Fn(&str) -> Option<String>) -> Vec<LostName> {
    names
        .iter()
        .map(|name| LostName {
            name: name.clone(),
            reason: reason(name).unwrap_or_else(|| "not restorable".into()),
        })
        .collect()
}

fn all_checkpoint_names(checkpoint: Option<&SnapshotReport>, why: &str) -> Vec<LostName> {
    let Some(checkpoint) = checkpoint else {
        return Vec::new();
    };
    let mut lost = lost_from(&checkpoint.saved, |_| Some(why.to_string()));
    lost.extend(lost_from(&checkpoint.skipped, |name| {
        checkpoint.reason(name).map(String::from)
    }));
    lost
}

fn missing_from_restore(report: &RestoreReport, checkpoint: Option<&SnapshotReport>) -> Vec<LostName> {
    let Some(checkpoint) = checkpoint else {
        return Vec::new();
    };
    checkpoint
        .saved
        .iter()
        .filter(|name| !report.restored.contains(name) && !report.skipped.contains(name))
        .map(|name| LostName {
            name: name.clone(),
            reason: "absent from the restored snapshot".into(),
        })
        .collect()
}

pub(crate) fn recovery_report(
    crash: Crash,
    snapshot_path: String,
    restore: Result<Option<RestoreReport>, String>,
    checkpoint: Option<&SnapshotReport>,
) -> ContinuityReport {
    let (restored, mut lost, restore_error) = match restore {
        Ok(Some(report)) if !report.missing => {
            let mut lost = lost_from(&report.skipped, |name| report.reason(name).map(String::from));
            lost.extend(missing_from_restore(&report, checkpoint));
            (report.restored, lost, crash.restore_error)
        }
        Ok(_) => (
            Vec::new(),
            all_checkpoint_names(checkpoint, "snapshot file is missing"),
            crash.restore_error,
        ),
        Err(error) => (
            Vec::new(),
            all_checkpoint_names(checkpoint, &format!("snapshot not restored: {error}")),
            Some(error),
        ),
    };

    lost.sort_by(|left, right| left.name.cmp(&right.name));
    lost.dedup_by(|left, right| left.name == right.name);
    ContinuityReport {
        reason: crash.reason,
        snapshot_path,
        restored,
        lost,
        interrupted_cell: crash.interrupted_cell,
        unsaved_cells: crash.unsaved_cells,
        restore_error,
    }
}

impl ContinuityReport {
    /// Renders the notice prepended to the next cell's stderr.
    pub fn render(&self) -> String {
        let mut text = format!("[RLM kernel restarted after: {}]\n", self.reason);
        match &self.restore_error {
            Some(error) => text.push_str(&format!(
                "[State not restored ({error}); the namespace started empty]\n"
            )),
            None if self.restored.is_empty() => text.push_str("[No state restored]\n"),
            None => text.push_str(&format!("[Restored: {}]\n", self.restored.join(", "))),
        }
        if !self.lost.is_empty() {
            let lost: Vec<String> = self
                .lost
                .iter()
                .map(|lost| format!("{} ({})", lost.name, lost.reason))
                .collect();
            text.push_str(&format!("[Lost: {}]\n", lost.join("; ")));
        }
        if self.interrupted_cell {
            text.push_str(
                "[The cell running at the failure did not finish; its changes to Python state \
                 are lost]\n",
            );
        }
        if self.unsaved_cells > 0 {
            text.push_str(&format!(
                "[{} completed cell(s) after the last checkpoint are lost; restored values \
                 predate them]\n",
                self.unsaved_cells
            ));
        }
        text
    }
}

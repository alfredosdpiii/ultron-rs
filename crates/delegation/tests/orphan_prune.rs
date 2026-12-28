//! Startup pruning (native-host.ts `loadTasks`: `pruneWorktrees(workspace)` unless `keepWorktrees()`): the
//! worktrees of dead owners go when a session's host starts, never with ULTRON_KEEP_WORKTREES, and a repository
//! without Ultron's worktrees directory is left alone. Live owners (this process) are kept, and so are the starting
//! session's own (the durable host reattaches its children with their worktrees).

use delegation::host::{Delegation, DelegationOptions};
use delegation::worktrees::{self as wt, CreateWorktreeOptions, WorktreeRecord};
use std::path::Path;
use std::sync::Arc;

fn git(cwd: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", cwd)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

fn repo(dir: &Path) {
    git(dir, &["init", "-q"]);
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    git(dir, &["add", "a.txt"]);
    git(
        dir,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );
}

/// A pid that is certainly not running: a child this test spawned and reaped.
fn dead_pid() -> u32 {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

fn worktree(cwd: &Path, session_id: &str, name: &str, dead: bool) -> WorktreeRecord {
    let record = wt::create_child_worktree(&CreateWorktreeOptions {
        cwd,
        session_id,
        name,
        setup: None,
        now: 0.0,
    })
    .unwrap();
    if dead {
        let file = Path::new(&record.common_dir)
            .join(kernel::env::WORKTREES_DIR)
            .join(format!("{}.json", record.id));
        let mut saved: WorktreeRecord = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        saved.owner.pid = dead_pid();
        std::fs::write(&file, wt::record_json(&saved)).unwrap();
    }
    record
}

fn host(workspace: &Path, keep: bool) -> Delegation {
    let mut options = DelegationOptions::new(Arc::new(|_| Ok(String::new())));
    options.workspace = Some(workspace.to_path_buf());
    options.keep_worktrees = keep;
    Delegation::new(options).0
}

#[test]
fn delegation_startup_prunes_dead_owners_worktrees_unless_kept() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    repo(&cwd);
    let orphan = worktree(&cwd, "old", "orphan", true);
    let live = worktree(&cwd, "old", "live", false);
    // The starting session's own children are reattached with their worktrees, whoever owned them.
    let own = worktree(&cwd, "session", "mine", true);
    // ULTRON_KEEP_WORKTREES: nothing is pruned.
    assert_eq!(host(&cwd, true).prune_orphan_worktrees(), wt::PruneReport::default());
    assert!(Path::new(&orphan.path).exists());
    let report = host(&cwd, false).prune_orphan_worktrees();
    assert_eq!(report.removed, vec![orphan.path.clone()]);
    assert!(!Path::new(&orphan.path).exists());
    assert!(Path::new(&live.path).exists());
    assert!(Path::new(&own.path).exists());
    // No workspace: nothing to prune.
    let none = Delegation::new(DelegationOptions::new(Arc::new(|_| Ok(String::new())))).0;
    assert_eq!(none.prune_orphan_worktrees(), wt::PruneReport::default());
}

/// A repository Ultron never made worktrees in is not touched: no record directory appears and `git worktree
/// prune` does not run (a stale admin entry of the user's own stays).
#[test]
fn delegation_startup_pruning_leaves_repositories_without_ultron_worktrees_alone() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    repo(&cwd);
    let other = dir.path().join("other-tree");
    git(&cwd, &["worktree", "add", "-q", "--detach", other.to_str().unwrap()]);
    std::fs::remove_dir_all(&other).unwrap();
    let admin = cwd.join(".git/worktrees/other-tree");
    assert!(admin.exists());
    assert_eq!(host(&cwd, false).prune_orphan_worktrees(), wt::PruneReport::default());
    assert!(admin.exists(), "git worktree prune ran");
    assert!(!cwd.join(".git").join(kernel::env::WORKTREES_DIR).exists());
}

/// A record is replaced whole (written beside it, then renamed), and a save that cannot write reports its error
/// and leaves the record that was there.
#[test]
fn delegation_worktree_record_saves_replace_the_file_or_fail_loudly() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    repo(&cwd);
    let mut record = worktree(&cwd, "session", "saved", false);
    let records = Path::new(&record.common_dir).join(kernel::env::WORKTREES_DIR);
    let file = records.join(format!("{}.json", record.id));
    record.state = "merged".into();
    wt::save_record(&record).unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        format!("{}\n", wt::record_json(&record))
    );
    let leftovers: Vec<_> = std::fs::read_dir(&records)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    std::fs::set_permissions(&records, std::fs::Permissions::from_mode(0o500)).unwrap();
    record.state = "conflict".into();
    let failed = wt::save_record(&record);
    std::fs::set_permissions(&records, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(failed.is_err());
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("\"state\": \"merged\"")
    );
}

#[test]
fn delegation_pruning_leaves_unrecorded_worktrees_alone() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    repo(&cwd);
    let dead = worktree(&cwd, "old", "dead", true);
    let manual = cwd.join(".git").join(kernel::env::WORKTREES_DIR).join("manual-wt");
    git(
        &cwd,
        &["worktree", "add", "-q", "-b", "manual-branch", manual.to_str().unwrap()],
    );
    let manual_path = manual.to_string_lossy().into_owned();
    let listed = |cwd: &Path| {
        let out = std::process::Command::new("git")
            .args(["worktree", "list", "--porcelain"])
            .current_dir(cwd)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let startup = host(&cwd, false).prune_orphan_worktrees();
    let full = wt::prune_worktrees(&cwd, &wt::PruneOptions::default());
    assert_eq!(startup.removed, vec![dead.path.clone()]);
    assert!(!Path::new(&dead.path).exists());
    assert!(!full.removed.contains(&manual_path), "{:?}", full.removed);
    assert!(manual.exists(), "unrecorded worktree was deleted");
    assert!(listed(&cwd).contains("manual-wt"));
}

//! Atomic workspace/thing move validation, preview (`move-preview.ts`), and execution (`tree.ts`).

use crate::things::ThingsWorld;
use crate::things::cache::WorldCache;
use crate::things::elevations::usable_at_tx;
use crate::things::moves::report::{
    ReportFilter, has_archived_descendant, move_losses, outside_group_uses, reported_losses,
};
use crate::things::moves::types::{
    ChoiceCount, MoveError, MoveReport, MoveThingArgs, MoveWorkspaceArgs, MovedUses, OutsideUses,
};
use crate::things::role_at::role_at;
use crate::things::schema::map_sql_err;
use crate::things::world::WorldInner;
use roam_core::id::{ThingId, WorkspaceId};
use roam_core::ports::access::Role;
use roam_core::world::{Caller, KindRegistry, NOT_ARCHIVED, Party, WorldError};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::collections::BTreeSet;
use std::sync::Arc;

pub(crate) const MOVES_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS things_group_invites (
    invite TEXT PRIMARY KEY,
    workspace TEXT NOT NULL,
    group_id TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_things_group_invites_group
    ON things_group_invites (group_id, workspace);
";

pub fn init_moves_schema(conn: &Connection) -> Result<(), WorldError> {
    conn.execute_batch(MOVES_SCHEMA_SQL).map_err(map_sql_err)
}

fn move_sql_err(err: rusqlite::Error) -> MoveError {
    MoveError::World(map_sql_err(err))
}

fn with_move_tx<T, F>(conn: &mut Connection, f: F) -> Result<T, MoveError>
where
    F: FnOnce(&Transaction<'_>) -> Result<T, MoveError>,
{
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(move_sql_err)?;
    let out = f(&tx)?;
    tx.commit().map_err(move_sql_err)?;
    Ok(out)
}

/// Callback contributing stored choices in `workspace`'s subtree that name any of `lost_things`.
pub type ChoiceProvider = Arc<dyn Fn(&WorkspaceId, &[ThingId]) -> Result<Vec<ChoiceCount>, String> + Send + Sync>;

/// Service providing cycle-free move validation, pre-move impact preview, and atomic move execution.
pub struct MoveService<'a> {
    world: &'a ThingsWorld,
    leaf_kinds: BTreeSet<String>,
    kept_things: BTreeSet<ThingId>,
    choice_providers: Vec<ChoiceProvider>,
}

impl<'a> MoveService<'a> {
    pub fn new(world: &'a ThingsWorld) -> Self {
        Self {
            world,
            leaf_kinds: BTreeSet::new(),
            kept_things: BTreeSet::new(),
            choice_providers: Vec::new(),
        }
    }

    /// Marks workspace `kind` as a leaf (holds no child workspaces).
    pub fn mark_leaf_kind(&mut self, kind: impl Into<String>) {
        self.leaf_kinds.insert(kind.into());
    }

    /// Marks `thing` as a keeper-owned thing that stays in Pi.
    pub fn mark_kept_thing(&mut self, thing: ThingId) {
        self.kept_things.insert(thing);
    }

    /// Registers a choice-count provider queried during `preview_move_workspace`.
    pub fn add_choice_provider(&mut self, provider: ChoiceProvider) {
        self.choice_providers.push(provider);
    }

    /// Records a group invite in SQLite (used by `outside_group_uses` on move).
    pub fn put_group_invite(&self, invite: &str, workspace: &WorkspaceId, group_id: &str) -> Result<(), MoveError> {
        let mut guard = self.world.lock();
        with_move_tx(&mut guard.conn, |tx| {
            tx.execute(
                "INSERT INTO things_group_invites (invite, workspace, group_id) VALUES (?1, ?2, ?3)
                 ON CONFLICT(invite) DO UPDATE SET workspace = excluded.workspace, group_id = excluded.group_id",
                params![invite, workspace.as_str(), group_id],
            )
            .map_err(move_sql_err)?;
            Ok(())
        })
    }

    /// Previews moving `args.workspace` (right below `args.parent`) to right below `args.to`.
    /// Runs the exact same permission and structural checks as `move_workspace`.
    pub fn preview_move_workspace(&self, args: &MoveWorkspaceArgs) -> Result<MoveReport, MoveError> {
        let (mut report, lost_things) = self.compute_preview_locked(args)?;
        report.choices = self.collect_choices(&args.workspace, &lost_things)?;
        Ok(report)
    }

    fn compute_preview_locked(&self, args: &MoveWorkspaceArgs) -> Result<(MoveReport, Vec<ThingId>), MoveError> {
        let mut guard = self.world.lock();
        let Some(uses) = self.prepare_workspace_move(&mut guard, args)? else {
            let archived_left_out = has_archived_descendant(&guard.conn, &args.workspace)?;
            return Ok((
                MoveReport {
                    archived_left_out,
                    ..MoveReport::default()
                },
                Vec::new(),
            ));
        };
        build_report_from_world(&mut guard, args, uses.counts())
    }

    fn prepare_workspace_move(
        &self,
        guard: &mut WorldInner,
        args: &MoveWorkspaceArgs,
    ) -> Result<Option<OutsideUses>, MoveError> {
        let WorldInner { conn, cache, kinds, .. } = guard;
        check_move_permissions(
            cache,
            kinds,
            &args.caller,
            &[
                (&args.parent, Role::Editor, "mayNotMoveWorkspace"),
                (&args.to, Role::Editor, "mayNotMoveHere"),
                (&args.workspace, Role::Admin, "mayNotShareWorkspace"),
            ],
        )?;
        if validate_workspace_move_structure(cache, kinds, &self.leaf_kinds, args)? {
            return Ok(None);
        }
        outside_group_uses(conn, cache, &args.workspace, &args.to).map(Some)
    }

    fn collect_choices(&self, workspace: &WorkspaceId, lost: &[ThingId]) -> Result<Vec<ChoiceCount>, MoveError> {
        if lost.is_empty() {
            return Ok(Vec::new());
        }
        let mut all = Vec::new();
        for provider in &self.choice_providers {
            let items = provider(workspace, lost).map_err(MoveError::ChoiceReadFailed)?;
            all.extend(items);
        }
        Ok(all)
    }

    /// Atomically moves `args.workspace` (right below `args.parent`) to right below `args.to`.
    /// Removes outside workspace-managed group uses and updates parent in one SQLite transaction.
    pub fn move_workspace(&self, args: &MoveWorkspaceArgs) -> Result<MovedUses, MoveError> {
        let mut guard = self.world.lock();
        let Some(uses) = self.prepare_workspace_move(&mut guard, args)? else {
            return Ok(MovedUses::default());
        };
        let counts = uses.counts();
        with_move_tx(&mut guard.conn, |tx| {
            apply_workspace_move_tx(tx, &args.workspace, &args.to, &uses)
        })?;
        guard.reload_cache().map_err(MoveError::World)?;
        Ok(counts)
    }

    /// Atomically moves `args.thing` from `args.from` to `args.to`.
    pub fn move_thing(&self, args: &MoveThingArgs) -> Result<(), MoveError> {
        let mut guard = self.world.lock();
        {
            let WorldInner { conn, cache, kinds, .. } = &mut *guard;
            check_move_permissions(
                cache,
                kinds,
                &args.caller,
                &[
                    (&args.from, Role::Editor, "mayNotMoveThing"),
                    (&args.to, Role::Editor, "mayNotMoveHere"),
                    (&args.from, Role::Admin, "mayNotShareWorkspace"),
                ],
            )?;
            validate_thing_move_structure(cache, kinds, &self.kept_things, args)?;
            with_move_tx(conn, |tx| {
                check_thing_group_rows_tx(tx, cache, &args.thing, &args.to)?;
                tx.execute(
                    "UPDATE things_things SET workspace = ?1 WHERE thing = ?2 AND archived_at = ?3",
                    params![args.to.as_str(), args.thing.as_str(), NOT_ARCHIVED],
                )
                .map_err(move_sql_err)?;
                Ok(())
            })?;
        }
        guard.reload_cache().map_err(MoveError::World)?;
        Ok(())
    }
}

fn check_move_permissions(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    caller: &Caller,
    checks: &[(&WorkspaceId, Role, &'static str)],
) -> Result<(), MoveError> {
    if matches!(caller, Caller::Server) {
        return Ok(());
    }
    for &(ws, min_role, code) in checks {
        if role_at(cache, kinds, caller, ws).role < min_role {
            return Err(MoveError::Forbidden {
                code,
                message: format!("things: caller lacks required role at {ws}"),
            });
        }
    }
    Ok(())
}

/// Validates structural invariants for moving `workspace`; returns `Ok(true)` when already below `to`.
fn validate_workspace_move_structure(
    cache: &WorldCache,
    kinds: &KindRegistry,
    leaf_kinds: &BTreeSet<String>,
    args: &MoveWorkspaceArgs,
) -> Result<bool, MoveError> {
    let Some(line) = cache.workspaces.get(args.workspace.as_str()) else {
        return Err(MoveError::NotWorkspaceBelow {
            workspace: args.workspace.clone(),
            parent: args.parent.clone(),
        });
    };
    if line.parent.as_ref() != Some(&args.parent) {
        return Err(MoveError::NotWorkspaceBelow {
            workspace: args.workspace.clone(),
            parent: args.parent.clone(),
        });
    }
    if args.parent == args.to {
        return Ok(true);
    }
    let Some(target) = live_workspace(cache, &args.to) else {
        return Err(MoveError::TargetNotLive {
            workspace: args.to.clone(),
        });
    };
    if is_descendant_or_self(cache, &args.to, &args.workspace) {
        return Err(MoveError::MoveIntoSelfOrDescendant {
            workspace: args.workspace.clone(),
            to: args.to.clone(),
        });
    }
    if !kinds.facts_map().is_empty() && kinds.get(&line.kind).is_none() {
        return Err(MoveError::UnregisteredWorkspaceKind {
            workspace: args.workspace.clone(),
            kind: line.kind.clone(),
        });
    }
    if leaf_kinds.contains(&target.kind) || (!kinds.facts_map().is_empty() && kinds.get(&target.kind).is_none()) {
        return Err(MoveError::LeafHoldsNoWorkspaces {
            workspace: args.to.clone(),
        });
    }
    Ok(false)
}

fn live_workspace<'a>(cache: &'a WorldCache, start: &WorkspaceId) -> Option<&'a roam_core::world::WorkspaceRecord> {
    let first = cache.workspaces.get(start.as_str())?;
    let mut cursor = first.parent.as_ref().map(WorkspaceId::as_str);
    let limit = cache.workspaces.len().saturating_add(1);
    let mut hops = 0usize;
    while let Some(at) = cursor {
        if hops >= limit {
            return None;
        }
        let rec = cache.workspaces.get(at)?;
        hops += 1;
        cursor = rec.parent.as_ref().map(WorkspaceId::as_str);
    }
    Some(first)
}

fn is_descendant_or_self(cache: &WorldCache, candidate: &WorkspaceId, ancestor: &WorkspaceId) -> bool {
    let mut cursor = Some(candidate.as_str());
    let limit = cache.workspaces.len().saturating_add(1);
    let mut hops = 0usize;
    while let Some(at) = cursor {
        if at == ancestor.as_str() || hops >= limit {
            return true;
        }
        hops += 1;
        cursor = cache
            .workspaces
            .get(at)
            .and_then(|rec| rec.parent.as_ref().map(WorkspaceId::as_str));
    }
    false
}

fn apply_workspace_move_tx(
    tx: &Transaction<'_>,
    workspace: &WorkspaceId,
    to: &WorkspaceId,
    uses: &OutsideUses,
) -> Result<(), MoveError> {
    for (at, pkey) in &uses.roles {
        tx.execute(
            "DELETE FROM things_roles WHERE at = ?1 AND party_key = ?2",
            params![at, pkey],
        )
        .map_err(move_sql_err)?;
    }
    for (at, pkey) in &uses.elevations {
        tx.execute(
            "DELETE FROM things_elevations WHERE at = ?1 AND party_key = ?2",
            params![at.as_str(), pkey],
        )
        .map_err(move_sql_err)?;
    }
    for invite in &uses.invites {
        tx.execute("DELETE FROM things_group_invites WHERE invite = ?1", [invite])
            .map_err(move_sql_err)?;
    }
    tx.execute(
        "UPDATE things_workspaces SET parent = ?1 WHERE workspace = ?2 AND archived_at = ?3",
        params![to.as_str(), workspace.as_str(), NOT_ARCHIVED],
    )
    .map_err(move_sql_err)?;
    Ok(())
}

fn validate_thing_move_structure(
    cache: &WorldCache,
    kinds: &KindRegistry,
    kept_things: &BTreeSet<ThingId>,
    args: &MoveThingArgs,
) -> Result<(), MoveError> {
    let Some(thing) = cache.things.get(args.thing.as_str()) else {
        return Err(MoveError::NotLivingHere {
            thing: args.thing.clone(),
            workspace: args.from.clone(),
        });
    };
    if thing.workspace != args.from {
        return Err(MoveError::NotLivingHere {
            thing: args.thing.clone(),
            workspace: args.from.clone(),
        });
    }
    if thing.fixed {
        return Err(MoveError::FixedThingStays {
            thing: args.thing.clone(),
        });
    }
    if kept_things.contains(&args.thing) {
        return Err(MoveError::KeptThingStays {
            thing: args.thing.clone(),
        });
    }
    if live_workspace(cache, &args.to).is_none() {
        return Err(MoveError::TargetNotLive {
            workspace: args.to.clone(),
        });
    }
    if args.from == args.to {
        return Err(MoveError::AlreadyThere {
            id: args.thing.as_str().to_owned(),
        });
    }
    if kinds.overrides(&thing.kind) && has_kind_at(cache, &args.to, &thing.kind) {
        return Err(MoveError::OverrideConflict {
            workspace: args.to.clone(),
            kind: thing.kind.clone(),
        });
    }
    Ok(())
}

fn has_kind_at(cache: &WorldCache, workspace: &WorkspaceId, kind: &str) -> bool {
    cache
        .things_by_workspace
        .get(workspace.as_str())
        .is_some_and(|entries| entries.iter().any(|(_, k)| k == kind))
}

fn check_thing_group_rows_tx(
    tx: &Transaction<'_>,
    cache: &WorldCache,
    thing: &ThingId,
    to: &WorkspaceId,
) -> Result<(), MoveError> {
    let Some(role_rows) = cache.roles_by_at.get(thing.as_str()) else {
        return Ok(());
    };
    for rec in role_rows.values() {
        let Party::Group { group } = &rec.party else {
            continue;
        };
        if let Some(group_rec) = cache.groups.get(group.as_str())
            && !usable_at_tx(tx, to, &group_rec.managed_by).map_err(MoveError::World)?
        {
            return Err(MoveError::GroupOutsideSubtree {
                party_key: rec.party_key.clone(),
            });
        }
    }
    Ok(())
}

fn build_report_from_world(
    guard: &mut WorldInner,
    args: &MoveWorkspaceArgs,
    group_uses: MovedUses,
) -> Result<(MoveReport, Vec<ThingId>), MoveError> {
    let WorldInner { conn, cache, kinds, .. } = guard;
    let losses = move_losses(cache, kinds, &args.workspace, &args.to);
    let filter = ReportFilter {
        parent: &args.parent,
        caller: &args.caller,
        group_uses,
    };
    let rep = reported_losses(cache, kinds, &filter, &losses);
    let archived_left_out = has_archived_descendant(conn, &args.workspace)?;
    let report = MoveReport {
        things: rep.things,
        unseen_things: rep.unseen_things,
        parties: rep.parties,
        unseen_parties: rep.unseen_parties,
        group_uses: rep.group_uses,
        choices: Vec::new(),
        archived_left_out,
    };
    Ok((report, losses.things))
}

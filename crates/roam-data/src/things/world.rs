use super::archive::{archive_thing_tx, archive_workspace_tx, restore_thing_tx, restore_workspace_tx};
use super::cache::WorldCache;
use super::elevations::{
    ElevationCommit, GrantElevationArgs, RoleCommit, SetRoleArgs, close_outside, expire_elevations_tx,
    grant_elevation_tx, open_refusal, remove_role_tx, revoke_elevation_tx, set_role_tx,
};
use super::schema::{encode_managed_by, init_schema, map_sql_err, parse_role};
use crate::sqlite::{SqliteOpenOptions, open_connection};
use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::Role;
use roam_core::world::{
    ElevationRecord, GroupId, KindDefinition, KindFacts, KindRegistry, ManagedBy, NO_TIME, NOT_ARCHIVED, Party,
    RoleSource, SystemRoleKind, ThingRecord, WorldError,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

#[derive(Clone, Debug)]
pub struct PutWorkspaceArgs {
    pub workspace: WorkspaceId,
    pub parent: Option<WorkspaceId>,
    pub name: String,
    pub kind: String,
    pub is_session: bool,
    pub private: bool,
    pub shows_things: bool,
    pub opens_with: Option<String>,
    pub origin: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PutThingArgs {
    pub thing: ThingId,
    pub workspace: WorkspaceId,
    pub kind: String,
    pub name: String,
    pub fixed: bool,
    pub origin: Option<String>,
    pub seeded: bool,
}

pub(crate) struct WorldInner {
    pub(crate) conn: Connection,
    pub(crate) cache: WorldCache,
    pub(crate) kinds: KindRegistry,
    pub(crate) notice_seq: u64,
}

impl WorldInner {
    fn open(conn: Connection) -> Result<Self, WorldError> {
        init_schema(&conn)?;
        super::requests::init_requests_schema(&conn)?;
        super::policy::init_policy_schema(&conn)?;
        super::moves::init_moves_schema(&conn)?;
        super::pulses::init_pulses_schema(&conn)?;
        let mut cache = WorldCache::default();
        cache.reload(&conn)?;
        Ok(Self {
            conn,
            cache,
            kinds: KindRegistry::new(),
            notice_seq: 1,
        })
    }

    pub(crate) fn reload_cache(&mut self) -> Result<(), WorldError> {
        self.cache.reload(&self.conn)
    }
}

/// SQLite-backed World graph, Kinds registry, two-pass role walks, and atomic Elevations store.
pub struct ThingsWorld {
    inner: Mutex<WorldInner>,
}

impl ThingsWorld {
    pub fn open(path: &Path, options: SqliteOpenOptions) -> Result<Self, WorldError> {
        let conn = open_connection(path, &options).map_err(|err| WorldError::Storage(err.to_string()))?;
        let inner = WorldInner::open(conn)?;
        Ok(Self {
            inner: Mutex::new(inner),
        })
    }

    pub fn open_in_memory() -> Result<Self, WorldError> {
        let conn = Connection::open_in_memory().map_err(map_sql_err)?;
        let inner = WorldInner::open(conn)?;
        Ok(Self {
            inner: Mutex::new(inner),
        })
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, WorldInner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn register_kind(&self, def: KindDefinition) -> Result<KindFacts, WorldError> {
        let mut guard = self.lock();
        let facts = guard.kinds.register(def)?;
        guard.cache.invalidate_memos();
        Ok(facts)
    }

    pub fn unregister_kind(&self, kind: &str) -> bool {
        let mut guard = self.lock();
        let removed = guard.kinds.unregister(kind);
        guard.cache.invalidate_memos();
        removed
    }

    pub fn set_locked_seed(&self, kind: impl Into<String>, thing: Option<ThingId>) {
        let mut guard = self.lock();
        guard.kinds.set_locked_seed(kind, thing);
        guard.cache.invalidate_memos();
    }

    pub fn set_origin_disabled(&self, origin: impl Into<String>, disabled: bool) {
        let mut guard = self.lock();
        guard.kinds.set_origin_disabled(origin, disabled);
        guard.cache.invalidate_memos();
    }

    pub fn put_person(&self, person: PrincipalId, name: impl Into<String>, owner: bool) -> Result<(), WorldError> {
        let mut guard = self.lock();
        let name = name.into();
        let root_ws = guard.cache.root_workspace().cloned();
        {
            let WorldInner { conn, cache, kinds, .. } = &mut *guard;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sql_err)?;
            tx.execute(
                "INSERT INTO things_persons (person, name, owner) VALUES (?1, ?2, ?3)
             ON CONFLICT(person) DO UPDATE SET name = excluded.name, owner = excluded.owner",
                params![person.as_str(), &name, i64::from(owner)],
            )
            .map_err(map_sql_err)?;
            if owner && let Some(pi) = root_ws {
                let args = SetRoleArgs {
                    at: pi.as_str().to_owned(),
                    party: Party::Person { person },
                    role: Role::Admin,
                    extras: Vec::new(),
                    source: RoleSource::System {
                        as_role: SystemRoleKind::Owner,
                    },
                };
                set_role_tx(&tx, cache, kinds, args, true)?;
            }
            tx.commit().map_err(map_sql_err)?;
        }
        guard.reload_cache()
    }

    pub fn put_group(&self, group: GroupId, name: impl Into<String>, managed_by: ManagedBy) -> Result<(), WorldError> {
        let mut guard = self.lock();
        let (kind, id) = encode_managed_by(&managed_by);
        let name = name.into();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        tx.execute(
            "INSERT INTO things_groups (group_id, name, managed_by_kind, managed_by_id) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(group_id) DO UPDATE SET name = excluded.name, managed_by_kind = excluded.managed_by_kind, managed_by_id = excluded.managed_by_id",
            params![group.as_str(), &name, kind, &id],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()
    }

    pub fn add_group_member(&self, group: &GroupId, person: &PrincipalId) -> Result<(), WorldError> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        tx.execute(
            "INSERT OR IGNORE INTO things_group_members (group_id, person) VALUES (?1, ?2)",
            params![group.as_str(), person.as_str()],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()
    }

    pub fn remove_group_member(&self, group: &GroupId, person: &PrincipalId) -> Result<(), WorldError> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        tx.execute(
            "DELETE FROM things_group_members WHERE group_id = ?1 AND person = ?2",
            params![group.as_str(), person.as_str()],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()
    }

    /// Creates a workspace; if `is_session` is true, writes the system `(session, agent:session, Editor)` row in the same commit.
    pub fn put_workspace(&self, args: PutWorkspaceArgs) -> Result<(), WorldError> {
        let mut guard = self.lock();
        if let Some(ref parent) = args.parent
            && !guard.cache.workspaces.contains_key(parent.as_str())
        {
            return Err(WorldError::NotFound {
                entity: "workspace",
                id: parent.as_str().to_owned(),
            });
        }
        let owners_for_pi: Vec<PrincipalId> = if args.parent.is_none() {
            guard
                .cache
                .persons
                .values()
                .filter(|p| p.owner)
                .map(|p| p.person.clone())
                .collect()
        } else {
            Vec::new()
        };

        {
            let WorldInner { conn, cache, kinds, .. } = &mut *guard;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sql_err)?;
            tx.execute(
            "INSERT INTO things_workspaces
                (workspace, parent, name, kind, is_session, private, shows_things, opens_with, archived_at, origin, disabled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0)
             ON CONFLICT(workspace) DO UPDATE SET
                parent = excluded.parent,
                name = excluded.name,
                kind = excluded.kind,
                is_session = excluded.is_session,
                private = excluded.private,
                shows_things = excluded.shows_things,
                opens_with = excluded.opens_with,
                origin = excluded.origin",
            params![
                args.workspace.as_str(),
                args.parent.as_ref().map(WorkspaceId::as_str),
                &args.name,
                &args.kind,
                i64::from(args.is_session),
                i64::from(args.private),
                i64::from(args.shows_things),
                args.opens_with.as_deref(),
                NOT_ARCHIVED,
                args.origin.as_deref(),
            ],
        )
        .map_err(map_sql_err)?;

            if args.is_session {
                let own_agents = SetRoleArgs {
                    at: args.workspace.as_str().to_owned(),
                    party: Party::Agent {
                        session: args.workspace.clone(),
                    },
                    role: Role::Editor,
                    extras: Vec::new(),
                    source: RoleSource::System {
                        as_role: SystemRoleKind::OwnAgents,
                    },
                };
                set_role_tx(&tx, cache, kinds, own_agents, true)?;
            }
            for owner in owners_for_pi {
                let owner_row = SetRoleArgs {
                    at: args.workspace.as_str().to_owned(),
                    party: Party::Person { person: owner },
                    role: Role::Admin,
                    extras: Vec::new(),
                    source: RoleSource::System {
                        as_role: SystemRoleKind::Owner,
                    },
                };
                set_role_tx(&tx, cache, kinds, owner_row, true)?;
            }
            tx.commit().map_err(map_sql_err)?;
        }
        guard.reload_cache()
    }

    /// Reparents `workspace` under `new_parent`, rejecting any cycle (self-parent or descendant parent).
    pub fn reparent_workspace(&self, workspace: &WorkspaceId, new_parent: &WorkspaceId) -> Result<(), WorldError> {
        let mut guard = self.lock();
        if !guard.cache.workspaces.contains_key(workspace.as_str()) {
            return Err(WorldError::NotFound {
                entity: "workspace",
                id: workspace.as_str().to_owned(),
            });
        }
        if !guard.cache.workspaces.contains_key(new_parent.as_str()) {
            return Err(WorldError::NotFound {
                entity: "workspace",
                id: new_parent.as_str().to_owned(),
            });
        }
        let mut cursor = Some(new_parent.as_str());
        let mut steps = 0usize;
        let limit = guard.cache.workspaces.len().saturating_add(1);
        while let Some(at) = cursor {
            if at == workspace.as_str() || steps >= limit {
                return Err(WorldError::CycleDetected {
                    workspace: workspace.clone(),
                    new_parent: new_parent.clone(),
                });
            }
            steps += 1;
            cursor = guard
                .cache
                .workspaces
                .get(at)
                .and_then(|rec| rec.parent.as_ref().map(WorkspaceId::as_str));
        }

        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        tx.execute(
            "UPDATE things_workspaces SET parent = ?1 WHERE workspace = ?2 AND archived_at = ?3",
            params![new_parent.as_str(), workspace.as_str(), NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()
    }

    /// Sets `workspace`'s `private` flag; refuses `private = false` while any outside agent row or elevation is live (`openRefusal`).
    pub fn set_private(&self, workspace: &WorkspaceId, private: bool) -> Result<(), WorldError> {
        let mut guard = self.lock();
        if !guard.cache.workspaces.contains_key(workspace.as_str()) {
            return Err(WorldError::NotFound {
                entity: "workspace",
                id: workspace.as_str().to_owned(),
            });
        }
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        if !private {
            open_refusal(&tx, workspace)?;
        }
        tx.execute(
            "UPDATE things_workspaces SET private = ?1 WHERE workspace = ?2 AND archived_at = ?3",
            params![i64::from(private), workspace.as_str(), NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()
    }

    pub fn set_shows_things(&self, workspace: &WorkspaceId, shows_things: bool) -> Result<(), WorldError> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let changed = tx
            .execute(
                "UPDATE things_workspaces SET shows_things = ?1 WHERE workspace = ?2 AND archived_at = ?3",
                params![i64::from(shows_things), workspace.as_str(), NOT_ARCHIVED],
            )
            .map_err(map_sql_err)?;
        if changed == 0 {
            return Err(WorldError::NotFound {
                entity: "workspace",
                id: workspace.as_str().to_owned(),
            });
        }
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()
    }

    pub fn set_workspace_disabled(&self, workspace: &WorkspaceId, disabled: bool) -> Result<(), WorldError> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let changed = tx
            .execute(
                "UPDATE things_workspaces SET disabled = ?1 WHERE workspace = ?2",
                params![i64::from(disabled), workspace.as_str()],
            )
            .map_err(map_sql_err)?;
        if changed == 0 {
            return Err(WorldError::NotFound {
                entity: "workspace",
                id: workspace.as_str().to_owned(),
            });
        }
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()
    }

    pub fn put_thing(&self, args: PutThingArgs) -> Result<(), WorldError> {
        let mut guard = self.lock();
        if !guard.cache.workspaces.contains_key(args.workspace.as_str()) {
            return Err(WorldError::NotFound {
                entity: "workspace",
                id: args.workspace.as_str().to_owned(),
            });
        }
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        tx.execute(
            "INSERT INTO things_things
                (thing, workspace, kind, name, fixed, archived_at, origin, disabled, seeded)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8)
             ON CONFLICT(thing) DO UPDATE SET
                workspace = excluded.workspace,
                kind = excluded.kind,
                name = excluded.name,
                fixed = excluded.fixed,
                origin = excluded.origin,
                seeded = excluded.seeded",
            params![
                args.thing.as_str(),
                args.workspace.as_str(),
                &args.kind,
                &args.name,
                i64::from(args.fixed),
                NOT_ARCHIVED,
                args.origin.as_deref(),
                i64::from(args.seeded),
            ],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        guard.cache.upsert_thing(ThingRecord {
            thing: args.thing,
            workspace: args.workspace,
            kind: args.kind,
            name: args.name,
            fixed: args.fixed,
            archived_at: NOT_ARCHIVED,
            origin: args.origin,
            disabled: false,
            seeded: args.seeded,
        });
        Ok(())
    }

    pub fn invalidate_role_memo(&self) {
        self.lock().cache.invalidate_role_memo();
    }

    /// Moves `thing` to `destination`; atomically marks any session `Private` whose agents hold a non-None row on `thing`.
    pub fn move_thing(&self, thing: &ThingId, destination: &WorkspaceId) -> Result<bool, WorldError> {
        let mut guard = self.lock();
        if !guard.cache.things.contains_key(thing.as_str()) {
            return Err(WorldError::NotFound {
                entity: "thing",
                id: thing.as_str().to_owned(),
            });
        }
        if !guard.cache.workspaces.contains_key(destination.as_str()) {
            return Err(WorldError::NotFound {
                entity: "workspace",
                id: destination.as_str().to_owned(),
            });
        }
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        tx.execute(
            "UPDATE things_things SET workspace = ?1 WHERE thing = ?2 AND archived_at = ?3",
            params![destination.as_str(), thing.as_str(), NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;

        let mut agent_sessions = Vec::new();
        {
            let mut stmt = tx
                .prepare(
                    "SELECT party_json, role FROM things_roles
                     WHERE at = ?1 AND archived_at = ?2 AND party_key LIKE 'agent:%'",
                )
                .map_err(map_sql_err)?;
            let mut rows = stmt.query(params![thing.as_str(), NOT_ARCHIVED]).map_err(map_sql_err)?;
            while let Some(row) = rows.next().map_err(map_sql_err)? {
                let party_json: String = row.get(0).map_err(map_sql_err)?;
                let role_raw: String = row.get(1).map_err(map_sql_err)?;
                if parse_role(&role_raw)? == Role::None {
                    continue;
                }
                let party: Party =
                    serde_json::from_str(&party_json).map_err(|err| WorldError::Storage(err.to_string()))?;
                if let Party::Agent { session } = party {
                    agent_sessions.push(session);
                }
            }
        }
        let mut closed_any = false;
        for session in agent_sessions {
            if close_outside(&tx, &session, destination)? {
                closed_any = true;
            }
        }
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()?;
        Ok(closed_any)
    }

    pub fn set_thing_disabled(&self, thing: &ThingId, disabled: bool) -> Result<(), WorldError> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let changed = tx
            .execute(
                "UPDATE things_things SET disabled = ?1 WHERE thing = ?2",
                params![i64::from(disabled), thing.as_str()],
            )
            .map_err(map_sql_err)?;
        if changed == 0 {
            return Err(WorldError::NotFound {
                entity: "thing",
                id: thing.as_str().to_owned(),
            });
        }
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()
    }

    pub fn set_switch(&self, workspace: &WorkspaceId, thing: &ThingId, shown: bool) -> Result<(), WorldError> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        tx.execute(
            "INSERT INTO things_switches (workspace, thing, shown, archived_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(workspace, thing) DO UPDATE SET shown = excluded.shown, archived_at = excluded.archived_at",
            params![workspace.as_str(), thing.as_str(), i64::from(shown), NOT_ARCHIVED],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()
    }

    pub fn set_role(&self, args: SetRoleArgs) -> Result<RoleCommit, WorldError> {
        let mut guard = self.lock();
        let commit = {
            let WorldInner { conn, cache, kinds, .. } = &mut *guard;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sql_err)?;
            let commit = set_role_tx(&tx, cache, kinds, args, false)?;
            tx.commit().map_err(map_sql_err)?;
            commit
        };
        guard.reload_cache()?;
        Ok(commit)
    }

    pub fn remove_role(&self, at: &str, party: &Party) -> Result<bool, WorldError> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let removed = remove_role_tx(&tx, at, party)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()?;
        Ok(removed)
    }

    /// Grants an elevation in one atomic SQLite transaction, calling `closeOutside` for outside agent elevations.
    pub fn grant_elevation(&self, args: GrantElevationArgs, now_ms: i64) -> Result<ElevationCommit, WorldError> {
        let mut guard = self.lock();
        let commit = {
            let WorldInner { conn, cache, .. } = &mut *guard;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sql_err)?;
            let commit = grant_elevation_tx(&tx, cache, args, now_ms)?;
            tx.commit().map_err(map_sql_err)?;
            commit
        };
        guard.reload_cache()?;
        Ok(commit)
    }

    /// Revokes a live elevation without touching any underlying role row at the same place.
    pub fn revoke_elevation(
        &self,
        at: &WorkspaceId,
        party: &Party,
        by: Option<PrincipalId>,
    ) -> Result<Option<ElevationRecord>, WorldError> {
        let mut guard = self.lock();
        let seq = guard.notice_seq;
        guard.notice_seq += 1;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let removed = revoke_elevation_tx(&tx, at, party, by, seq)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()?;
        Ok(removed)
    }

    /// Timer-driven expiry write: deletes all elevations with `0 < until_ms <= now_ms` without touching role rows.
    pub fn expire_elevations(&self, now_ms: i64) -> Result<Vec<ElevationRecord>, WorldError> {
        let mut guard = self.lock();
        let seq_base = guard.notice_seq;
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let ended = expire_elevations_tx(&tx, now_ms, seq_base)?;
        tx.commit().map_err(map_sql_err)?;
        guard.notice_seq += ended.len() as u64 + 1;
        guard.reload_cache()?;
        Ok(ended)
    }

    pub fn next_elevation_end(&self) -> Result<Option<i64>, WorldError> {
        let guard = self.lock();
        guard
            .conn
            .query_row(
                "SELECT until_ms FROM things_elevations WHERE until_ms > ?1 ORDER BY until_ms ASC LIMIT 1",
                [NO_TIME],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)
    }

    pub fn archive_workspace(&self, workspace: &WorkspaceId) -> Result<i64, WorldError> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let stamp = archive_workspace_tx(&tx, workspace)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()?;
        Ok(stamp)
    }

    pub fn restore_workspace(&self, workspace: &WorkspaceId) -> Result<bool, WorldError> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let restored = restore_workspace_tx(&tx, workspace)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()?;
        Ok(restored)
    }

    pub fn archive_thing(&self, thing: &ThingId) -> Result<i64, WorldError> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let stamp = archive_thing_tx(&tx, thing)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()?;
        Ok(stamp)
    }

    pub fn restore_thing(&self, thing: &ThingId) -> Result<bool, WorldError> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let restored = restore_thing_tx(&tx, thing)?;
        tx.commit().map_err(map_sql_err)?;
        guard.reload_cache()?;
        Ok(restored)
    }
}

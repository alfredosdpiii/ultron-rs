//! Pre-move loss analysis (`move-report.ts`) and outside workspace-managed group use discovery (`tree.ts`).

use crate::things::cache::WorldCache;
use crate::things::moves::types::{
    LostParty, LostThing, MoveError, MoveLosses, MovedUses, OutsideUses, ReportedLosses,
};
use crate::things::role_at::{CacheWalkRows, access_of, role_at, thing_answer, walk_of};
use crate::things::schema::map_sql_err;
use roam_core::access::{Audience, CallerParties, WalkStep, role_at as pure_role_at};
use roam_core::id::{ThingId, WorkspaceId};
use roam_core::ports::access::Role;
use roam_core::world::{Caller, KindRegistry, ManagedBy, NOT_ARCHIVED, Party, party_key};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{BTreeSet, HashMap};

/// Computes exact things and parties lost when `workspace` moves to right below `to` (`moveLosses`).
pub(crate) fn move_losses(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    workspace: &WorkspaceId,
    to: &WorkspaceId,
) -> MoveLosses {
    let things = lost_things(cache, kinds, workspace, to);
    let parties = lost_parties(cache, kinds, workspace, to);
    MoveLosses { things, parties }
}

fn lost_things(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    workspace: &WorkspaceId,
    to: &WorkspaceId,
) -> Vec<ThingId> {
    let now = access_of(cache, kinds, workspace);
    let after = access_of(cache, kinds, to);
    let replaced: BTreeSet<String> = after
        .things
        .values()
        .filter(|given| kinds.overrides(&given.kind))
        .map(|given| given.kind.clone())
        .collect();

    let mut lost = Vec::new();
    for (thing, given) in &now.things {
        if given.at == *workspace || replaced.contains(&given.kind) || after.things.contains_key(thing) {
            continue;
        }
        if new_agents_have_ticks(cache, kinds, workspace, thing, &given.kind) {
            lost.push(thing.clone());
        }
    }
    lost.sort();
    lost
}

fn new_agents_have_ticks(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    workspace: &WorkspaceId,
    thing: &ThingId,
    kind: &str,
) -> bool {
    let Some(ws_rec) = cache.workspaces.get(workspace.as_str()) else {
        return false;
    };
    if !ws_rec.shows_things {
        return false;
    }
    let table = kinds.table_of(kind);
    let editor = roam_core::ports::access::RoleAnswer {
        role: Role::Editor,
        extras: Vec::new(),
        decided: None,
    };
    if !roam_core::access::ticks_of_role(table, &editor, Audience::Agents).is_empty() {
        return true;
    }
    let probe = Caller::Agent {
        session: workspace.clone(),
    };
    thing_answer(cache, kinds, &probe, workspace, thing).is_some_and(|ans| !ans.ticks.is_empty())
}

fn lost_parties(cache: &WorldCache, kinds: &KindRegistry, workspace: &WorkspaceId, to: &WorkspaceId) -> Vec<String> {
    let Some(line) = cache.workspaces.get(workspace.as_str()) else {
        return Vec::new();
    };
    let (Some(before), Some(to_walk)) = (walk_of(cache, kinds, workspace), walk_of(cache, kinds, to)) else {
        return Vec::new();
    };
    let mut moved = Vec::with_capacity(to_walk.len() + 1);
    moved.push(WalkStep {
        at: workspace.as_str().to_owned(),
        private: line.private,
    });
    moved.extend(to_walk);

    let candidates = ancestor_party_keys(cache, &before);
    let rows = CacheWalkRows::live(cache);
    let mut lost = Vec::new();
    for key in candidates {
        let of = parties_of_key(cache, &key);
        let before_role = pure_role_at(&of, &before, &rows).role;
        let after_role = pure_role_at(&of, &moved, &rows).role;
        if before_role != Role::None && after_role == Role::None {
            lost.push(key);
        }
    }
    lost
}

fn ancestor_party_keys(cache: &WorldCache, before: &[WalkStep]) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for step in before.iter().skip(1) {
        if let Some(roles) = cache.roles_by_at.get(&step.at) {
            keys.extend(roles.keys().cloned());
        }
        if let Some(elevs) = cache.elevations_by_at.get(&step.at) {
            keys.extend(elevs.keys().cloned());
        }
    }
    keys
}

fn parties_of_key(cache: &WorldCache, key: &str) -> CallerParties {
    let groups = cache.person_groups.get(key).cloned().unwrap_or_default();
    CallerParties {
        own: key.to_owned(),
        groups,
    }
}

/// Caller context for filtering pre-move losses under the hidden-names rule.
pub struct ReportFilter<'a> {
    pub parent: &'a WorkspaceId,
    pub caller: &'a Caller,
    pub group_uses: MovedUses,
}

/// Applies the caller's hidden-names visibility rule at `filter.parent` (`reportedLosses`).
pub(crate) fn reported_losses(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    filter: &ReportFilter<'_>,
    losses: &MoveLosses,
) -> ReportedLosses {
    let (things, unseen_things) = filter_visible_things(cache, kinds, filter, &losses.things);
    let (parties, unseen_parties) = filter_visible_parties(cache, kinds, filter, &losses.parties);
    ReportedLosses {
        things,
        unseen_things,
        parties,
        unseen_parties,
        group_uses: filter.group_uses,
    }
}

fn filter_visible_things(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    filter: &ReportFilter<'_>,
    lost: &[ThingId],
) -> (Vec<LostThing>, usize) {
    let mut visible = Vec::new();
    let mut unseen = 0usize;
    for thing in lost {
        let Some(row) = cache.things.get(thing.as_str()).cloned() else {
            unseen += 1;
            continue;
        };
        if thing_answer(cache, kinds, filter.caller, filter.parent, thing).is_some() {
            visible.push(LostThing {
                thing: thing.clone(),
                kind: row.kind,
                name: row.name,
            });
        } else {
            unseen += 1;
        }
    }
    (visible, unseen)
}

fn filter_visible_parties(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    filter: &ReportFilter<'_>,
    lost_keys: &[String],
) -> (Vec<LostParty>, usize) {
    let role = role_at(cache, kinds, filter.caller, filter.parent).role;
    if !matches!(filter.caller, Caller::Server) && role < Role::Participant {
        return (Vec::new(), lost_keys.len());
    }
    let Some(walk) = walk_of(cache, kinds, filter.parent) else {
        return (Vec::new(), lost_keys.len());
    };
    let rows = CacheWalkRows::live(cache);
    let mut visible = Vec::new();
    let mut unseen = 0usize;
    for key in lost_keys {
        let ans = pure_role_at(&parties_of_key(cache, key), &walk, &rows);
        if ans.role == Role::None {
            unseen += 1;
        } else {
            visible.push(LostParty {
                party_key: key.clone(),
                name: party_display_name(cache, key),
                role: ans.role,
                extras: ans.extras,
            });
        }
    }
    (visible, unseen)
}

fn party_display_name(cache: &WorldCache, key: &str) -> String {
    if let Some(person) = cache.persons.get(key) {
        return person.name.clone();
    }
    if let Some(gid) = key.strip_prefix("group:") {
        return cache.groups.get(gid).map_or_else(|| gid.to_owned(), |g| g.name.clone());
    }
    if let Some(sid) = key.strip_prefix("agent:") {
        return cache
            .workspaces
            .get(sid)
            .map_or_else(|| sid.to_owned(), |w| w.name.clone());
    }
    key.to_owned()
}

fn move_sql_err(err: rusqlite::Error) -> MoveError {
    MoveError::World(map_sql_err(err))
}

/// Finds all role rows, elevations, and group invites inside `workspace`'s subtree (live or archived)
/// that reference groups managed by an ancestor left behind when moving to `to`.
pub(crate) fn outside_group_uses(
    conn: &Connection,
    cache: &WorldCache,
    workspace: &WorkspaceId,
    to: &WorkspaceId,
) -> Result<OutsideUses, MoveError> {
    let leaving = leaving_managers(cache, workspace, to);
    if leaving.is_empty() {
        return Ok(OutsideUses::default());
    }
    let subtree = full_subtree_ids(conn, workspace)?;
    let mut uses = OutsideUses::default();
    for manager in leaving {
        collect_manager_group_uses(conn, cache, &manager, &subtree, &mut uses)?;
    }
    Ok(uses)
}

fn leaving_managers(cache: &WorldCache, workspace: &WorkspaceId, to: &WorkspaceId) -> Vec<WorkspaceId> {
    let staying: BTreeSet<WorkspaceId> = ancestor_chain(cache, to).into_iter().collect();
    ancestor_chain(cache, workspace)
        .into_iter()
        .skip(1)
        .filter(|anc| !staying.contains(anc))
        .collect()
}

fn ancestor_chain(cache: &WorldCache, start: &WorkspaceId) -> Vec<WorkspaceId> {
    let mut chain = Vec::new();
    let mut cursor = Some(start.clone());
    let limit = cache.workspaces.len().saturating_add(1);
    while let Some(ws) = cursor {
        if chain.len() >= limit {
            break;
        }
        let parent = cache.workspaces.get(ws.as_str()).and_then(|rec| rec.parent.clone());
        chain.push(ws);
        cursor = parent;
    }
    chain
}

fn full_subtree_ids(conn: &Connection, root: &WorkspaceId) -> Result<BTreeSet<String>, MoveError> {
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut stmt = conn
        .prepare("SELECT workspace, parent FROM things_workspaces WHERE parent IS NOT NULL")
        .map_err(move_sql_err)?;
    let mut rows = stmt.query([]).map_err(move_sql_err)?;
    while let Some(row) = rows.next().map_err(move_sql_err)? {
        let ws: String = row.get(0).map_err(move_sql_err)?;
        let parent: String = row.get(1).map_err(move_sql_err)?;
        children.entry(parent).or_default().push(ws);
    }

    let mut visited = BTreeSet::new();
    let mut stack = vec![root.as_str().to_owned()];
    while let Some(curr) = stack.pop() {
        if !visited.insert(curr.clone()) {
            continue;
        }
        if let Some(kids) = children.get(&curr) {
            stack.extend(kids.iter().cloned());
        }
    }
    Ok(visited)
}

fn collect_manager_group_uses(
    conn: &Connection,
    cache: &WorldCache,
    manager: &WorkspaceId,
    subtree: &BTreeSet<String>,
    uses: &mut OutsideUses,
) -> Result<(), MoveError> {
    for group in cache.groups.values() {
        if group.managed_by
            != (ManagedBy::Workspace {
                workspace: manager.clone(),
            })
        {
            continue;
        }
        let pkey = party_key(&Party::Group {
            group: group.group.clone(),
        });
        collect_group_role_uses(conn, &pkey, subtree, &mut uses.roles)?;
        collect_group_elev_uses(conn, &pkey, subtree, &mut uses.elevations)?;
        collect_group_invite_uses(conn, group.group.as_str(), subtree, &mut uses.invites)?;
    }
    Ok(())
}

fn query_one_col(conn: &Connection, sql: &str, param: &dyn rusqlite::ToSql) -> Result<Vec<String>, MoveError> {
    let mut stmt = conn.prepare(sql).map_err(move_sql_err)?;
    let mut rows = stmt.query([param]).map_err(move_sql_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(move_sql_err)? {
        out.push(row.get(0).map_err(move_sql_err)?);
    }
    Ok(out)
}

fn collect_group_role_uses(
    conn: &Connection,
    pkey: &str,
    subtree: &BTreeSet<String>,
    out: &mut Vec<(String, String)>,
) -> Result<(), MoveError> {
    for at in query_one_col(conn, "SELECT at FROM things_roles WHERE party_key = ?1", &pkey)? {
        if subtree.contains(&place_of_any(conn, &at)?) {
            out.push((at, pkey.to_owned()));
        }
    }
    Ok(())
}

fn collect_group_elev_uses(
    conn: &Connection,
    pkey: &str,
    subtree: &BTreeSet<String>,
    out: &mut Vec<(WorkspaceId, String)>,
) -> Result<(), MoveError> {
    for at in query_one_col(conn, "SELECT at FROM things_elevations WHERE party_key = ?1", &pkey)? {
        if subtree.contains(&at) {
            let ws = WorkspaceId::try_from(at)
                .map_err(|e| MoveError::World(roam_core::world::WorldError::Storage(e.to_string())))?;
            out.push((ws, pkey.to_owned()));
        }
    }
    Ok(())
}

fn collect_group_invite_uses(
    conn: &Connection,
    group_id: &str,
    subtree: &BTreeSet<String>,
    out: &mut Vec<String>,
) -> Result<(), MoveError> {
    let mut stmt = conn
        .prepare("SELECT invite, workspace FROM things_group_invites WHERE group_id = ?1")
        .map_err(move_sql_err)?;
    let mut rows = stmt.query([group_id]).map_err(move_sql_err)?;
    while let Some(row) = rows.next().map_err(move_sql_err)? {
        let invite: String = row.get(0).map_err(move_sql_err)?;
        let ws: String = row.get(1).map_err(move_sql_err)?;
        if subtree.contains(&ws) {
            out.push(invite);
        }
    }
    Ok(())
}

fn place_of_any(conn: &Connection, at: &str) -> Result<String, MoveError> {
    let thing_ws: Option<String> = conn
        .query_row("SELECT workspace FROM things_things WHERE thing = ?1", [at], |r| {
            r.get(0)
        })
        .optional()
        .map_err(move_sql_err)?;
    Ok(thing_ws.unwrap_or_else(|| at.to_owned()))
}

/// Returns true iff any archived workspace currently exists strictly below `workspace`.
pub fn has_archived_descendant(conn: &Connection, workspace: &WorkspaceId) -> Result<bool, MoveError> {
    let subtree = full_subtree_ids(conn, workspace)?;
    let archived = query_one_col(
        conn,
        "SELECT workspace FROM things_workspaces WHERE archived_at != ?1",
        &NOT_ARCHIVED,
    )?;
    Ok(archived
        .iter()
        .any(|ws| ws != workspace.as_str() && subtree.contains(ws)))
}

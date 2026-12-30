use super::cache::WorldCache;
use roam_core::access::{
    Audience, CallerParties, OpenedThrough, RoleRowView, WalkRows, WalkStep, home_walk_of, no_role,
    role_at as pure_role_at, thing_role, thing_side_of, ticks_of_role, ticks_through,
};
use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::{AccessDecision, Role, RoleAnswer};
use roam_core::world::{
    Caller, EffectiveThingEntry, KindRegistry, Party, RoleSource, SystemRoleKind, ThingAnswer, ThingHere, ThingRecord,
    WorkspaceAccess, WorkspaceEntries, WorkspaceRecord, access_here, party_key,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

const SERVER_ROLE: RoleAnswer = RoleAnswer {
    role: Role::Admin,
    extras: Vec::new(),
    decided: None,
};

pub(crate) struct CacheWalkRows<'a> {
    pub(crate) cache: &'a WorldCache,
    pub(crate) skip_target: Option<(&'a str, &'a str)>,
    pub(crate) allow_elevations: bool,
    pub(crate) skip_owner_system: bool,
}

impl<'a> CacheWalkRows<'a> {
    pub(crate) fn live(cache: &'a WorldCache) -> Self {
        Self {
            cache,
            skip_target: None,
            allow_elevations: true,
            skip_owner_system: false,
        }
    }
}

impl WalkRows for CacheWalkRows<'_> {
    fn row(&self, at: &str, party_key: &str) -> Option<RoleRowView> {
        if let Some((skip_at, skip_party)) = self.skip_target
            && at == skip_at
            && party_key == skip_party
        {
            return None;
        }
        let rec = self.cache.roles_by_at.get(at)?.get(party_key)?;
        if self.skip_owner_system
            && matches!(
                rec.source,
                RoleSource::System {
                    as_role: SystemRoleKind::Owner
                }
            )
        {
            return None;
        }
        Some(RoleRowView {
            role: rec.role,
            extras: rec.extras.clone(),
        })
    }

    fn elevated(&self, at: &str, party_key: &str) -> bool {
        if !self.allow_elevations {
            return false;
        }
        self.cache
            .elevations_by_at
            .get(at)
            .is_some_and(|map| map.contains_key(party_key))
    }
}

pub(crate) fn is_workspace_disabled(ws: &WorkspaceRecord, kinds: &KindRegistry) -> bool {
    if ws.disabled || kinds.is_kind_disabled(&ws.kind) {
        return true;
    }
    ws.origin
        .as_deref()
        .is_some_and(|origin| kinds.is_origin_disabled(origin))
}

pub(crate) fn is_thing_disabled(thing: &ThingRecord, kinds: &KindRegistry) -> bool {
    if thing.disabled || kinds.is_kind_disabled(&thing.kind) {
        return true;
    }
    thing
        .origin
        .as_deref()
        .is_some_and(|origin| kinds.is_origin_disabled(origin))
}

pub(crate) fn caller_parties(cache: &WorldCache, caller: &Caller) -> Option<CallerParties> {
    match caller {
        Caller::Server => None,
        Caller::Person { person } => {
            let own = party_key(&Party::Person { person: person.clone() });
            let groups = cache.person_groups.get(person.as_str()).cloned().unwrap_or_default();
            Some(CallerParties { own, groups })
        }
        Caller::Agent { session } => Some(CallerParties {
            own: party_key(&Party::Agent {
                session: session.clone(),
            }),
            groups: Vec::new(),
        }),
    }
}

pub(crate) const fn caller_audience(caller: &Caller) -> Audience {
    match caller {
        Caller::Agent { .. } => Audience::Agents,
        Caller::Person { .. } | Caller::Server => Audience::People,
    }
}

/// Computes a person's role along `path` ignoring system-owner rows (used for request owner-fallback classification).
pub(crate) fn ordinary_person_role_at(cache: &WorldCache, path: &[WalkStep], person: &PrincipalId) -> Role {
    let caller = Caller::Person { person: person.clone() };
    let Some(parties) = caller_parties(cache, &caller) else {
        return Role::None;
    };
    let rows = CacheWalkRows {
        cache,
        skip_target: None,
        allow_elevations: true,
        skip_owner_system: true,
    };
    pure_role_at(&parties, path, &rows).role
}

/// Builds the walk from `workspace` up to Pi; returns `None` if any workspace on the path is missing or disabled.
pub(crate) fn walk_of(cache: &WorldCache, kinds: &KindRegistry, workspace: &WorkspaceId) -> Option<Vec<WalkStep>> {
    let mut walk = Vec::new();
    let mut cursor = Some(workspace.as_str());
    let mut visited = 0usize;
    let limit = cache.workspaces.len().saturating_add(1);
    while let Some(at) = cursor {
        if visited >= limit {
            return None;
        }
        visited += 1;
        let line = cache.workspaces.get(at)?;
        if is_workspace_disabled(line, kinds) {
            return None;
        }
        walk.push(WalkStep {
            at: line.workspace.as_str().to_owned(),
            private: line.private,
        });
        cursor = line.parent.as_ref().map(WorkspaceId::as_str);
    }
    Some(walk)
}

fn map_has_any_party<V>(map: &HashMap<String, V>, parties: &CallerParties) -> bool {
    let party_count = parties.groups.len() + 1;
    if map.len() <= party_count {
        map.keys()
            .any(|key| key == &parties.own || parties.groups.iter().any(|g| g == key))
    } else {
        map.contains_key(&parties.own) || parties.groups.iter().any(|g| map.contains_key(g))
    }
}

fn has_rows_at(cache: &WorldCache, at: &str, parties: &CallerParties) -> bool {
    cache
        .roles_by_at
        .get(at)
        .is_some_and(|roles| map_has_any_party(roles, parties))
        || cache
            .elevations_by_at
            .get(at)
            .is_some_and(|elevs| map_has_any_party(elevs, parties))
}

/// Computes `caller`'s role at `workspace`, using the World's per-(caller, workspace) memo.
pub(crate) fn role_at(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    caller: &Caller,
    workspace: &WorkspaceId,
) -> RoleAnswer {
    let Some(parties) = caller_parties(cache, caller) else {
        return SERVER_ROLE;
    };
    let caller_key = caller.caller_key();
    let ws_key = workspace.as_str().to_owned();
    if let Some(kept) = cache.memos.role_by_caller_ws.get(&(caller_key.clone(), ws_key.clone())) {
        return kept.clone();
    }

    let line = cache.workspaces.get(&ws_key).cloned();
    let answer = match line {
        None => no_role(),
        Some(ref rec) if is_workspace_disabled(rec, kinds) => no_role(),
        Some(ref rec) if !rec.private && rec.parent.is_some() && !has_rows_at(cache, &ws_key, &parties) => {
            match &rec.parent {
                Some(parent) => role_at(cache, kinds, caller, parent),
                None => no_role(),
            }
        }
        Some(_) => match walk_of(cache, kinds, workspace) {
            None => no_role(),
            Some(walk) => pure_role_at(&parties, &walk, &CacheWalkRows::live(cache)),
        },
    };
    cache
        .memos
        .role_by_caller_ws
        .insert((caller_key, ws_key), answer.clone());
    answer
}

/// Computes `WorkspaceAccess` at `workspace` (recursive top-down memoized projection matching `accessHere`).
pub(crate) fn access_of(cache: &mut WorldCache, kinds: &KindRegistry, workspace: &WorkspaceId) -> Arc<WorkspaceAccess> {
    if let Some(kept) = cache.memos.access_by_ws.get(workspace.as_str()) {
        return Arc::clone(kept);
    }
    let Some(line) = cache.workspaces.get(workspace.as_str()).cloned() else {
        return Arc::new(WorkspaceAccess::default());
    };
    if is_workspace_disabled(&line, kinds) {
        return Arc::new(WorkspaceAccess::default());
    }
    let above = match &line.parent {
        None => Arc::new(WorkspaceAccess::default()),
        Some(parent) => {
            let parent_access = access_of(cache, kinds, parent);
            if parent_access.own.is_none() {
                return Arc::new(WorkspaceAccess::default());
            }
            parent_access
        }
    };
    let own_things: Vec<(ThingId, String)> =
        cache
            .things_by_workspace
            .get(workspace.as_str())
            .map_or_default(|items| {
                items
                    .iter()
                    .filter(|(thing_id, _)| {
                        cache
                            .things
                            .get(thing_id.as_str())
                            .is_some_and(|rec| !is_thing_disabled(rec, kinds))
                    })
                    .cloned()
                    .collect()
            });
    let empty_switches = BTreeMap::new();
    let switches = cache
        .switches_by_workspace
        .get(workspace.as_str())
        .unwrap_or(&empty_switches);

    let computed = if line.shows_things && own_things.is_empty() && switches.is_empty() {
        WorkspaceAccess {
            things: above.things.clone(),
            own: Some(workspace.clone()),
        }
    } else {
        let entries = WorkspaceEntries {
            workspace,
            shows_things: line.shows_things,
            things: &own_things,
            switches,
        };
        access_here(&above, &entries, kinds)
    };
    let arc = Arc::new(computed);
    cache
        .memos
        .access_by_ws
        .insert(workspace.as_str().to_owned(), Arc::clone(&arc));
    arc
}

fn thing_direct_rows(cache: &WorldCache, thing: &ThingId, parties: &CallerParties) -> Vec<RoleRowView> {
    let Some(rows_at_thing) = cache.roles_by_at.get(thing.as_str()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for key in std::iter::once(parties.own.as_str()).chain(parties.groups.iter().map(String::as_str)) {
        if let Some(rec) = rows_at_thing.get(key) {
            out.push(RoleRowView {
                role: rec.role,
                extras: rec.extras.clone(),
            });
        }
    }
    out
}

pub(crate) fn role_on_given(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    caller: &Caller,
    workspace: &WorkspaceId,
    thing: &ThingId,
    given: &ThingHere,
) -> RoleAnswer {
    let Some(parties) = caller_parties(cache, caller) else {
        return SERVER_ROLE;
    };
    let direct_rows = thing_direct_rows(cache, thing, &parties);
    let home = if direct_rows.is_empty() {
        role_at(cache, kinds, caller, &given.at)
    } else {
        match walk_of(cache, kinds, &given.at) {
            None => no_role(),
            Some(place_walk) => {
                let walk = home_walk_of(thing.as_str(), &place_walk);
                pure_role_at(&parties, &walk, &CacheWalkRows::live(cache))
            }
        }
    };
    let side = thing_side_of(home, &direct_rows);
    if given.at == *workspace {
        thing_role(&side, OpenedThrough::Home)
    } else {
        let through = role_at(cache, kinds, caller, workspace);
        thing_role(&side, OpenedThrough::Below { through: &through })
    }
}

pub(crate) fn role_on(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    caller: &Caller,
    workspace: &WorkspaceId,
    thing: &ThingId,
) -> RoleAnswer {
    let access = access_of(cache, kinds, workspace);
    let Some(given) = access.things.get(thing).cloned() else {
        return no_role();
    };
    role_on_given(cache, kinds, caller, workspace, thing, &given)
}

fn depths_of(cache: &WorldCache, workspace: &WorkspaceId) -> HashMap<WorkspaceId, usize> {
    let mut depths = HashMap::new();
    let mut cursor = Some(workspace.clone());
    let mut depth = 0usize;
    let limit = cache.workspaces.len().saturating_add(1);
    while let Some(ws_id) = cursor {
        if depth >= limit {
            break;
        }
        depths.insert(ws_id.clone(), depth);
        cursor = cache.workspaces.get(ws_id.as_str()).and_then(|rec| rec.parent.clone());
        depth += 1;
    }
    depths
}

pub(crate) fn thing_answer(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    caller: &Caller,
    workspace: &WorkspaceId,
    thing: &ThingId,
) -> Option<ThingAnswer> {
    let access = access_of(cache, kinds, workspace);
    let given = access.things.get(thing)?.clone();
    let depths = depths_of(cache, workspace);
    thing_answer_with_depths(cache, kinds, caller, workspace, thing, &given, &depths)
}

fn thing_answer_with_depths(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    caller: &Caller,
    workspace: &WorkspaceId,
    thing: &ThingId,
    given: &ThingHere,
    depths: &HashMap<WorkspaceId, usize>,
) -> Option<ThingAnswer> {
    let rec = cache.things.get(thing.as_str())?.clone();
    if is_thing_disabled(&rec, kinds) {
        return None;
    }
    let audience = caller_audience(caller);
    let table = kinds.table_of(&given.kind);
    let role = role_on_given(cache, kinds, caller, workspace, thing, given);
    let ticks = if given.at == *workspace {
        ticks_of_role(table, &role, audience)
    } else {
        let through = role_at(cache, kinds, caller, workspace);
        ticks_through(table, &role, &through, audience)
    };
    if ticks.is_empty() {
        return None;
    }
    let depth = depths.get(&given.at).copied().unwrap_or(0);
    Some(ThingAnswer {
        kind: given.kind.clone(),
        version: kinds.version_of(&given.kind),
        ticks,
        depth,
        name: rec.name,
        implements: kinds.interface_of(&given.kind),
    })
}

struct EffectiveCtx<'a> {
    cache: &'a WorldCache,
    kinds: &'a KindRegistry,
    parties: Option<&'a CallerParties>,
    audience: Audience,
    workspace: &'a WorkspaceId,
    through: &'a RoleAnswer,
    home_roles: &'a HashMap<WorkspaceId, RoleAnswer>,
}

fn compute_thing_role_and_ticks(
    ctx: &EffectiveCtx<'_>,
    thing_id: &ThingId,
    given: &ThingHere,
) -> (RoleAnswer, Vec<String>) {
    let role = match ctx.parties {
        None => SERVER_ROLE,
        Some(p) => {
            let direct = thing_direct_rows(ctx.cache, thing_id, p);
            let home = if direct.is_empty() {
                ctx.home_roles.get(&given.at).cloned().unwrap_or_else(no_role)
            } else {
                match walk_of(ctx.cache, ctx.kinds, &given.at) {
                    None => no_role(),
                    Some(place_walk) => {
                        let walk = home_walk_of(thing_id.as_str(), &place_walk);
                        pure_role_at(p, &walk, &CacheWalkRows::live(ctx.cache))
                    }
                }
            };
            let side = thing_side_of(home, &direct);
            if given.at == *ctx.workspace {
                thing_role(&side, OpenedThrough::Home)
            } else {
                thing_role(&side, OpenedThrough::Below { through: ctx.through })
            }
        }
    };
    let table = ctx.kinds.table_of(&given.kind);
    let ticks = if given.at == *ctx.workspace {
        ticks_of_role(table, &role, ctx.audience)
    } else {
        ticks_through(table, &role, ctx.through, ctx.audience)
    };
    (role, ticks)
}

/// Computes all effective things visible to `caller` in `workspace`, ordered deterministically by `(depth, thing)`.
pub(crate) fn effective_things(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    caller: &Caller,
    workspace: &WorkspaceId,
) -> Vec<EffectiveThingEntry> {
    let access = access_of(cache, kinds, workspace);
    if access.own.is_none() {
        return Vec::new();
    }
    let depths = depths_of(cache, workspace);
    let audience = caller_audience(caller);
    let through = role_at(cache, kinds, caller, workspace);
    let mut home_roles: HashMap<WorkspaceId, RoleAnswer> = HashMap::with_capacity(depths.len());
    for ws_id in depths.keys() {
        home_roles.insert(ws_id.clone(), role_at(cache, kinds, caller, ws_id));
    }
    let parties = caller_parties(cache, caller);
    let ctx = EffectiveCtx {
        cache,
        kinds,
        parties: parties.as_ref(),
        audience,
        workspace,
        through: &through,
        home_roles: &home_roles,
    };
    let mut default_by_ws_kind: HashMap<(&str, &str), (RoleAnswer, Vec<String>)> = HashMap::new();
    let mut out = Vec::with_capacity(access.things.len());

    for (thing_id, given) in &access.things {
        let Some(rec) = cache.things.get(thing_id.as_str()) else {
            continue;
        };
        if is_thing_disabled(rec, kinds) {
            continue;
        }
        let has_direct = cache.roles_by_at.get(thing_id.as_str()).is_some_and(|m| !m.is_empty());
        let (role, ticks) = if !has_direct {
            default_by_ws_kind
                .entry((given.at.as_str(), given.kind.as_str()))
                .or_insert_with(|| compute_thing_role_and_ticks(&ctx, thing_id, given))
                .clone()
        } else {
            compute_thing_role_and_ticks(&ctx, thing_id, given)
        };
        if ticks.is_empty() {
            continue;
        }
        let depth = depths.get(&given.at).copied().unwrap_or(0);
        out.push(EffectiveThingEntry {
            thing: thing_id.clone(),
            home_workspace: given.at.clone(),
            depth,
            kind: given.kind.clone(),
            name: rec.name.clone(),
            role,
            ticks,
        });
    }
    // Nearest-last matches upstream list ordering (farthest first, then tie-break by thing ID).
    out.sort_by(|a, b| b.depth.cmp(&a.depth).then_with(|| a.thing.cmp(&b.thing)));
    out
}

pub(crate) fn evaluate_ticks(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    caller: &Caller,
    workspace: &WorkspaceId,
    thing: &ThingId,
    required_ticks: &[String],
) -> AccessDecision {
    let Some(answer) = thing_answer(cache, kinds, caller, workspace, thing) else {
        return AccessDecision::Deny {
            reason: "not_given".to_owned(),
        };
    };
    for req in required_ticks {
        if !answer.ticks.iter().any(|tick| tick == req) {
            return AccessDecision::Deny {
                reason: format!("missing_tick:{req}"),
            };
        }
    }
    let role = role_on(cache, kinds, caller, workspace, thing);
    AccessDecision::Allow {
        role: role.role,
        ticks: answer.ticks,
        decided: role.decided,
    }
}

/// Share-preview helper: evaluates `caller`'s role ignoring elevations (`grantedRole`), ignoring own row
/// (`inheritedRole`), or pretending `workspace` is `Private` (`whenPrivateRole`).
#[derive(Clone, Copy, Debug)]
pub(crate) enum PreviewMode {
    Granted,
    Inherited,
    WhenPrivate,
}

pub(crate) fn preview_role(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    caller: &Caller,
    workspace: &WorkspaceId,
    thing: Option<&ThingId>,
    mode: PreviewMode,
) -> RoleAnswer {
    let ignore_elevations = matches!(mode, PreviewMode::Granted);
    let ignore_own_at_target = matches!(mode, PreviewMode::Inherited);
    let force_workspace_private = matches!(mode, PreviewMode::WhenPrivate);
    let Some(parties) = caller_parties(cache, caller) else {
        return SERVER_ROLE;
    };
    let Some(mut walk) = walk_of(cache, kinds, workspace) else {
        return no_role();
    };
    if force_workspace_private && let Some(first) = walk.first_mut() {
        first.private = true;
    }
    let given_opt = if let Some(thing_id) = thing {
        let access = access_of(cache, kinds, workspace);
        let Some(given) = access.things.get(thing_id).cloned() else {
            return no_role();
        };
        Some(given)
    } else {
        None
    };
    let target_str = thing.map_or(workspace.as_str(), ThingId::as_str);
    let skip_target = ignore_own_at_target.then_some((target_str, parties.own.as_str()));
    let rows = CacheWalkRows {
        cache,
        skip_target,
        allow_elevations: !ignore_elevations,
        skip_owner_system: false,
    };
    let through = pure_role_at(&parties, &walk, &rows);
    let (Some(thing_id), Some(given)) = (thing, given_opt) else {
        return through;
    };
    let place_walk = if given.at == *workspace {
        walk
    } else {
        match walk_of(cache, kinds, &given.at) {
            Some(w) => w,
            None => return no_role(),
        }
    };
    let home_walk = home_walk_of(thing_id.as_str(), &place_walk);
    let home = pure_role_at(&parties, &home_walk, &rows);
    let direct: Vec<RoleRowView> = std::iter::once(parties.own.as_str())
        .chain(parties.groups.iter().map(String::as_str))
        .filter_map(|p| rows.row(thing_id.as_str(), p))
        .collect();
    let side = thing_side_of(home, &direct);
    if given.at == *workspace {
        thing_role(&side, OpenedThrough::Home)
    } else {
        thing_role(&side, OpenedThrough::Below { through: &through })
    }
}

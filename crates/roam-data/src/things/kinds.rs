use super::cache::WorldCache;
use super::role_at::{access_of, is_thing_disabled, role_on, thing_answer};
use roam_core::access::{Audience, RoleValue, Rung, merged_roles, reaches};
use roam_core::id::{ThingId, WorkspaceId};
use roam_core::world::{
    Caller, KindRegistry, OrderedView, OverridePermissions, OverrideState, RegisteredWorkspaceViews, ThingListRow,
    ThingViewFacts, ViewEntry, ViewWhere, WorkspaceViewFacts, order_thing, order_workspace, override_state_of,
};
use std::collections::BTreeSet;

/// Returns plugin roles offered for `audience` at `(workspace, thing)`.
pub(crate) fn offered_roles_at(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    workspace: &WorkspaceId,
    thing: Option<&ThingId>,
    audience: Audience,
) -> Vec<RoleValue> {
    if let Some(thing_id) = thing {
        let Some(rec) = cache.things.get(thing_id.as_str()) else {
            return Vec::new();
        };
        return filter_roles_for_audience(kinds, &rec.kind, audience);
    }

    let mut kind_names = BTreeSet::new();
    let here = access_of(cache, kinds, workspace);
    for given in here.things.values() {
        kind_names.insert(given.kind.clone());
    }
    if let Some(parent) = cache
        .workspaces
        .get(workspace.as_str())
        .and_then(|ws| ws.parent.clone())
    {
        let above = access_of(cache, kinds, &parent);
        for given in above.things.values() {
            kind_names.insert(given.kind.clone());
        }
    }
    let mut acc = Vec::new();
    for kind in kind_names {
        let next = filter_roles_for_audience(kinds, &kind, audience);
        acc = merged_roles(&acc, &next);
    }
    acc
}

fn filter_roles_for_audience(kinds: &KindRegistry, kind: &str, audience: Audience) -> Vec<RoleValue> {
    let table = kinds.table_of(kind);
    kinds
        .plugin_roles_of(kind)
        .iter()
        .filter(|role| table.role_ticks(audience, &role.name).is_some())
        .cloned()
        .collect()
}

/// Computes `OverrideState` for `kind` at `workspace` for `caller`, preserving nearest-last ordering.
pub(crate) fn compute_override_state(
    cache: &mut WorldCache,
    kinds: &KindRegistry,
    caller: &Caller,
    workspace: &WorkspaceId,
    kind: &str,
    makes: &[String],
    may: OverridePermissions,
) -> OverrideState {
    let mut chain = Vec::new();
    let mut cursor = Some(workspace.clone());
    while let Some(ws_id) = cursor {
        let Some(rec) = cache.workspaces.get(ws_id.as_str()) else {
            break;
        };
        chain.push(ws_id.clone());
        cursor = rec.parent.clone();
    }
    // Root-first -> nearest-last order matches `override-state.ts`.
    chain.reverse();

    let switches_here = cache
        .switches_by_workspace
        .get(workspace.as_str())
        .cloned()
        .unwrap_or_default();
    let shows_things = cache
        .workspaces
        .get(workspace.as_str())
        .is_some_and(|ws| ws.shows_things);
    let place_req = kinds.get(kind).and_then(|def| def.place_at_least);
    let audience = match caller {
        Caller::Agent { .. } => Audience::Agents,
        Caller::Person { .. } | Caller::Server => Audience::People,
    };

    let mut rows = Vec::new();
    for ws_id in chain {
        let things_in_ws = cache
            .things_by_workspace
            .get(ws_id.as_str())
            .cloned()
            .unwrap_or_default();
        for (thing_id, thing_kind) in things_in_ws {
            if thing_kind != kind {
                continue;
            }
            let Some(thing_rec) = cache.things.get(thing_id.as_str()).cloned() else {
                continue;
            };
            if is_thing_disabled(&thing_rec, kinds) {
                continue;
            }
            let from = if ws_id == *workspace { None } else { Some(ws_id.clone()) };
            let is_locked_seed = kinds.locked_seed(kind) == Some(&thing_id);
            let hidden = if from.is_none() || is_locked_seed {
                false
            } else {
                !switches_here.get(&thing_id).copied().unwrap_or(shows_things)
            };
            let let_in = thing_answer(cache, kinds, caller, workspace, &thing_id).is_some();
            let role_here = role_on(cache, kinds, caller, workspace, &thing_id);
            let places = match (place_req, Rung::from_role(role_here.role)) {
                (None, _) => true,
                (Some(req), Some(rung)) => {
                    let needed = match audience {
                        Audience::People => req.people,
                        Audience::Agents => req.agents,
                    };
                    reaches(rung, needed)
                }
                (Some(_), None) => false,
            };
            rows.push(ThingListRow {
                thing: thing_id,
                kind: thing_kind,
                from,
                let_in,
                hidden,
                fixed: thing_rec.fixed,
                places,
            });
        }
    }

    override_state_of(&rows, kind, makes, may)
}

pub(crate) fn compute_workspace_view_order(
    cache: &WorldCache,
    kinds: &KindRegistry,
    workspace: &WorkspaceId,
    asked: Option<&str>,
    wide: &RegisteredWorkspaceViews,
    where_open: ViewWhere,
) -> OrderedView {
    let Some(ws) = cache.workspaces.get(workspace.as_str()) else {
        return OrderedView::Settings;
    };
    let own: &[ViewEntry] = kinds.get(&ws.kind).map_or(&[][..], |def| def.views.as_slice());
    let facts = WorkspaceViewFacts {
        asked,
        opens_with: ws.opens_with.as_deref(),
        kind: &ws.kind,
        wide,
        own,
    };
    order_workspace(&facts, where_open)
}

pub(crate) fn compute_thing_view_order(
    cache: &WorldCache,
    kinds: &KindRegistry,
    thing: &ThingId,
    asked: Option<&str>,
    opens_with: Option<&str>,
) -> OrderedView {
    let Some(rec) = cache.things.get(thing.as_str()) else {
        return OrderedView::Settings;
    };
    let own: &[ViewEntry] = kinds.get(&rec.kind).map_or(&[][..], |def| def.views.as_slice());
    let facts = ThingViewFacts { asked, opens_with, own };
    order_thing(&facts)
}

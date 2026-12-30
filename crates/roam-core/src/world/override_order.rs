use crate::id::{ThingId, WorkspaceId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThingListRow {
    pub thing: ThingId,
    pub kind: String,
    /// `None` when the thing lives in the current place; `Some(workspace)` when inherited from above.
    pub from: Option<WorkspaceId>,
    pub let_in: bool,
    pub hidden: bool,
    pub fixed: bool,
    pub places: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverridePermissions {
    pub r#move: bool,
    pub hide: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideState {
    pub in_effect: Option<ThingListRow>,
    pub here: bool,
    pub overrides: Option<ThingId>,
    pub hidden_above: Vec<ThingListRow>,
    pub change_here: bool,
    pub mine: Option<ThingListRow>,
    pub use_above: bool,
    pub show: bool,
    pub after: Option<ThingListRow>,
}

fn applies(row: &ThingListRow) -> bool {
    row.let_in && !row.hidden
}

/// Computes the override-kind state at a place from `rows` ordered nearest-last (`override-state.ts`).
pub fn override_state_of(
    rows: &[ThingListRow],
    kind: &str,
    makes: &[String],
    may: OverridePermissions,
) -> OverrideState {
    let own: Vec<&ThingListRow> = rows.iter().filter(|row| row.kind == kind).collect();
    let in_effect = in_effect_of(rows, kind).cloned();
    let mine = own.iter().copied().find(|row| row.from.is_none()).cloned();
    let above: Vec<&ThingListRow> = own.iter().copied().filter(|row| row.from.is_some()).collect();
    let here = in_effect.as_ref().is_some_and(|row| row.from.is_none());
    let overrides = match &in_effect {
        Some(row) if row.from.is_some() => Some(row.thing.clone()),
        _ => None,
    };
    let hidden_above = above.iter().copied().filter(|row| row.hidden).cloned().collect();
    let change_here = mine.is_none() && makes.iter().any(|m| m == kind);
    let use_above = mine.as_ref().is_some_and(|row| !row.fixed && may.r#move && row.places);
    let show = may.hide && own.first().is_none_or(|row| row.places);
    let after = above.iter().rev().copied().find(|row| applies(row)).cloned();
    OverrideState {
        in_effect,
        here,
        overrides,
        hidden_above,
        change_here,
        mine,
        use_above,
        show,
        after,
    }
}

pub fn in_effect_of<'a>(rows: &'a [ThingListRow], kind: &str) -> Option<&'a ThingListRow> {
    rows.iter().rev().find(|row| row.kind == kind && applies(row))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OverriddenStart<T> {
    FromAbove { value: T },
    DefaultValues,
}

/// Resolves initial form values when overriding a thing from above (`overridden-start.ts`).
///
/// Keeps the first readable value even if access is subsequently lost; falls back to kind defaults
/// if unreadable from the start (denied, gone, or missing grant).
pub fn resolve_overridden_start<T: Clone>(kept: Option<T>, readable_now: Option<T>) -> OverriddenStart<T> {
    if let Some(value) = kept.or(readable_now) {
        OverriddenStart::FromAbove { value }
    } else {
        OverriddenStart::DefaultValues
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewWhere {
    Page,
    Tab,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewEntry {
    pub id: String,
    pub kinds: Option<Vec<String>>,
    pub nests: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RegisteredWorkspaceViews {
    pub by_kind: BTreeMap<String, Vec<ViewEntry>>,
    pub every: Vec<ViewEntry>,
}

#[derive(Clone, Debug)]
pub struct WorkspaceViewFacts<'a> {
    pub asked: Option<&'a str>,
    pub opens_with: Option<&'a str>,
    pub kind: &'a str,
    pub wide: &'a RegisteredWorkspaceViews,
    pub own: &'a [ViewEntry],
}

#[derive(Clone, Debug)]
pub struct ThingViewFacts<'a> {
    pub asked: Option<&'a str>,
    pub opens_with: Option<&'a str>,
    pub own: &'a [ViewEntry],
}

#[derive(Clone, Debug)]
pub struct PartyViewFacts<'a> {
    pub asked: Option<&'a str>,
    pub views: &'a [ViewEntry],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OrderedView {
    View { entry: ViewEntry },
    Settings,
    None,
}

fn nests(entry: &ViewEntry, where_open: ViewWhere) -> bool {
    where_open == ViewWhere::Page || entry.nests
}

pub fn workspace_choices(facts: &WorkspaceViewFacts<'_>, where_open: ViewWhere) -> Vec<ViewEntry> {
    let for_kind = facts.wide.by_kind.get(facts.kind).map_or(&[][..], Vec::as_slice);
    let mut seen = BTreeSet::new();
    let mut offered = Vec::new();
    for entry in facts.own.iter().chain(for_kind.iter()).chain(facts.wide.every.iter()) {
        if !nests(entry, where_open) || !seen.insert(entry.id.clone()) {
            continue;
        }
        offered.push(entry.clone());
    }
    offered
}

pub fn own_views(own_or_named: &[OwnViewSpec], wide: &BTreeMap<String, ViewEntry>, kind: &str) -> Vec<ViewEntry> {
    let mut out = Vec::new();
    for spec in own_or_named {
        match spec {
            OwnViewSpec::Own(entry) => out.push(entry.clone()),
            OwnViewSpec::Named(id) => {
                if let Some(named) = wide.get(id) {
                    let allowed = named.kinds.as_ref().is_none_or(|ks| ks.iter().any(|k| k == kind));
                    if allowed {
                        out.push(named.clone());
                    }
                }
            }
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnViewSpec {
    Own(ViewEntry),
    Named(String),
}

fn pick_offered_view(offered: Vec<ViewEntry>, asked: Option<&str>, opens_with: Option<&str>) -> OrderedView {
    let pick = |wanted: Option<&str>| wanted.and_then(|id| offered.iter().find(|entry| entry.id == id).cloned());
    match pick(asked)
        .or_else(|| pick(opens_with))
        .or_else(|| offered.into_iter().next())
    {
        Some(entry) => OrderedView::View { entry },
        None => OrderedView::Settings,
    }
}

pub fn order_workspace(facts: &WorkspaceViewFacts<'_>, where_open: ViewWhere) -> OrderedView {
    pick_offered_view(workspace_choices(facts, where_open), facts.asked, facts.opens_with)
}

pub fn thing_choices(facts: &ThingViewFacts<'_>) -> Vec<ViewEntry> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for entry in facts.own {
        if seen.insert(entry.id.clone()) {
            out.push(entry.clone());
        }
    }
    out
}

pub fn order_thing(facts: &ThingViewFacts<'_>) -> OrderedView {
    pick_offered_view(thing_choices(facts), facts.asked, facts.opens_with)
}

pub fn order_party(facts: &PartyViewFacts<'_>) -> OrderedView {
    let picked = facts
        .asked
        .and_then(|id| facts.views.iter().find(|entry| entry.id == id).cloned())
        .or_else(|| facts.views.first().cloned());
    match picked {
        Some(entry) => OrderedView::View { entry },
        None => OrderedView::None,
    }
}

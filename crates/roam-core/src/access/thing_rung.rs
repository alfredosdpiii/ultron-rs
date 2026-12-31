use crate::access::role_at::{RoleRowView, WalkStep, no_role};
use crate::access::rung_table::{RungTable, ticks_at};
use crate::access::rungs::{Audience, Rung, higher_role, lower_role};
use crate::ports::access::{Role, RoleAnswer};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub enum OpenedThrough<'a> {
    Home,
    Below { through: &'a RoleAnswer },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThingSide {
    pub home: RoleAnswer,
    pub thing_none: bool,
}

/// Walk for a thing's own side: the thing itself (never `Private`) followed by its place walk up to Pi.
pub fn home_walk_of(thing: &str, place_walk: &[WalkStep]) -> Vec<WalkStep> {
    let mut walk = Vec::with_capacity(place_walk.len() + 1);
    walk.push(WalkStep {
        at: thing.to_owned(),
        private: false,
    });
    walk.extend_from_slice(place_walk);
    walk
}

/// Computes the caller's side of a thing from its home walk answer and the caller's direct rows on the thing.
pub fn thing_side_of(home: RoleAnswer, thing_rows: &[RoleRowView]) -> ThingSide {
    if home.role != Role::None {
        return ThingSide {
            home,
            thing_none: false,
        };
    }
    let thing_none = thing_rows.iter().any(|row| row.role == Role::None);
    ThingSide { home, thing_none }
}

/// Computes the caller's role on a thing, matching Ultron Roam `d5c6ac06` `thing-rung.ts`.
pub fn thing_role(side: &ThingSide, opened: OpenedThrough<'_>) -> RoleAnswer {
    match opened {
        OpenedThrough::Home => side.home.clone(),
        OpenedThrough::Below { through } => {
            if side.thing_none || through.role == Role::None {
                return no_role();
            }
            let capped = lower_role(through.role, Role::Participant);
            let role = higher_role(side.home.role, capped);
            if role == side.home.role {
                return side.home.clone();
            }
            RoleAnswer {
                role,
                extras: side.home.extras.clone(),
                decided: through.decided.clone(),
            }
        }
    }
}

pub fn ticks_of_role(table: &RungTable, role: &RoleAnswer, audience: Audience) -> Vec<String> {
    let Some(rung) = Rung::from_role(role.role) else {
        return Vec::new();
    };
    ticks_at(table, rung, audience, &role.extras).into_iter().collect()
}

pub fn ticks_through(table: &RungTable, role: &RoleAnswer, through: &RoleAnswer, audience: Audience) -> Vec<String> {
    let base = ticks_of_role(table, role, audience);
    let (Some(_), Some(through_rung)) = (Rung::from_role(role.role), Rung::from_role(through.role)) else {
        return base;
    };
    let here = table.here_ticks(audience, through_rung);
    if here.is_empty() {
        return base;
    }
    let mut all: BTreeSet<String> = base.into_iter().collect();
    for tick in here {
        all.insert(tick.clone());
    }
    all.into_iter().collect()
}

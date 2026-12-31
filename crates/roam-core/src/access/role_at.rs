use crate::access::rungs::higher_role;
use crate::ports::access::{DecidingRow, Role, RoleAnswer};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalkStep {
    pub at: String,
    pub private: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleRowView {
    pub role: Role,
    pub extras: Vec<String>,
}

pub trait WalkRows {
    fn row(&self, at: &str, party_key: &str) -> Option<RoleRowView>;
    fn elevated(&self, at: &str, party_key: &str) -> bool;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallerParties {
    pub own: String,
    pub groups: Vec<String>,
}

pub fn no_role() -> RoleAnswer {
    RoleAnswer {
        role: Role::None,
        extras: Vec::new(),
        decided: None,
    }
}

/// Two-pass role walk matching Ultron Roam `d5c6ac06` `role-at.ts`.
///
/// Pass 1 walks all the way to Pi passing `None` and `Private`; an elevation counts as Admin
/// in Pass 1 only and grants zero plugin extras. Pass 2 stops at the first `Private` step.
pub fn role_at(parties: &CallerParties, walk: &[WalkStep], rows: &dyn WalkRows) -> RoleAnswer {
    if let Some(admin) = admin_on_walk(parties, walk, rows) {
        return admin;
    }
    let reach = reach_of_walk(walk);
    let own = nearest_row(&parties.own, walk, reach, rows);
    if let Some(ref found) = own
        && found.row.role == Role::None
    {
        return no_role();
    }
    let before = own.as_ref().map_or(reach, |found| found.index);
    let group = nearest_groups(&parties.groups, walk, before, rows);
    match (own, group) {
        (None, None) => no_role(),
        (Some(found), None) => answer_of(found.row, found.at, &parties.own),
        (None, Some(group_ans)) => group_ans,
        (Some(found), Some(group_ans)) => {
            let extras = union_extras(&found.row.extras, &group_ans.extras);
            if higher_role(found.row.role, group_ans.role) == found.row.role {
                let mut ans = answer_of(found.row, found.at, &parties.own);
                ans.extras = extras;
                ans
            } else {
                RoleAnswer {
                    role: group_ans.role,
                    extras,
                    decided: group_ans.decided,
                }
            }
        }
    }
}

struct FoundRow {
    row: RoleRowView,
    index: usize,
    at: String,
}

fn admin_on_walk(parties: &CallerParties, walk: &[WalkStep], rows: &dyn WalkRows) -> Option<RoleAnswer> {
    for step in walk {
        for key in std::iter::once(parties.own.as_str()).chain(parties.groups.iter().map(String::as_str)) {
            let is_admin_row = rows.row(&step.at, key).is_some_and(|r| r.role == Role::Admin);
            if is_admin_row || rows.elevated(&step.at, key) {
                return Some(RoleAnswer {
                    role: Role::Admin,
                    extras: Vec::new(),
                    decided: Some(DecidingRow {
                        at: step.at.clone(),
                        party_key: key.to_owned(),
                    }),
                });
            }
        }
    }
    None
}

fn reach_of_walk(walk: &[WalkStep]) -> usize {
    match walk.iter().position(|step| step.private) {
        Some(idx) => idx + 1,
        None => walk.len(),
    }
}

fn nearest_row(key: &str, walk: &[WalkStep], reach: usize, rows: &dyn WalkRows) -> Option<FoundRow> {
    for (index, step) in walk.iter().take(reach).enumerate() {
        if let Some(row) = rows.row(&step.at, key) {
            return Some(FoundRow {
                row,
                index,
                at: step.at.clone(),
            });
        }
    }
    None
}

fn nearest_groups(groups: &[String], walk: &[WalkStep], before: usize, rows: &dyn WalkRows) -> Option<RoleAnswer> {
    let mut best: Option<(FoundRow, String)> = None;
    let mut extras: Vec<String> = Vec::new();
    for key in groups {
        let Some(found) = nearest_row(key, walk, before, rows) else {
            continue;
        };
        if found.row.role == Role::None {
            continue;
        }
        match &best {
            None => {
                extras = found.row.extras.clone();
                best = Some((found, key.clone()));
            }
            Some((current, _)) if found.index < current.index => {
                extras = found.row.extras.clone();
                best = Some((found, key.clone()));
            }
            Some((current, _)) if found.index == current.index => {
                extras = union_extras(&extras, &found.row.extras);
                if higher_role(found.row.role, current.row.role) != current.row.role {
                    best = Some((found, key.clone()));
                }
            }
            Some(_) => {}
        }
    }
    best.map(|(found, key)| RoleAnswer {
        role: found.row.role,
        extras,
        decided: Some(DecidingRow {
            at: found.at,
            party_key: key,
        }),
    })
}

fn answer_of(row: RoleRowView, at: String, party_key: &str) -> RoleAnswer {
    RoleAnswer {
        role: row.role,
        extras: row.extras,
        decided: Some(DecidingRow {
            at,
            party_key: party_key.to_owned(),
        }),
    }
}

fn union_extras(a: &[String], b: &[String]) -> Vec<String> {
    if b.is_empty() {
        return a.to_vec();
    }
    if a.is_empty() {
        return b.to_vec();
    }
    let mut out = Vec::with_capacity(a.len() + b.len());
    for item in a.iter().chain(b.iter()) {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}

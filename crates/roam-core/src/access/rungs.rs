use crate::ports::access::{PluginRole, Role};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// The four presence rungs, ordered lowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rung {
    Viewer,
    Participant,
    Editor,
    Admin,
}

pub const RUNGS: [Rung; 4] = [Rung::Viewer, Rung::Participant, Rung::Editor, Rung::Admin];

impl Rung {
    pub const fn as_role(self) -> Role {
        match self {
            Self::Viewer => Role::Viewer,
            Self::Participant => Role::Participant,
            Self::Editor => Role::Editor,
            Self::Admin => Role::Admin,
        }
    }

    pub const fn from_role(role: Role) -> Option<Self> {
        match role {
            Role::None => None,
            Role::Viewer => Some(Self::Viewer),
            Role::Participant => Some(Self::Participant),
            Role::Editor => Some(Self::Editor),
            Role::Admin => Some(Self::Admin),
        }
    }

    pub const fn as_str(self) -> &'static str {
        self.as_role().as_str()
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::Viewer => 0,
            Self::Participant => 1,
            Self::Editor => 2,
            Self::Admin => 3,
        }
    }
}

impl fmt::Display for Rung {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    People,
    Agents,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TickFor {
    People,
    Agents,
    Both,
}

pub const fn covers(tick_for: TickFor, audience: Audience) -> bool {
    match (tick_for, audience) {
        (TickFor::Both, _) => true,
        (TickFor::People, Audience::People) => true,
        (TickFor::Agents, Audience::Agents) => true,
        (TickFor::People, Audience::Agents) | (TickFor::Agents, Audience::People) => false,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RungOrPluginRole {
    Rung { rung: Rung },
    Plugin { role: PluginRole },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PartyAtLeast {
    Rung(Rung),
    AnyOf(Vec<RungOrPluginRole>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AtLeast {
    Shared(PartyAtLeast),
    PerParty { people: PartyAtLeast, agents: PartyAtLeast },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleValue {
    pub name: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyReach {
    pub rung: Rung,
    pub roles: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reach {
    pub people: PartyReach,
    pub agents: PartyReach,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyRungs {
    pub people: Rung,
    pub agents: Rung,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RungAtLeast {
    Shared(Rung),
    PerParty(PartyRungs),
}

pub const ADMIN_REACH: Reach = Reach {
    people: PartyReach {
        rung: Rung::Admin,
        roles: Vec::new(),
    },
    agents: PartyReach {
        rung: Rung::Admin,
        roles: Vec::new(),
    },
};

pub const fn reaches(rung: Rung, of: Rung) -> bool {
    rung.rank() >= of.rank()
}

pub const fn higher_role(a: Role, b: Role) -> Role {
    if role_rank(a) >= role_rank(b) { a } else { b }
}

pub const fn lower_role(a: Role, b: Role) -> Role {
    if role_rank(a) <= role_rank(b) { a } else { b }
}

const fn role_rank(role: Role) -> i8 {
    match role {
        Role::None => -1,
        Role::Viewer => 0,
        Role::Participant => 1,
        Role::Editor => 2,
        Role::Admin => 3,
    }
}

pub fn reach_of(at_least: Option<&AtLeast>) -> Reach {
    let Some(at_least) = at_least else {
        return ADMIN_REACH;
    };
    match at_least {
        AtLeast::PerParty { people, agents } => Reach {
            people: party_reach_of(people),
            agents: party_reach_of(agents),
        },
        AtLeast::Shared(shared) => {
            let both = party_reach_of(shared);
            Reach {
                people: both.clone(),
                agents: both,
            }
        }
    }
}

fn party_reach_of(at_least: &PartyAtLeast) -> PartyReach {
    match at_least {
        PartyAtLeast::Rung(rung) => PartyReach {
            rung: *rung,
            roles: Vec::new(),
        },
        PartyAtLeast::AnyOf(entries) => {
            let mut rung = Rung::Admin;
            let mut roles = Vec::new();
            for entry in entries {
                match entry {
                    RungOrPluginRole::Rung { rung: candidate } => {
                        if candidate.rank() < rung.rank() {
                            rung = *candidate;
                        }
                    }
                    RungOrPluginRole::Plugin { role } => {
                        roles.push(format!("{}.{}", role.plugin, role.name));
                    }
                }
            }
            PartyReach { rung, roles }
        }
    }
}

fn collect_party_roles(form: &PartyAtLeast, order: &mut Vec<String>, by_name: &mut BTreeMap<String, RoleValue>) {
    let PartyAtLeast::AnyOf(entries) = form else {
        return;
    };
    for entry in entries {
        let RungOrPluginRole::Plugin { role } = entry else {
            continue;
        };
        let full = format!("{}.{}", role.plugin, role.name);
        if !by_name.contains_key(&full) {
            order.push(full.clone());
        }
        by_name.insert(
            full.clone(),
            RoleValue {
                name: full,
                label: role.label.clone(),
            },
        );
    }
}

pub fn roles_of<'a>(at_leasts: impl IntoIterator<Item = Option<&'a AtLeast>>) -> Vec<RoleValue> {
    let mut by_name: BTreeMap<String, RoleValue> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for at_least in at_leasts.into_iter().flatten() {
        match at_least {
            AtLeast::PerParty { people, agents } => {
                collect_party_roles(people, &mut order, &mut by_name);
                collect_party_roles(agents, &mut order, &mut by_name);
            }
            AtLeast::Shared(shared) => collect_party_roles(shared, &mut order, &mut by_name),
        }
    }
    order.into_iter().filter_map(|name| by_name.remove(&name)).collect()
}

pub fn merged_roles(earlier: &[RoleValue], later: &[RoleValue]) -> Vec<RoleValue> {
    if later.is_empty() {
        return earlier.to_vec();
    }
    let mut order: Vec<String> = Vec::new();
    let mut map: BTreeMap<String, RoleValue> = BTreeMap::new();
    for role in earlier.iter().chain(later.iter()) {
        if !map.contains_key(&role.name) {
            order.push(role.name.clone());
        }
        map.insert(role.name.clone(), role.clone());
    }
    order.into_iter().filter_map(|name| map.remove(&name)).collect()
}

pub const fn party_rungs_of(at_least: RungAtLeast) -> PartyRungs {
    match at_least {
        RungAtLeast::Shared(rung) => PartyRungs {
            people: rung,
            agents: rung,
        },
        RungAtLeast::PerParty(pair) => pair,
    }
}

pub fn same_reach(a: &Reach, b: &Reach) -> bool {
    same_party_reach(&a.people, &b.people) && same_party_reach(&a.agents, &b.agents)
}

pub fn same_party_reach(a: &PartyReach, b: &PartyReach) -> bool {
    a.rung == b.rung && a.roles.len() == b.roles.len() && a.roles.iter().all(|role| b.roles.contains(role))
}

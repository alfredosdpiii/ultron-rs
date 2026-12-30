use crate::access::rungs::{Audience, PartyReach, Reach, Rung, TickFor, covers, reaches};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableTick {
    pub name: String,
    pub tick_for: TickFor,
    pub at_least: Reach,
    pub here: bool,
    pub gives: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RungTable {
    people_rungs: [BTreeSet<String>; 4],
    agent_rungs: [BTreeSet<String>; 4],
    people_roles: BTreeMap<String, BTreeSet<String>>,
    agent_roles: BTreeMap<String, BTreeSet<String>>,
    people_here: [BTreeSet<String>; 4],
    agent_here: [BTreeSet<String>; 4],
}

impl RungTable {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn rung_ticks(&self, audience: Audience, rung: Rung) -> &BTreeSet<String> {
        let idx = usize::from(rung.rank());
        match audience {
            Audience::People => &self.people_rungs[idx],
            Audience::Agents => &self.agent_rungs[idx],
        }
    }

    pub fn here_ticks(&self, audience: Audience, rung: Rung) -> &BTreeSet<String> {
        let idx = usize::from(rung.rank());
        match audience {
            Audience::People => &self.people_here[idx],
            Audience::Agents => &self.agent_here[idx],
        }
    }

    pub fn role_ticks(&self, audience: Audience, plugin_role: &str) -> Option<&BTreeSet<String>> {
        match audience {
            Audience::People => self.people_roles.get(plugin_role),
            Audience::Agents => self.agent_roles.get(plugin_role),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RungTableError {
    UnclosedRung {
        what: String,
        tick: String,
        audience: Audience,
        gives: String,
    },
    HereNamesPluginRole {
        what: String,
        tick: String,
        role: String,
    },
    HereGivesMember {
        what: String,
        tick: String,
        member: String,
    },
    HereReachedThroughPluginRole {
        what: String,
        tick: String,
        here_tick: String,
        role: String,
    },
    AudienceMismatch {
        what: String,
        tick: String,
        gives: String,
    },
}

impl fmt::Display for RungTableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnclosedRung {
                what,
                tick,
                audience,
                gives,
            } => write!(
                f,
                "{what}.ticks.{tick}: gives higher-rung tick {gives} for {audience:?}"
            ),
            Self::HereNamesPluginRole { what, tick, role } => {
                write!(f, "{what}.ticks.{tick}: here tick cannot name plugin role {role}")
            }
            Self::HereGivesMember { what, tick, member } => {
                write!(f, "{what}.ticks.{tick}: here tick cannot give member {member}")
            }
            Self::HereReachedThroughPluginRole {
                what,
                tick,
                here_tick,
                role,
            } => write!(
                f,
                "{what}.ticks.{tick}: plugin role {role} cannot reach here tick {here_tick}"
            ),
            Self::AudienceMismatch { what, tick, gives } => {
                write!(f, "{what}.ticks.{tick}: cannot give {gives} with narrower audience")
            }
        }
    }
}

impl std::error::Error for RungTableError {}

pub fn rung_table_of(ticks: &[TableTick], what: &str) -> Result<RungTable, RungTableError> {
    let by_name: BTreeMap<&str, &TableTick> = ticks.iter().map(|t| (t.name.as_str(), t)).collect();
    check_parties(ticks, &by_name, what)?;
    check_closed(ticks, &by_name, Audience::People, what)?;
    check_closed(ticks, &by_name, Audience::Agents, what)?;
    check_here(ticks, &by_name, what)?;

    let here_only: Vec<TableTick> = ticks.iter().filter(|t| t.here).cloned().collect();
    Ok(RungTable {
        people_rungs: rungs_for(ticks, &by_name, Audience::People),
        agent_rungs: rungs_for(ticks, &by_name, Audience::Agents),
        people_roles: roles_for(ticks, &by_name, Audience::People),
        agent_roles: roles_for(ticks, &by_name, Audience::Agents),
        people_here: rungs_for(&here_only, &by_name, Audience::People),
        agent_here: rungs_for(&here_only, &by_name, Audience::Agents),
    })
}

pub fn ticks_at(table: &RungTable, rung: Rung, audience: Audience, extras: &[String]) -> BTreeSet<String> {
    let mut all = table.rung_ticks(audience, rung).clone();
    for role in extras {
        if let Some(extra_ticks) = table.role_ticks(audience, role) {
            all.extend(extra_ticks.iter().cloned());
        }
    }
    all
}

fn party_reach_for(reach: &Reach, audience: Audience) -> &PartyReach {
    match audience {
        Audience::People => &reach.people,
        Audience::Agents => &reach.agents,
    }
}

fn check_parties(ticks: &[TableTick], by_name: &BTreeMap<&str, &TableTick>, what: &str) -> Result<(), RungTableError> {
    for tick in ticks {
        for given in &tick.gives {
            let Some(target) = by_name.get(given.as_str()) else {
                continue;
            };
            let ok = match tick.tick_for {
                TickFor::Both => target.tick_for == TickFor::Both,
                TickFor::People => covers(target.tick_for, Audience::People),
                TickFor::Agents => covers(target.tick_for, Audience::Agents),
            };
            if !ok {
                return Err(RungTableError::AudienceMismatch {
                    what: what.to_owned(),
                    tick: tick.name.clone(),
                    gives: given.clone(),
                });
            }
        }
    }
    Ok(())
}

fn check_closed(
    ticks: &[TableTick],
    by_name: &BTreeMap<&str, &TableTick>,
    audience: Audience,
    what: &str,
) -> Result<(), RungTableError> {
    for tick in ticks {
        if !covers(tick.tick_for, audience) {
            continue;
        }
        let own_rung = party_reach_for(&tick.at_least, audience).rung;
        for given in given_from(&tick.name, by_name) {
            let Some(target) = by_name.get(given.as_str()) else {
                continue;
            };
            let target_rung = party_reach_for(&target.at_least, audience).rung;
            if !reaches(own_rung, target_rung) {
                return Err(RungTableError::UnclosedRung {
                    what: what.to_owned(),
                    tick: tick.name.clone(),
                    audience,
                    gives: given,
                });
            }
        }
    }
    Ok(())
}

fn check_here_tick(
    tick: &TableTick,
    first_role: Option<&String>,
    by_name: &BTreeMap<&str, &TableTick>,
    what: &str,
) -> Result<(), RungTableError> {
    if let Some(role) = first_role {
        return Err(RungTableError::HereNamesPluginRole {
            what: what.to_owned(),
            tick: tick.name.clone(),
            role: role.clone(),
        });
    }
    for given in given_from(&tick.name, by_name) {
        if !by_name.contains_key(given.as_str()) {
            return Err(RungTableError::HereGivesMember {
                what: what.to_owned(),
                tick: tick.name.clone(),
                member: given,
            });
        }
    }
    Ok(())
}

fn check_here(ticks: &[TableTick], by_name: &BTreeMap<&str, &TableTick>, what: &str) -> Result<(), RungTableError> {
    for tick in ticks {
        let first_role = tick
            .at_least
            .people
            .roles
            .first()
            .or_else(|| tick.at_least.agents.roles.first());
        if tick.here {
            check_here_tick(tick, first_role, by_name, what)?;
            continue;
        }
        let Some(role) = first_role else {
            continue;
        };
        for given in given_from(&tick.name, by_name) {
            if by_name.get(given.as_str()).is_some_and(|t| t.here) {
                return Err(RungTableError::HereReachedThroughPluginRole {
                    what: what.to_owned(),
                    tick: tick.name.clone(),
                    here_tick: given,
                    role: role.clone(),
                });
            }
        }
    }
    Ok(())
}

fn given_from(start: &str, by_name: &BTreeMap<&str, &TableTick>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![start.to_owned()];
    let mut out = Vec::new();
    while let Some(name) = stack.pop() {
        let Some(tick) = by_name.get(name.as_str()) else {
            continue;
        };
        for given in &tick.gives {
            if seen.insert(given.clone()) {
                out.push(given.clone());
                if by_name.contains_key(given.as_str()) {
                    stack.push(given.clone());
                }
            }
        }
    }
    out
}

fn rungs_for(ticks: &[TableTick], by_name: &BTreeMap<&str, &TableTick>, audience: Audience) -> [BTreeSet<String>; 4] {
    let own: Vec<&TableTick> = ticks.iter().filter(|t| covers(t.tick_for, audience)).collect();
    let make = |rung: Rung| {
        let granted: Vec<&str> = own
            .iter()
            .filter(|t| reaches(rung, party_reach_for(&t.at_least, audience).rung))
            .map(|t| t.name.as_str())
            .collect();
        closure(&granted, by_name)
    };
    [
        make(Rung::Viewer),
        make(Rung::Participant),
        make(Rung::Editor),
        make(Rung::Admin),
    ]
}

fn roles_for(
    ticks: &[TableTick],
    by_name: &BTreeMap<&str, &TableTick>,
    audience: Audience,
) -> BTreeMap<String, BTreeSet<String>> {
    let own: Vec<&TableTick> = ticks.iter().filter(|t| covers(t.tick_for, audience)).collect();
    let mut all_roles = BTreeSet::new();
    for tick in &own {
        for role in &party_reach_for(&tick.at_least, audience).roles {
            all_roles.insert(role.clone());
        }
    }
    let mut out = BTreeMap::new();
    for role in all_roles {
        let granted: Vec<&str> = own
            .iter()
            .filter(|t| party_reach_for(&t.at_least, audience).roles.contains(&role))
            .map(|t| t.name.as_str())
            .collect();
        out.insert(role, closure(&granted, by_name));
    }
    out
}

fn closure(granted: &[&str], by_name: &BTreeMap<&str, &TableTick>) -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    let mut stack: Vec<String> = granted.iter().map(|s| (*s).to_owned()).collect();
    while let Some(name) = stack.pop() {
        if !all.insert(name.clone()) {
            continue;
        }
        if let Some(tick) = by_name.get(name.as_str()) {
            for given in &tick.gives {
                if by_name.contains_key(given.as_str()) {
                    stack.push(given.clone());
                }
            }
        }
    }
    all
}

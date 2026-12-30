use crate::access::{PartyRungs, RoleValue, Rung, RungTable, TableTick, rung_table_of};
use crate::id::ThingId;
use crate::world::error::WorldError;
use crate::world::override_order::ViewEntry;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KindLevel {
    Thing,
    Workspace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KindRestrict {
    None,
    Make,
    Runs,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindFacts {
    pub kind: String,
    pub level: KindLevel,
    pub implements: String,
    pub restrict: KindRestrict,
    pub seeded: bool,
    pub values: Option<Vec<String>>,
    pub withholds: Option<Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct KindDefinition {
    pub name: String,
    pub version: u64,
    pub level: KindLevel,
    pub origin: Option<String>,
    pub implements: Option<String>,
    pub overrides: bool,
    pub seeded: bool,
    pub restrict: KindRestrict,
    pub values: Option<Vec<String>>,
    pub withholds: Option<Vec<String>>,
    pub make_at_least: PartyRungs,
    pub place_at_least: Option<PartyRungs>,
    pub rung_table: RungTable,
    pub plugin_roles: Vec<RoleValue>,
    pub views: Vec<ViewEntry>,
}

impl KindDefinition {
    pub fn build(
        name: impl Into<String>,
        version: u64,
        level: KindLevel,
        ticks: &[TableTick],
    ) -> Result<Self, WorldError> {
        let name = name.into();
        let rung_table = rung_table_of(ticks, &name)?;
        Ok(Self {
            name,
            version,
            level,
            origin: None,
            implements: None,
            overrides: false,
            seeded: false,
            restrict: KindRestrict::None,
            values: None,
            withholds: None,
            make_at_least: PartyRungs {
                people: Rung::Editor,
                agents: Rung::Editor,
            },
            place_at_least: None,
            rung_table,
            plugin_roles: Vec::new(),
            views: Vec::new(),
        })
    }

    pub fn facts(&self) -> Result<KindFacts, WorldError> {
        if self.level == KindLevel::Workspace {
            return Ok(KindFacts {
                kind: self.name.clone(),
                level: KindLevel::Workspace,
                implements: String::new(),
                restrict: KindRestrict::None,
                seeded: false,
                values: None,
                withholds: None,
            });
        }
        if self.seeded && self.restrict != KindRestrict::None {
            return Err(WorldError::InvalidKind {
                reason: format!("{}: a seeded kind cannot be restricted", self.name),
            });
        }
        if self.values.is_some() && !self.seeded {
            return Err(WorldError::InvalidKind {
                reason: format!("{}: only a seeded kind takes values", self.name),
            });
        }
        if self.withholds.is_some() && self.values.is_none() {
            return Err(WorldError::InvalidKind {
                reason: format!("{}: a lock needs values", self.name),
            });
        }
        Ok(KindFacts {
            kind: self.name.clone(),
            level: KindLevel::Thing,
            implements: self.implements.clone().unwrap_or_default(),
            restrict: self.restrict,
            seeded: self.seeded,
            values: self.values.clone(),
            withholds: self.withholds.clone(),
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct KindRegistry {
    kinds: BTreeMap<String, KindDefinition>,
    facts: BTreeMap<String, KindFacts>,
    locked_seeds: BTreeMap<String, ThingId>,
    disabled_origins: BTreeSet<String>,
    empty_table: RungTable,
}

impl KindRegistry {
    pub fn new() -> Self {
        Self {
            kinds: BTreeMap::new(),
            facts: BTreeMap::new(),
            locked_seeds: BTreeMap::new(),
            disabled_origins: BTreeSet::new(),
            empty_table: RungTable::empty(),
        }
    }

    pub fn register(&mut self, def: KindDefinition) -> Result<KindFacts, WorldError> {
        let facts = def.facts()?;
        let name = def.name.clone();
        self.kinds.insert(name.clone(), def);
        self.facts.insert(name, facts.clone());
        Ok(facts)
    }

    pub fn unregister(&mut self, kind: &str) -> bool {
        self.facts.remove(kind);
        self.locked_seeds.remove(kind);
        self.kinds.remove(kind).is_some()
    }

    pub fn set_locked_seed(&mut self, kind: impl Into<String>, thing: Option<ThingId>) {
        let kind = kind.into();
        match thing {
            Some(id) => {
                self.locked_seeds.insert(kind, id);
            }
            None => {
                self.locked_seeds.remove(&kind);
            }
        }
    }

    pub fn set_origin_disabled(&mut self, origin: impl Into<String>, disabled: bool) {
        let origin = origin.into();
        if disabled {
            self.disabled_origins.insert(origin);
        } else {
            self.disabled_origins.remove(&origin);
        }
    }

    pub fn is_origin_disabled(&self, origin: &str) -> bool {
        self.disabled_origins.contains(origin)
    }

    pub fn is_kind_disabled(&self, kind: &str) -> bool {
        self.kinds
            .get(kind)
            .and_then(|def| def.origin.as_deref())
            .is_some_and(|origin| self.disabled_origins.contains(origin))
    }

    pub fn get(&self, kind: &str) -> Option<&KindDefinition> {
        self.kinds.get(kind)
    }

    pub fn facts_of(&self, kind: &str) -> Option<&KindFacts> {
        self.facts.get(kind)
    }

    pub fn facts_map(&self) -> &BTreeMap<String, KindFacts> {
        &self.facts
    }

    pub fn table_of(&self, kind: &str) -> &RungTable {
        self.kinds.get(kind).map_or(&self.empty_table, |def| &def.rung_table)
    }

    pub fn version_of(&self, kind: &str) -> u64 {
        self.kinds.get(kind).map_or(0, |def| def.version)
    }

    pub fn interface_of(&self, kind: &str) -> String {
        self.kinds
            .get(kind)
            .and_then(|def| def.implements.clone())
            .unwrap_or_default()
    }

    pub fn overrides(&self, kind: &str) -> bool {
        self.kinds.get(kind).is_some_and(|def| def.overrides)
    }

    pub fn locked_seed(&self, kind: &str) -> Option<&ThingId> {
        self.locked_seeds.get(kind)
    }

    pub fn plugin_roles_of(&self, kind: &str) -> &[RoleValue] {
        self.kinds.get(kind).map_or(&[], |def| def.plugin_roles.as_slice())
    }
}

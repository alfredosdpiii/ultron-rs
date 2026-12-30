use super::schema::{
    map_sql_err, row_to_elevation, row_to_group, row_to_person, row_to_role, row_to_thing, row_to_workspace,
};
use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::RoleAnswer;
use roam_core::world::{
    ElevationRecord, GroupRecord, NOT_ARCHIVED, PersonRecord, RoleRowRecord, ThingRecord, WorkspaceAccess,
    WorkspaceRecord, WorldError,
};
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct WorldMemos {
    pub(crate) access_by_ws: HashMap<String, Arc<WorkspaceAccess>>,
    pub(crate) role_by_caller_ws: HashMap<(String, String), RoleAnswer>,
}

impl WorldMemos {
    pub(crate) fn clear(&mut self) {
        self.access_by_ws.clear();
        self.role_by_caller_ws.clear();
    }
}

/// Live-only (`archived_at == 0`) indexed caches mirroring upstream `caches.ts`.
#[derive(Default)]
pub(crate) struct WorldCache {
    pub(crate) persons: HashMap<String, PersonRecord>,
    pub(crate) groups: HashMap<String, GroupRecord>,
    pub(crate) person_groups: HashMap<String, Vec<String>>,
    pub(crate) workspaces: HashMap<String, WorkspaceRecord>,
    pub(crate) things: HashMap<String, ThingRecord>,
    pub(crate) things_by_workspace: HashMap<String, Vec<(ThingId, String)>>,
    pub(crate) switches_by_workspace: HashMap<String, BTreeMap<ThingId, bool>>,
    pub(crate) roles_by_at: HashMap<String, HashMap<String, RoleRowRecord>>,
    pub(crate) roles_by_party: HashMap<String, HashMap<String, RoleRowRecord>>,
    pub(crate) elevations_by_at: HashMap<String, HashMap<String, ElevationRecord>>,
    pub(crate) elevations_by_party: HashMap<String, HashMap<String, ElevationRecord>>,
    pub(crate) memos: WorldMemos,
}

impl WorldCache {
    pub(crate) fn reload(&mut self, conn: &Connection) -> Result<(), WorldError> {
        *self = Self::default();
        self.load_persons(conn)?;
        self.load_groups(conn)?;
        self.load_workspaces(conn)?;
        self.load_things(conn)?;
        self.load_switches(conn)?;
        self.load_roles(conn)?;
        self.load_elevations(conn)?;
        Ok(())
    }

    pub(crate) fn invalidate_memos(&mut self) {
        self.memos.clear();
    }

    pub(crate) fn invalidate_role_memo(&mut self) {
        self.memos.role_by_caller_ws.clear();
    }

    pub(crate) fn upsert_thing(&mut self, rec: ThingRecord) {
        if let Some(prev) = self.things.insert(rec.thing.as_str().to_owned(), rec.clone())
            && prev.workspace != rec.workspace
            && let Some(list) = self.things_by_workspace.get_mut(prev.workspace.as_str())
        {
            list.retain(|(id, _)| id != &rec.thing);
        }
        let list = self
            .things_by_workspace
            .entry(rec.workspace.as_str().to_owned())
            .or_default();
        if let Some(existing) = list.iter_mut().find(|(id, _)| id == &rec.thing) {
            existing.1 = rec.kind;
        } else {
            list.push((rec.thing, rec.kind));
        }
        self.memos.access_by_ws.clear();
    }

    pub(crate) fn root_workspace(&self) -> Option<&WorkspaceId> {
        self.workspaces
            .values()
            .find(|ws| ws.parent.is_none())
            .map(|ws| &ws.workspace)
    }

    fn load_persons(&mut self, conn: &Connection) -> Result<(), WorldError> {
        let mut stmt = conn
            .prepare("SELECT person, name, owner FROM things_persons")
            .map_err(map_sql_err)?;
        let mut rows = stmt.query([]).map_err(map_sql_err)?;
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let rec = row_to_person(row)?;
            self.persons.insert(rec.person.as_str().to_owned(), rec);
        }
        Ok(())
    }

    fn load_groups(&mut self, conn: &Connection) -> Result<(), WorldError> {
        let mut stmt = conn
            .prepare("SELECT group_id, name, managed_by_kind, managed_by_id FROM things_groups")
            .map_err(map_sql_err)?;
        let mut rows = stmt.query([]).map_err(map_sql_err)?;
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let rec = row_to_group(row)?;
            self.groups.insert(rec.group.as_str().to_owned(), rec);
        }

        let mut mem_stmt = conn
            .prepare("SELECT group_id, person FROM things_group_members ORDER BY group_id ASC, person ASC")
            .map_err(map_sql_err)?;
        let mut mem_rows = mem_stmt.query([]).map_err(map_sql_err)?;
        while let Some(row) = mem_rows.next().map_err(map_sql_err)? {
            let gid: String = row.get(0).map_err(map_sql_err)?;
            let pid: String = row.get(1).map_err(map_sql_err)?;
            if let Ok(principal) = PrincipalId::try_from(pid.as_str())
                && let Some(group) = self.groups.get_mut(&gid)
            {
                group.members.insert(principal);
            }
            self.person_groups.entry(pid).or_default().push(format!("group:{gid}"));
        }
        Ok(())
    }

    fn load_workspaces(&mut self, conn: &Connection) -> Result<(), WorldError> {
        let mut stmt = conn
            .prepare(
                "SELECT workspace, parent, name, kind, is_session, private, shows_things, opens_with, archived_at, origin, disabled
                 FROM things_workspaces WHERE archived_at = ?1",
            )
            .map_err(map_sql_err)?;
        let mut rows = stmt.query([NOT_ARCHIVED]).map_err(map_sql_err)?;
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let rec = row_to_workspace(row)?;
            self.workspaces.insert(rec.workspace.as_str().to_owned(), rec);
        }
        Ok(())
    }

    fn load_things(&mut self, conn: &Connection) -> Result<(), WorldError> {
        let mut stmt = conn
            .prepare(
                "SELECT thing, workspace, kind, name, fixed, archived_at, origin, disabled, seeded
                 FROM things_things WHERE archived_at = ?1 ORDER BY thing ASC",
            )
            .map_err(map_sql_err)?;
        let mut rows = stmt.query([NOT_ARCHIVED]).map_err(map_sql_err)?;
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let rec = row_to_thing(row)?;
            self.things_by_workspace
                .entry(rec.workspace.as_str().to_owned())
                .or_default()
                .push((rec.thing.clone(), rec.kind.clone()));
            self.things.insert(rec.thing.as_str().to_owned(), rec);
        }
        Ok(())
    }

    fn load_switches(&mut self, conn: &Connection) -> Result<(), WorldError> {
        let mut stmt = conn
            .prepare("SELECT workspace, thing, shown FROM things_switches WHERE archived_at = ?1")
            .map_err(map_sql_err)?;
        let mut rows = stmt.query([NOT_ARCHIVED]).map_err(map_sql_err)?;
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let ws: String = row.get(0).map_err(map_sql_err)?;
            let raw_thing: String = row.get(1).map_err(map_sql_err)?;
            let shown = row.get::<_, i64>(2).map_err(map_sql_err)? != 0;
            let thing = ThingId::try_from(raw_thing).map_err(|err| WorldError::Storage(err.to_string()))?;
            self.switches_by_workspace.entry(ws).or_default().insert(thing, shown);
        }
        Ok(())
    }

    fn load_roles(&mut self, conn: &Connection) -> Result<(), WorldError> {
        let mut stmt = conn
            .prepare(
                "SELECT at, party_key, party_json, role, extras_json, source_json, archived_at
                 FROM things_roles WHERE archived_at = ?1",
            )
            .map_err(map_sql_err)?;
        let mut rows = stmt.query([NOT_ARCHIVED]).map_err(map_sql_err)?;
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let rec = row_to_role(row)?;
            self.roles_by_at
                .entry(rec.at.clone())
                .or_default()
                .insert(rec.party_key.clone(), rec.clone());
            self.roles_by_party
                .entry(rec.party_key.clone())
                .or_default()
                .insert(rec.at.clone(), rec);
        }
        Ok(())
    }

    fn load_elevations(&mut self, conn: &Connection) -> Result<(), WorldError> {
        let mut stmt = conn
            .prepare(
                "SELECT at, party_key, party_json, reason, granted_at_ms, until_ms, archived_at
                 FROM things_elevations WHERE archived_at = ?1",
            )
            .map_err(map_sql_err)?;
        let mut rows = stmt.query([NOT_ARCHIVED]).map_err(map_sql_err)?;
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            let rec = row_to_elevation(row)?;
            self.elevations_by_at
                .entry(rec.at.as_str().to_owned())
                .or_default()
                .insert(rec.party_key.clone(), rec.clone());
            self.elevations_by_party
                .entry(rec.party_key.clone())
                .or_default()
                .insert(rec.at.as_str().to_owned(), rec);
        }
        Ok(())
    }
}

use roam_core::id::{PluginId, PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::Role;
use roam_core::world::{
    ElevationEndKind, ElevationEndNotice, ElevationRecord, GroupId, GroupRecord, ManagedBy, Party, PersonRecord,
    RoleRowRecord, RoleSource, ThingRecord, WorkspaceRecord, WorldError,
};
use rusqlite::{Connection, Row};
use std::collections::BTreeSet;

pub(crate) const THINGS_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS things_persons (
    person TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    owner INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS things_groups (
    group_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    managed_by_kind TEXT NOT NULL,
    managed_by_id TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS things_group_members (
    group_id TEXT NOT NULL,
    person TEXT NOT NULL,
    PRIMARY KEY (group_id, person)
);

CREATE INDEX IF NOT EXISTS idx_things_group_members_person
    ON things_group_members (person, group_id);

CREATE TABLE IF NOT EXISTS things_workspaces (
    workspace TEXT PRIMARY KEY,
    parent TEXT,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    is_session INTEGER NOT NULL DEFAULT 0,
    private INTEGER NOT NULL DEFAULT 0,
    shows_things INTEGER NOT NULL DEFAULT 1,
    opens_with TEXT,
    archived_at INTEGER NOT NULL DEFAULT 0,
    origin TEXT,
    disabled INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_things_workspaces_parent
    ON things_workspaces (parent, archived_at);

CREATE TABLE IF NOT EXISTS things_things (
    thing TEXT PRIMARY KEY,
    workspace TEXT NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    fixed INTEGER NOT NULL DEFAULT 0,
    archived_at INTEGER NOT NULL DEFAULT 0,
    origin TEXT,
    disabled INTEGER NOT NULL DEFAULT 0,
    seeded INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_things_things_workspace
    ON things_things (workspace, archived_at);

CREATE TABLE IF NOT EXISTS things_switches (
    workspace TEXT NOT NULL,
    thing TEXT NOT NULL,
    shown INTEGER NOT NULL,
    archived_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (workspace, thing)
);

CREATE TABLE IF NOT EXISTS things_roles (
    at TEXT NOT NULL,
    party_key TEXT NOT NULL,
    party_json TEXT NOT NULL,
    role TEXT NOT NULL,
    extras_json TEXT NOT NULL,
    source_json TEXT NOT NULL,
    archived_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (at, party_key)
);

CREATE INDEX IF NOT EXISTS idx_things_roles_party
    ON things_roles (party_key, archived_at);

CREATE INDEX IF NOT EXISTS idx_things_roles_at
    ON things_roles (at, archived_at);

CREATE TABLE IF NOT EXISTS things_elevations (
    at TEXT NOT NULL,
    party_key TEXT NOT NULL,
    party_json TEXT NOT NULL,
    reason TEXT NOT NULL,
    granted_at_ms INTEGER NOT NULL,
    until_ms INTEGER NOT NULL,
    archived_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (at, party_key)
);

CREATE INDEX IF NOT EXISTS idx_things_elevations_until
    ON things_elevations (until_ms);

CREATE INDEX IF NOT EXISTS idx_things_elevations_party
    ON things_elevations (party_key, archived_at);

CREATE TABLE IF NOT EXISTS things_elevation_ends (
    id TEXT PRIMARY KEY,
    session TEXT NOT NULL,
    at TEXT NOT NULL,
    place_name TEXT NOT NULL,
    end_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS things_archive_clock (
    clock TEXT PRIMARY KEY,
    archived_at INTEGER NOT NULL
);
";

pub(crate) fn init_schema(conn: &Connection) -> Result<(), WorldError> {
    conn.execute_batch(THINGS_SCHEMA_SQL)
        .map_err(|err| WorldError::Storage(err.to_string()))
}

pub(crate) fn map_sql_err(err: rusqlite::Error) -> WorldError {
    WorldError::Storage(err.to_string())
}

pub(crate) fn map_json_err(err: serde_json::Error) -> WorldError {
    WorldError::Storage(err.to_string())
}

pub(crate) fn parse_role(raw: &str) -> Result<Role, WorldError> {
    match raw {
        "none" => Ok(Role::None),
        "viewer" => Ok(Role::Viewer),
        "participant" => Ok(Role::Participant),
        "editor" => Ok(Role::Editor),
        "admin" => Ok(Role::Admin),
        other => Err(WorldError::Storage(format!("invalid role value in sqlite: {other}"))),
    }
}

pub(crate) fn encode_managed_by(managed_by: &ManagedBy) -> (&'static str, String) {
    match managed_by {
        ManagedBy::People => ("people", String::new()),
        ManagedBy::Workspace { workspace } => ("workspace", workspace.as_str().to_owned()),
        ManagedBy::Plugin { plugin } => ("plugin", plugin.as_str().to_owned()),
    }
}

pub(crate) fn decode_managed_by(kind: &str, id: &str) -> Result<ManagedBy, WorldError> {
    match kind {
        "people" => Ok(ManagedBy::People),
        "workspace" => WorkspaceId::try_from(id)
            .map(|workspace| ManagedBy::Workspace { workspace })
            .map_err(|err| WorldError::Storage(err.to_string())),
        "plugin" => PluginId::try_from(id)
            .map(|plugin| ManagedBy::Plugin { plugin })
            .map_err(|err| WorldError::Storage(err.to_string())),
        other => Err(WorldError::Storage(format!("invalid managed_by kind: {other}"))),
    }
}

pub(crate) fn row_to_person(row: &Row<'_>) -> Result<PersonRecord, WorldError> {
    let raw_id: String = row.get(0).map_err(map_sql_err)?;
    let person = PrincipalId::try_from(raw_id).map_err(|err| WorldError::Storage(err.to_string()))?;
    Ok(PersonRecord {
        person,
        name: row.get(1).map_err(map_sql_err)?,
        owner: row.get::<_, i64>(2).map_err(map_sql_err)? != 0,
    })
}

pub(crate) fn row_to_group(row: &Row<'_>) -> Result<GroupRecord, WorldError> {
    let raw_id: String = row.get(0).map_err(map_sql_err)?;
    let group = GroupId::try_from(raw_id).map_err(|err| WorldError::Storage(err.to_string()))?;
    let name: String = row.get(1).map_err(map_sql_err)?;
    let mb_kind: String = row.get(2).map_err(map_sql_err)?;
    let mb_id: String = row.get(3).map_err(map_sql_err)?;
    Ok(GroupRecord {
        group,
        name,
        managed_by: decode_managed_by(&mb_kind, &mb_id)?,
        members: BTreeSet::new(),
    })
}

pub(crate) fn row_to_workspace(row: &Row<'_>) -> Result<WorkspaceRecord, WorldError> {
    let raw_ws: String = row.get(0).map_err(map_sql_err)?;
    let workspace = WorkspaceId::try_from(raw_ws).map_err(|err| WorldError::Storage(err.to_string()))?;
    let raw_parent: Option<String> = row.get(1).map_err(map_sql_err)?;
    let parent = match raw_parent {
        Some(p) => Some(WorkspaceId::try_from(p).map_err(|err| WorldError::Storage(err.to_string()))?),
        None => None,
    };
    Ok(WorkspaceRecord {
        workspace,
        parent,
        name: row.get(2).map_err(map_sql_err)?,
        kind: row.get(3).map_err(map_sql_err)?,
        is_session: row.get::<_, i64>(4).map_err(map_sql_err)? != 0,
        private: row.get::<_, i64>(5).map_err(map_sql_err)? != 0,
        shows_things: row.get::<_, i64>(6).map_err(map_sql_err)? != 0,
        opens_with: row.get(7).map_err(map_sql_err)?,
        archived_at: row.get(8).map_err(map_sql_err)?,
        origin: row.get(9).map_err(map_sql_err)?,
        disabled: row.get::<_, i64>(10).map_err(map_sql_err)? != 0,
    })
}

pub(crate) fn row_to_thing(row: &Row<'_>) -> Result<ThingRecord, WorldError> {
    let raw_thing: String = row.get(0).map_err(map_sql_err)?;
    let thing = ThingId::try_from(raw_thing).map_err(|err| WorldError::Storage(err.to_string()))?;
    let raw_ws: String = row.get(1).map_err(map_sql_err)?;
    let workspace = WorkspaceId::try_from(raw_ws).map_err(|err| WorldError::Storage(err.to_string()))?;
    Ok(ThingRecord {
        thing,
        workspace,
        kind: row.get(2).map_err(map_sql_err)?,
        name: row.get(3).map_err(map_sql_err)?,
        fixed: row.get::<_, i64>(4).map_err(map_sql_err)? != 0,
        archived_at: row.get(5).map_err(map_sql_err)?,
        origin: row.get(6).map_err(map_sql_err)?,
        disabled: row.get::<_, i64>(7).map_err(map_sql_err)? != 0,
        seeded: row.get::<_, i64>(8).map_err(map_sql_err)? != 0,
    })
}

pub(crate) fn row_to_role(row: &Row<'_>) -> Result<RoleRowRecord, WorldError> {
    let at: String = row.get(0).map_err(map_sql_err)?;
    let party_key: String = row.get(1).map_err(map_sql_err)?;
    let party_json: String = row.get(2).map_err(map_sql_err)?;
    let role_str: String = row.get(3).map_err(map_sql_err)?;
    let extras_json: String = row.get(4).map_err(map_sql_err)?;
    let source_json: String = row.get(5).map_err(map_sql_err)?;
    let archived_at: i64 = row.get(6).map_err(map_sql_err)?;
    let party: Party = serde_json::from_str(&party_json).map_err(map_json_err)?;
    let extras: Vec<String> = serde_json::from_str(&extras_json).map_err(map_json_err)?;
    let source: RoleSource = serde_json::from_str(&source_json).map_err(map_json_err)?;
    Ok(RoleRowRecord {
        at,
        party,
        party_key,
        role: parse_role(&role_str)?,
        extras,
        source,
        archived_at,
    })
}

pub(crate) fn row_to_elevation(row: &Row<'_>) -> Result<ElevationRecord, WorldError> {
    let raw_at: String = row.get(0).map_err(map_sql_err)?;
    let at = WorkspaceId::try_from(raw_at).map_err(|err| WorldError::Storage(err.to_string()))?;
    let party_key: String = row.get(1).map_err(map_sql_err)?;
    let party_json: String = row.get(2).map_err(map_sql_err)?;
    let reason: String = row.get(3).map_err(map_sql_err)?;
    let granted_at_ms: i64 = row.get(4).map_err(map_sql_err)?;
    let until_ms: i64 = row.get(5).map_err(map_sql_err)?;
    let archived_at: i64 = row.get(6).map_err(map_sql_err)?;
    let party: Party = serde_json::from_str(&party_json).map_err(map_json_err)?;
    Ok(ElevationRecord {
        at,
        party,
        party_key,
        reason,
        granted_at_ms,
        until_ms,
        archived_at,
    })
}

pub(crate) fn row_to_elevation_end(row: &Row<'_>) -> Result<ElevationEndNotice, WorldError> {
    let id: String = row.get(0).map_err(map_sql_err)?;
    let raw_session: String = row.get(1).map_err(map_sql_err)?;
    let raw_at: String = row.get(2).map_err(map_sql_err)?;
    let place_name: String = row.get(3).map_err(map_sql_err)?;
    let end_json: String = row.get(4).map_err(map_sql_err)?;
    let session = WorkspaceId::try_from(raw_session).map_err(|err| WorldError::Storage(err.to_string()))?;
    let at = WorkspaceId::try_from(raw_at).map_err(|err| WorldError::Storage(err.to_string()))?;
    let end: ElevationEndKind = serde_json::from_str(&end_json).map_err(map_json_err)?;
    Ok(ElevationEndNotice {
        id,
        session,
        at,
        place_name,
        end,
    })
}

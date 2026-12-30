use super::kinds::{compute_override_state, compute_thing_view_order, compute_workspace_view_order, offered_roles_at};
use super::role_at::{PreviewMode, effective_things, evaluate_ticks, preview_role, role_at, role_on, thing_answer};
use super::schema::{map_sql_err, row_to_elevation_end};
use super::world::ThingsWorld;
use super::world::WorldInner;
use roam_core::access::{Audience, RoleValue};
use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::{AccessDecision, AccessHandle, Elevation, RoleAnswer, StoredElevation};
use roam_core::wire::{ChordError, ChordErrorCode, ChordErrorReason};
use roam_core::world::{Caller, NOT_ARCHIVED, Party};
use roam_core::world::{
    EffectiveThingEntry, ElevationEndNotice, ElevationRecord, OrderedView, OverridePermissions, OverrideState,
    RegisteredWorkspaceViews, ThingAnswer, ThingRecord, ViewWhere, WorkspaceRecord, WorldError, party_key,
};

fn invalid_chord_error(message: String) -> ChordError {
    ChordError {
        code: ChordErrorCode::Invalid,
        reason: Some(ChordErrorReason::Args),
        message,
        details: None,
    }
}

fn caller_from_principal(principal: &PrincipalId) -> Result<Caller, ChordError> {
    if let Some(session_raw) = principal.as_str().strip_prefix("worker:") {
        let session = WorkspaceId::try_from(session_raw).map_err(|err| invalid_chord_error(err.to_string()))?;
        return Ok(Caller::Agent { session });
    }
    Ok(Caller::Person {
        person: principal.clone(),
    })
}

impl AccessHandle for ThingsWorld {
    fn role_at(
        &self,
        principal: &PrincipalId,
        workspace: &WorkspaceId,
        target: &ThingId,
    ) -> Result<RoleAnswer, ChordError> {
        let caller = caller_from_principal(principal)?;
        Ok(self.role_on(&caller, workspace, target))
    }

    fn evaluate_ticks(
        &self,
        principal: &PrincipalId,
        workspace: &WorkspaceId,
        target: &ThingId,
        required_ticks: &[String],
    ) -> Result<AccessDecision, ChordError> {
        let caller = caller_from_principal(principal)?;
        Ok(self.evaluate_ticks_for_caller(&caller, workspace, target, required_ticks))
    }

    fn active_elevations(
        &self,
        principal: &PrincipalId,
        workspace: &WorkspaceId,
    ) -> Result<Vec<StoredElevation>, ChordError> {
        let caller = caller_from_principal(principal)?;
        let party = match caller {
            Caller::Agent { session } => Party::Agent { session },
            Caller::Person { person } => Party::Person { person },
            Caller::Server => return Ok(Vec::new()),
        };
        let records = self.active_elevations_for_party(&party);
        let mut out = Vec::new();
        for rec in records {
            if rec.at != *workspace {
                continue;
            }
            let at_thing = ThingId::try_from(rec.at.as_str()).map_err(|err| invalid_chord_error(err.to_string()))?;
            out.push(StoredElevation {
                elevation: Elevation {
                    principal: principal.clone(),
                    workspace: rec.at.clone(),
                    at: at_thing,
                    reason: rec.reason,
                    expires_at_ms: rec.until_ms,
                },
                granted_at_ms: rec.granted_at_ms,
                archived_at_ms: (rec.archived_at != NOT_ARCHIVED).then_some(rec.archived_at),
            });
        }
        Ok(out)
    }
}

impl ThingsWorld {
    pub fn workspace(&self, workspace: &WorkspaceId) -> Option<WorkspaceRecord> {
        self.lock().cache.workspaces.get(workspace.as_str()).cloned()
    }

    pub fn thing(&self, thing: &ThingId) -> Option<ThingRecord> {
        self.lock().cache.things.get(thing.as_str()).cloned()
    }

    pub fn is_private(&self, workspace: &WorkspaceId) -> Option<bool> {
        self.lock()
            .cache
            .workspaces
            .get(workspace.as_str())
            .map(|ws| ws.private)
    }

    pub fn role_at(&self, caller: &Caller, workspace: &WorkspaceId) -> RoleAnswer {
        let mut guard = self.lock();
        let WorldInner { cache, kinds, .. } = &mut *guard;
        role_at(cache, kinds, caller, workspace)
    }

    pub fn role_on(&self, caller: &Caller, workspace: &WorkspaceId, thing: &ThingId) -> RoleAnswer {
        let mut guard = self.lock();
        let WorldInner { cache, kinds, .. } = &mut *guard;
        role_on(cache, kinds, caller, workspace, thing)
    }

    pub fn thing_answer(&self, caller: &Caller, workspace: &WorkspaceId, thing: &ThingId) -> Option<ThingAnswer> {
        let mut guard = self.lock();
        let WorldInner { cache, kinds, .. } = &mut *guard;
        thing_answer(cache, kinds, caller, workspace, thing)
    }

    pub fn effective_things(&self, caller: &Caller, workspace: &WorkspaceId) -> Vec<EffectiveThingEntry> {
        let mut guard = self.lock();
        let WorldInner { cache, kinds, .. } = &mut *guard;
        effective_things(cache, kinds, caller, workspace)
    }

    pub fn evaluate_ticks_for_caller(
        &self,
        caller: &Caller,
        workspace: &WorkspaceId,
        thing: &ThingId,
        required_ticks: &[String],
    ) -> AccessDecision {
        let mut guard = self.lock();
        let WorldInner { cache, kinds, .. } = &mut *guard;
        evaluate_ticks(cache, kinds, caller, workspace, thing, required_ticks)
    }

    pub fn granted_role(&self, caller: &Caller, workspace: &WorkspaceId, thing: Option<&ThingId>) -> RoleAnswer {
        let mut guard = self.lock();
        let WorldInner { cache, kinds, .. } = &mut *guard;
        preview_role(cache, kinds, caller, workspace, thing, PreviewMode::Granted)
    }

    pub fn inherited_role(&self, caller: &Caller, workspace: &WorkspaceId, thing: Option<&ThingId>) -> RoleAnswer {
        let mut guard = self.lock();
        let WorldInner { cache, kinds, .. } = &mut *guard;
        preview_role(cache, kinds, caller, workspace, thing, PreviewMode::Inherited)
    }

    pub fn when_private_role(&self, caller: &Caller, workspace: &WorkspaceId, thing: Option<&ThingId>) -> RoleAnswer {
        let mut guard = self.lock();
        let WorldInner { cache, kinds, .. } = &mut *guard;
        preview_role(cache, kinds, caller, workspace, thing, PreviewMode::WhenPrivate)
    }

    pub fn offered_roles(
        &self,
        workspace: &WorkspaceId,
        thing: Option<&ThingId>,
        audience: Audience,
    ) -> Vec<RoleValue> {
        let mut guard = self.lock();
        let WorldInner { cache, kinds, .. } = &mut *guard;
        offered_roles_at(cache, kinds, workspace, thing, audience)
    }

    pub fn override_state(
        &self,
        caller: &Caller,
        workspace: &WorkspaceId,
        kind: &str,
        makes: &[String],
        may: OverridePermissions,
    ) -> OverrideState {
        let mut guard = self.lock();
        let WorldInner { cache, kinds, .. } = &mut *guard;
        compute_override_state(cache, kinds, caller, workspace, kind, makes, may)
    }

    pub fn view_order_workspace(
        &self,
        workspace: &WorkspaceId,
        asked: Option<&str>,
        wide: &RegisteredWorkspaceViews,
        where_open: ViewWhere,
    ) -> OrderedView {
        let guard = self.lock();
        compute_workspace_view_order(&guard.cache, &guard.kinds, workspace, asked, wide, where_open)
    }

    pub fn view_order_thing(&self, thing: &ThingId, asked: Option<&str>, opens_with: Option<&str>) -> OrderedView {
        let guard = self.lock();
        compute_thing_view_order(&guard.cache, &guard.kinds, thing, asked, opens_with)
    }

    pub fn active_elevations_for_party(&self, party: &Party) -> Vec<ElevationRecord> {
        let guard = self.lock();
        let key = party_key(party);
        guard
            .cache
            .elevations_by_party
            .get(&key)
            .map_or_default(|m| m.values().cloned().collect())
    }

    pub fn elevation_end_notices(&self) -> Result<Vec<ElevationEndNotice>, WorldError> {
        let guard = self.lock();
        let mut stmt = guard
            .conn
            .prepare("SELECT id, session, at, place_name, end_json FROM things_elevation_ends ORDER BY id ASC")
            .map_err(map_sql_err)?;
        let mut rows = stmt.query([]).map_err(map_sql_err)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(map_sql_err)? {
            out.push(row_to_elevation_end(row)?);
        }
        Ok(out)
    }
}

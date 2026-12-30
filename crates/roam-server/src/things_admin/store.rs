use crate::identity::{AuthSession, PersonRole};
use crate::things_admin::eval::{
    check_access_version, check_duplicate_sibling_name, compute_effective_settings, default_kinds, default_offers,
    effective_role_for, elevation_status_of, next_id, require_elevation, seed_default_objects, summarize_object,
    upsert_member, would_create_cycle,
};
use crate::things_admin::model::{
    AccessRequestRecord, AddObjectInput, ElevationStatus, GrantTarget, GroupRecord, MemberRecord, ObjectDetailView,
    ObjectSummaryView, PluginOfferRecord, RoleGrantRecord, ShareInviteRecord, ShareRole, ShareStateView, ThingKindDef,
    ThingObject, ThingsAdminError, ThingsSnapshotView, UpdateObjectInput,
};
use std::collections::BTreeMap;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

pub const DEFAULT_ELEVATION_TTL_MS: u64 = 5 * 60 * 1000;

#[derive(Default)]
pub(crate) struct ThingsAdminInner {
    pub(crate) revision: u64,
    pub(crate) access_version: u64,
    pub(crate) next_seq: u64,
    pub(crate) kinds: Vec<ThingKindDef>,
    pub(crate) objects: BTreeMap<String, ThingObject>,
    pub(crate) groups: BTreeMap<String, GroupRecord>,
    pub(crate) members: BTreeMap<String, MemberRecord>,
    pub(crate) grants: BTreeMap<(String, GrantTarget), RoleGrantRecord>,
    pub(crate) requests: BTreeMap<String, AccessRequestRecord>,
    pub(crate) invites: Vec<ShareInviteRecord>,
    pub(crate) elevations: BTreeMap<String, u64>,
    pub(crate) offers: Vec<PluginOfferRecord>,
}

pub struct ThingsAdminStore {
    inner: RwLock<ThingsAdminInner>,
}

impl Default for ThingsAdminStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ThingsAdminStore {
    pub fn new() -> Self {
        let mut inner = ThingsAdminInner {
            revision: 1,
            access_version: 1,
            next_seq: 1,
            kinds: default_kinds(),
            offers: default_offers(),
            ..ThingsAdminInner::default()
        };
        seed_default_objects(&mut inner);
        Self {
            inner: RwLock::new(inner),
        }
    }

    pub(crate) fn read_state(&self) -> Result<RwLockReadGuard<'_, ThingsAdminInner>, ThingsAdminError> {
        self.inner
            .read()
            .map_err(|_| ThingsAdminError::Internal("things_admin lock poisoned".to_owned()))
    }

    pub(crate) fn write_state(&self) -> Result<RwLockWriteGuard<'_, ThingsAdminInner>, ThingsAdminError> {
        self.inner
            .write()
            .map_err(|_| ThingsAdminError::Internal("things_admin lock poisoned".to_owned()))
    }

    pub fn grant_elevation(
        &self,
        session: &AuthSession,
        ttl_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<ElevationStatus, ThingsAdminError> {
        let mut st = self.write_state()?;
        upsert_member(&mut st, session);
        let expires_at = now_ms.saturating_add(ttl_ms.unwrap_or(DEFAULT_ELEVATION_TTL_MS));
        st.elevations.insert(session.person_id.clone(), expires_at);
        Ok(elevation_status_of(&st, &session.person_id, now_ms))
    }

    pub fn revoke_elevation(&self, session: &AuthSession, now_ms: u64) -> Result<ElevationStatus, ThingsAdminError> {
        let mut st = self.write_state()?;
        st.elevations.remove(&session.person_id);
        Ok(elevation_status_of(&st, &session.person_id, now_ms))
    }

    pub fn snapshot(
        &self,
        session: &AuthSession,
        include_archived: bool,
        now_ms: u64,
    ) -> Result<ThingsSnapshotView, ThingsAdminError> {
        {
            let mut st = self.write_state()?;
            upsert_member(&mut st, session);
        }
        let st = self.read_state()?;
        let mut objects: Vec<ObjectSummaryView> = st
            .objects
            .values()
            .filter(|o| include_archived || !o.archived)
            .filter_map(|o| {
                let role = effective_role_for(&st, session, &o.id);
                (role != ShareRole::None).then(|| summarize_object(o, role))
            })
            .collect();
        objects.sort_by(|a, b| {
            a.parent_id
                .cmp(&b.parent_id)
                .then(a.order_index.cmp(&b.order_index))
                .then(a.id.cmp(&b.id))
        });
        let me = MemberRecord {
            person_id: session.person_id.clone(),
            name: session.person_name.clone(),
            role: session.role.as_str().to_owned(),
        };
        let is_owner = session.role == PersonRole::Owner;
        let groups = st
            .groups
            .values()
            .filter(|g| is_owner || g.member_ids.contains(&session.person_id))
            .cloned()
            .collect();
        let members = if is_owner {
            st.members.values().cloned().collect()
        } else {
            vec![me.clone()]
        };

        Ok(ThingsSnapshotView {
            me,
            elevation: elevation_status_of(&st, &session.person_id, now_ms),
            kinds: st.kinds.clone(),
            objects,
            groups,
            members,
            offers: st.offers.clone(),
            access_version: st.access_version,
            revision: st.revision,
        })
    }

    pub fn object_detail(&self, session: &AuthSession, object_id: &str) -> Result<ObjectDetailView, ThingsAdminError> {
        let st = self.read_state()?;
        let obj = st
            .objects
            .get(object_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("object {object_id} not found")))?;
        let role = effective_role_for(&st, session, &obj.id);
        if role == ShareRole::None {
            return Err(ThingsAdminError::Forbidden("access denied for this object".to_owned()));
        }
        Ok(ObjectDetailView {
            object: summarize_object(obj, role),
            private_note: obj.private_note.clone(),
            effective_settings: compute_effective_settings(&st, &obj.id),
            access_version: st.access_version,
            revision: st.revision,
        })
    }

    pub fn share_state(
        &self,
        session: &AuthSession,
        object_id: &str,
        now_ms: u64,
    ) -> Result<ShareStateView, ThingsAdminError> {
        let st = self.read_state()?;
        let obj = st
            .objects
            .get(object_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("object {object_id} not found")))?;
        let role = effective_role_for(&st, session, &obj.id);
        if role == ShareRole::None {
            return Err(ThingsAdminError::Forbidden("access denied for this object".to_owned()));
        }
        let is_admin = role == ShareRole::Admin;
        Ok(ShareStateView {
            object: summarize_object(obj, role),
            private_note: obj.private_note.clone(),
            effective_role: role,
            visible_actions: role.visible_actions(),
            effective_settings: compute_effective_settings(&st, &obj.id),
            grants: if is_admin {
                st.grants
                    .values()
                    .filter(|g| g.object_id == object_id)
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            },
            groups: if is_admin {
                st.groups.values().cloned().collect()
            } else {
                Vec::new()
            },
            members: if is_admin {
                st.members.values().cloned().collect()
            } else {
                Vec::new()
            },
            requests: st
                .requests
                .values()
                .filter(|r| r.object_id == object_id && (is_admin || r.requester_id == session.person_id))
                .cloned()
                .collect(),
            invites: if is_admin {
                st.invites
                    .iter()
                    .filter(|i| i.object_id == object_id)
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            },
            access_version: st.access_version,
            revision: st.revision,
            elevation: elevation_status_of(&st, &session.person_id, now_ms),
        })
    }

    pub fn add_object(
        &self,
        session: &AuthSession,
        input: AddObjectInput<'_>,
    ) -> Result<ObjectDetailView, ThingsAdminError> {
        let trimmed = input.name.trim();
        if trimmed.is_empty() {
            return Err(ThingsAdminError::InvalidInput("object name cannot be empty".to_owned()));
        }
        let mut st = self.write_state()?;
        upsert_member(&mut st, session);
        check_access_version(&st, input.expected_access_version)?;
        validate_add_parent(&st, session, input.parent_id)?;
        if input.is_private {
            require_elevation(&st, &session.person_id, input.now_ms)?;
        }
        check_duplicate_sibling_name(&st, input.parent_id, trimmed, None)?;

        let id = insert_new_object(&mut st, session, trimmed, &input);
        build_detail_view(&st, session, &id)
    }

    pub fn update_object(
        &self,
        session: &AuthSession,
        input: UpdateObjectInput<'_>,
    ) -> Result<ObjectDetailView, ThingsAdminError> {
        let mut st = self.write_state()?;
        check_access_version(&st, input.expected_access_version)?;
        if effective_role_for(&st, session, input.object_id).rank() < ShareRole::Editor.rank() {
            return Err(ThingsAdminError::Forbidden("editor or admin role required".to_owned()));
        }
        let parent_id = st
            .objects
            .get(input.object_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("object {} not found", input.object_id)))?
            .parent_id
            .clone();
        if let Some(new_name) = input.name {
            let trimmed = new_name.trim();
            if trimmed.is_empty() {
                return Err(ThingsAdminError::InvalidInput("object name cannot be empty".to_owned()));
            }
            check_duplicate_sibling_name(&st, parent_id.as_deref(), trimmed, Some(input.object_id))?;
        }
        let obj = st
            .objects
            .get_mut(input.object_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("object {} not found", input.object_id)))?;
        if let Some(new_name) = input.name {
            obj.name = new_name.trim().to_owned();
        }
        if let Some(new_kind) = input.kind
            && !new_kind.trim().is_empty()
        {
            obj.kind = new_kind.trim().to_owned();
        }
        if let Some(note) = input.private_note {
            obj.private_note = note.to_owned();
        }
        obj.updated_at_ms = input.now_ms;
        st.revision += 1;
        build_detail_view(&st, session, input.object_id)
    }

    pub fn move_object(
        &self,
        session: &AuthSession,
        object_id: &str,
        new_parent_id: Option<&str>,
        expected_access_version: Option<u64>,
        now_ms: u64,
    ) -> Result<ObjectDetailView, ThingsAdminError> {
        let mut st = self.write_state()?;
        check_access_version(&st, expected_access_version)?;
        if effective_role_for(&st, session, object_id).rank() < ShareRole::Editor.rank() {
            return Err(ThingsAdminError::Forbidden(
                "editor or admin role required to move".to_owned(),
            ));
        }
        let current_name = st
            .objects
            .get(object_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("object {object_id} not found")))?
            .name
            .clone();
        if let Some(target_parent) = new_parent_id {
            if !st.objects.contains_key(target_parent) {
                return Err(ThingsAdminError::NotFound(format!("parent {target_parent} not found")));
            }
            if would_create_cycle(&st, object_id, target_parent) {
                return Err(ThingsAdminError::CycleDetected(
                    "cannot move an object into itself or a descendant".to_owned(),
                ));
            }
            if effective_role_for(&st, session, target_parent).rank() < ShareRole::Editor.rank() {
                return Err(ThingsAdminError::Forbidden(
                    "editor or admin role required on destination parent".to_owned(),
                ));
            }
        }
        check_duplicate_sibling_name(&st, new_parent_id, &current_name, Some(object_id))?;
        let new_order = st
            .objects
            .values()
            .filter(|o| o.parent_id.as_deref() == new_parent_id && !o.archived && o.id != object_id)
            .count();
        let obj = st
            .objects
            .get_mut(object_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("object {object_id} not found")))?;
        obj.parent_id = new_parent_id.map(ToOwned::to_owned);
        obj.order_index = new_order;
        obj.updated_at_ms = now_ms;
        st.revision += 1;
        st.access_version += 1;
        build_detail_view(&st, session, object_id)
    }

    pub fn reorder_siblings(
        &self,
        session: &AuthSession,
        parent_id: Option<&str>,
        ordered_ids: &[String],
        expected_access_version: Option<u64>,
        now_ms: u64,
    ) -> Result<u64, ThingsAdminError> {
        let mut st = self.write_state()?;
        check_access_version(&st, expected_access_version)?;
        validate_add_parent(&st, session, parent_id)?;
        for (idx, id) in ordered_ids.iter().enumerate() {
            if let Some(obj) = st.objects.get_mut(id)
                && obj.parent_id.as_deref() == parent_id
            {
                obj.order_index = idx;
                obj.updated_at_ms = now_ms;
            }
        }
        st.revision += 1;
        Ok(st.revision)
    }

    pub fn archive_object(
        &self,
        session: &AuthSession,
        object_id: &str,
        confirmed: bool,
        expected_access_version: Option<u64>,
        now_ms: u64,
    ) -> Result<u64, ThingsAdminError> {
        if !confirmed {
            return Err(ThingsAdminError::ConfirmationRequired(
                "explicit destructive confirmation is required to archive".to_owned(),
            ));
        }
        let mut st = self.write_state()?;
        check_access_version(&st, expected_access_version)?;
        if effective_role_for(&st, session, object_id) != ShareRole::Admin {
            return Err(ThingsAdminError::Forbidden("admin role required to archive".to_owned()));
        }
        require_elevation(&st, &session.person_id, now_ms)?;
        let obj = st
            .objects
            .get_mut(object_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("object {object_id} not found")))?;
        obj.archived = true;
        obj.updated_at_ms = now_ms;
        st.revision += 1;
        st.access_version += 1;
        Ok(st.revision)
    }
}

fn validate_add_parent(
    st: &ThingsAdminInner,
    session: &AuthSession,
    parent_id: Option<&str>,
) -> Result<(), ThingsAdminError> {
    if let Some(pid) = parent_id {
        if !st.objects.contains_key(pid) {
            return Err(ThingsAdminError::NotFound(format!("parent {pid} not found")));
        }
        if effective_role_for(st, session, pid).rank() < ShareRole::Editor.rank() {
            return Err(ThingsAdminError::Forbidden("editor or admin role required".to_owned()));
        }
    } else if session.role != PersonRole::Owner {
        return Err(ThingsAdminError::Forbidden("owner role required at root".to_owned()));
    }
    Ok(())
}

fn insert_new_object(
    st: &mut ThingsAdminInner,
    session: &AuthSession,
    trimmed: &str,
    input: &AddObjectInput<'_>,
) -> String {
    let sibling_count = st
        .objects
        .values()
        .filter(|o| o.parent_id.as_deref() == input.parent_id && !o.archived)
        .count();
    let id = next_id(st, "obj");
    let obj = ThingObject {
        id: id.clone(),
        name: trimmed.to_owned(),
        kind: if input.kind.trim().is_empty() {
            "workspace".to_owned()
        } else {
            input.kind.trim().to_owned()
        },
        parent_id: input.parent_id.map(ToOwned::to_owned),
        order_index: sibling_count,
        owner_id: session.person_id.clone(),
        is_private: input.is_private,
        archived: false,
        private_note: input
            .private_note
            .map_or_else(|| format!("Private details for {trimmed}"), ToOwned::to_owned),
        settings: BTreeMap::new(),
        created_at_ms: input.now_ms,
        updated_at_ms: input.now_ms,
    };
    st.objects.insert(id.clone(), obj);
    st.revision += 1;
    if input.is_private {
        st.access_version += 1;
    }
    id
}

pub(crate) fn build_detail_view(
    st: &ThingsAdminInner,
    session: &AuthSession,
    object_id: &str,
) -> Result<ObjectDetailView, ThingsAdminError> {
    let obj = st
        .objects
        .get(object_id)
        .ok_or_else(|| ThingsAdminError::NotFound(format!("object {object_id} not found")))?;
    let role = effective_role_for(st, session, object_id);
    Ok(ObjectDetailView {
        object: summarize_object(obj, role),
        private_note: obj.private_note.clone(),
        effective_settings: compute_effective_settings(st, object_id),
        access_version: st.access_version,
        revision: st.revision,
    })
}

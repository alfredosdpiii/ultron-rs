use crate::identity::{AuthSession, PersonRole};
use crate::things_admin::eval::{
    check_access_version, compute_effective_settings, effective_role_for, next_id, require_elevation, upsert_member,
};
use crate::things_admin::model::{
    AccessRequestRecord, AccessRequestStatus, EffectiveSettingView, GrantTarget, GroupRecord, MemberRecord,
    ObjectDetailView, PluginOfferRecord, RoleGrantRecord, SettingEntry, SettingOverrideInput, ShareInviteRecord,
    ShareRole, ThingObject, ThingsAdminError,
};
use crate::things_admin::store::{ThingsAdminStore, build_detail_view};
use std::collections::{BTreeMap, BTreeSet};

impl ThingsAdminStore {
    pub fn set_private(
        &self,
        session: &AuthSession,
        object_id: &str,
        is_private: bool,
        expected_access_version: Option<u64>,
        now_ms: u64,
    ) -> Result<ObjectDetailView, ThingsAdminError> {
        let mut st = self.write_state()?;
        check_access_version(&st, expected_access_version)?;
        if effective_role_for(&st, session, object_id) != ShareRole::Admin {
            return Err(ThingsAdminError::Forbidden(
                "admin role required to change private visibility".to_owned(),
            ));
        }
        require_elevation(&st, &session.person_id, now_ms)?;
        let obj = st
            .objects
            .get_mut(object_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("object {object_id} not found")))?;
        obj.is_private = is_private;
        obj.updated_at_ms = now_ms;
        st.revision += 1;
        st.access_version += 1;
        build_detail_view(&st, session, object_id)
    }

    pub fn set_setting_override(
        &self,
        session: &AuthSession,
        input: SettingOverrideInput<'_>,
    ) -> Result<Vec<EffectiveSettingView>, ThingsAdminError> {
        let trimmed_key = input.key.trim();
        if trimmed_key.is_empty() {
            return Err(ThingsAdminError::InvalidInput("setting key cannot be empty".to_owned()));
        }
        let mut st = self.write_state()?;
        check_access_version(&st, input.expected_access_version)?;
        if effective_role_for(&st, session, input.object_id) != ShareRole::Admin {
            return Err(ThingsAdminError::Forbidden(
                "admin role required to override or disable settings".to_owned(),
            ));
        }
        let is_locked_ancestor = compute_effective_settings(&st, input.object_id)
            .iter()
            .any(|s| s.key == trimmed_key && s.locked && s.source_object_id != input.object_id);
        if input.disabled || input.locked || is_locked_ancestor {
            require_elevation(&st, &session.person_id, input.now_ms)?;
        }
        let obj = st
            .objects
            .get_mut(input.object_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("object {} not found", input.object_id)))?;
        obj.settings.insert(
            trimmed_key.to_owned(),
            SettingEntry {
                value: input.value.to_owned(),
                disabled: input.disabled,
                locked: input.locked,
            },
        );
        obj.updated_at_ms = input.now_ms;
        st.revision += 1;
        Ok(compute_effective_settings(&st, input.object_id))
    }

    pub fn create_group(
        &self,
        session: &AuthSession,
        name: &str,
        now_ms: u64,
    ) -> Result<GroupRecord, ThingsAdminError> {
        if session.role != PersonRole::Owner {
            return Err(ThingsAdminError::Forbidden(
                "owner role required to create groups".to_owned(),
            ));
        }
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(ThingsAdminError::InvalidInput("group name cannot be empty".to_owned()));
        }
        let mut st = self.write_state()?;
        let lower = trimmed.to_ascii_lowercase();
        if st.groups.values().any(|g| g.name.to_ascii_lowercase() == lower) {
            return Err(ThingsAdminError::DuplicateName(format!(
                "group named '{trimmed}' already exists"
            )));
        }
        let id = next_id(&mut st, "grp");
        let group = GroupRecord {
            id: id.clone(),
            name: trimmed.to_owned(),
            member_ids: BTreeSet::new(),
            created_at_ms: now_ms,
        };
        st.groups.insert(id, group.clone());
        st.revision += 1;
        st.access_version += 1;
        Ok(group)
    }

    pub fn update_group_member(
        &self,
        session: &AuthSession,
        group_id: &str,
        person_id: &str,
        add: bool,
    ) -> Result<GroupRecord, ThingsAdminError> {
        if session.role != PersonRole::Owner {
            return Err(ThingsAdminError::Forbidden(
                "owner role required to manage group membership".to_owned(),
            ));
        }
        let mut st = self.write_state()?;
        let group = st
            .groups
            .get_mut(group_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("group {group_id} not found")))?;
        if add {
            group.member_ids.insert(person_id.to_owned());
        } else {
            group.member_ids.remove(person_id);
        }
        let updated = group.clone();
        st.revision += 1;
        st.access_version += 1;
        Ok(updated)
    }

    pub fn grant_role(
        &self,
        session: &AuthSession,
        object_id: &str,
        target: GrantTarget,
        role: ShareRole,
        expected_access_version: Option<u64>,
        now_ms: u64,
    ) -> Result<RoleGrantRecord, ThingsAdminError> {
        let mut st = self.write_state()?;
        check_access_version(&st, expected_access_version)?;
        if !st.objects.contains_key(object_id) {
            return Err(ThingsAdminError::NotFound(format!("object {object_id} not found")));
        }
        if effective_role_for(&st, session, object_id) != ShareRole::Admin {
            return Err(ThingsAdminError::Forbidden(
                "admin role required to manage grants".to_owned(),
            ));
        }
        if role == ShareRole::Admin {
            require_elevation(&st, &session.person_id, now_ms)?;
        }
        let key = (object_id.to_owned(), target.clone());
        let rec = RoleGrantRecord {
            object_id: object_id.to_owned(),
            target,
            role,
            granted_by: session.person_id.clone(),
            updated_at_ms: now_ms,
        };
        if role == ShareRole::None {
            st.grants.remove(&key);
        } else {
            st.grants.insert(key, rec.clone());
        }
        st.revision += 1;
        st.access_version += 1;
        Ok(rec)
    }

    pub fn revoke_role(
        &self,
        session: &AuthSession,
        object_id: &str,
        target: GrantTarget,
        expected_access_version: Option<u64>,
    ) -> Result<u64, ThingsAdminError> {
        let mut st = self.write_state()?;
        check_access_version(&st, expected_access_version)?;
        if !st.objects.contains_key(object_id) {
            return Err(ThingsAdminError::NotFound(format!("object {object_id} not found")));
        }
        if effective_role_for(&st, session, object_id) != ShareRole::Admin {
            return Err(ThingsAdminError::Forbidden(
                "admin role required to revoke grants".to_owned(),
            ));
        }
        st.grants.remove(&(object_id.to_owned(), target));
        st.revision += 1;
        st.access_version += 1;
        Ok(st.access_version)
    }

    pub fn create_access_request(
        &self,
        session: &AuthSession,
        object_id: &str,
        requested_role: ShareRole,
        note: &str,
        now_ms: u64,
    ) -> Result<AccessRequestRecord, ThingsAdminError> {
        if requested_role == ShareRole::None {
            return Err(ThingsAdminError::InvalidInput(
                "requested role must be viewer, editor, or admin".to_owned(),
            ));
        }
        let mut st = self.write_state()?;
        upsert_member(&mut st, session);
        if !st.objects.contains_key(object_id) {
            return Err(ThingsAdminError::NotFound(format!("object {object_id} not found")));
        }
        let id = next_id(&mut st, "req");
        let rec = AccessRequestRecord {
            id: id.clone(),
            object_id: object_id.to_owned(),
            requester_id: session.person_id.clone(),
            requester_name: session.person_name.clone(),
            requested_role,
            note: note.trim().to_owned(),
            status: AccessRequestStatus::Pending,
            created_at_ms: now_ms,
        };
        st.requests.insert(id, rec.clone());
        st.revision += 1;
        Ok(rec)
    }

    pub fn resolve_access_request(
        &self,
        session: &AuthSession,
        request_id: &str,
        approve: bool,
        now_ms: u64,
    ) -> Result<AccessRequestRecord, ThingsAdminError> {
        let mut st = self.write_state()?;
        let existing = st
            .requests
            .get(request_id)
            .cloned()
            .ok_or_else(|| ThingsAdminError::NotFound(format!("request {request_id} not found")))?;
        if effective_role_for(&st, session, &existing.object_id) != ShareRole::Admin {
            return Err(ThingsAdminError::Forbidden(
                "admin role required to resolve access requests".to_owned(),
            ));
        }
        if approve && existing.requested_role == ShareRole::Admin {
            require_elevation(&st, &session.person_id, now_ms)?;
        }
        if approve {
            let target = GrantTarget::Person {
                id: existing.requester_id.clone(),
            };
            st.grants.insert(
                (existing.object_id.clone(), target.clone()),
                RoleGrantRecord {
                    object_id: existing.object_id.clone(),
                    target,
                    role: existing.requested_role,
                    granted_by: session.person_id.clone(),
                    updated_at_ms: now_ms,
                },
            );
            st.access_version += 1;
        }
        let req = st
            .requests
            .get_mut(request_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("request {request_id} not found")))?;
        req.status = if approve {
            AccessRequestStatus::Approved
        } else {
            AccessRequestStatus::Denied
        };
        let updated = req.clone();
        st.revision += 1;
        Ok(updated)
    }

    pub fn record_invite(
        &self,
        session: &AuthSession,
        object_id: &str,
        role: ShareRole,
        invite_id: String,
        url: String,
        expires_at_ms: u64,
    ) -> Result<ShareInviteRecord, ThingsAdminError> {
        let mut st = self.write_state()?;
        if !st.objects.contains_key(object_id) {
            return Err(ThingsAdminError::NotFound(format!("object {object_id} not found")));
        }
        if effective_role_for(&st, session, object_id) != ShareRole::Admin {
            return Err(ThingsAdminError::Forbidden(
                "admin role required to mint share invites".to_owned(),
            ));
        }
        let rec = ShareInviteRecord {
            invite_id,
            object_id: object_id.to_owned(),
            role,
            url,
            expires_at_ms,
            created_by: session.person_id.clone(),
        };
        st.invites.push(rec.clone());
        st.revision += 1;
        Ok(rec)
    }

    pub fn toggle_offer(
        &self,
        session: &AuthSession,
        offer_id: &str,
        enabled: bool,
    ) -> Result<PluginOfferRecord, ThingsAdminError> {
        if session.role != PersonRole::Owner {
            return Err(ThingsAdminError::Forbidden(
                "owner role required to toggle plugin offers".to_owned(),
            ));
        }
        let mut st = self.write_state()?;
        let offer = st
            .offers
            .iter_mut()
            .find(|o| o.id == offer_id)
            .ok_or_else(|| ThingsAdminError::NotFound(format!("offer {offer_id} not found")))?;
        if !offer.available {
            return Err(ThingsAdminError::InvalidInput(format!(
                "facet {offer_id} is currently unavailable"
            )));
        }
        if offer.activation_unit.is_some() && !enabled {
            return Err(ThingsAdminError::Forbidden(
                "atomic core unit pi.chrome+pi.things cannot be half-disabled".to_owned(),
            ));
        }
        offer.enabled = enabled;
        let updated = offer.clone();
        st.revision += 1;
        Ok(updated)
    }

    pub fn seed_benchmark(
        &self,
        session: &AuthSession,
        object_count: usize,
        member_count: usize,
        now_ms: u64,
    ) -> Result<(usize, usize), ThingsAdminError> {
        if session.role != PersonRole::Owner {
            return Err(ThingsAdminError::Forbidden(
                "owner role required to seed benchmark".to_owned(),
            ));
        }
        let capped_objects = object_count.min(5000);
        let capped_members = member_count.min(1000);
        let mut st = self.write_state()?;
        upsert_member(&mut st, session);

        let existing_objects = st.objects.len();
        for idx in existing_objects..capped_objects {
            let id = format!("bench-obj-{idx:04}");
            let kind = match idx % 3 {
                0 => "workspace",
                1 => "folder",
                _ => "document",
            };
            st.objects.entry(id.clone()).or_insert_with(|| ThingObject {
                id,
                name: format!("Workspace Item {idx:04}"),
                kind: kind.to_owned(),
                parent_id: Some("root-workspace".to_owned()),
                order_index: idx,
                owner_id: session.person_id.clone(),
                is_private: idx % 10 == 0,
                archived: false,
                private_note: format!("Benchmark detail {idx}"),
                settings: BTreeMap::new(),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            });
        }
        let existing_members = st.members.len();
        for idx in existing_members..capped_members {
            let pid = format!("bench-member-{idx:03}");
            st.members.entry(pid.clone()).or_insert_with(|| MemberRecord {
                person_id: pid,
                name: format!("Member {idx:03}"),
                role: "member".to_owned(),
            });
        }
        st.revision += 1;
        Ok((st.objects.len(), st.members.len()))
    }
}

use crate::identity::{AuthSession, PersonRole};
use crate::things_admin::model::{
    EffectiveSettingView, ElevationStatus, GrantTarget, MemberRecord, ObjectSummaryView, PluginOfferRecord,
    SettingEntry, ShareRole, ThingKindDef, ThingObject, ThingsAdminError,
};
use crate::things_admin::store::ThingsAdminInner;
use std::collections::BTreeMap;

pub(crate) fn upsert_member(st: &mut ThingsAdminInner, session: &AuthSession) {
    st.members.insert(
        session.person_id.clone(),
        MemberRecord {
            person_id: session.person_id.clone(),
            name: session.person_name.clone(),
            role: session.role.as_str().to_owned(),
        },
    );
}

pub(crate) fn next_id(st: &mut ThingsAdminInner, prefix: &str) -> String {
    let seq = st.next_seq;
    st.next_seq += 1;
    format!("{prefix}-{seq:04}")
}

pub(crate) fn check_access_version(st: &ThingsAdminInner, expected: Option<u64>) -> Result<(), ThingsAdminError> {
    if let Some(exp) = expected
        && exp != st.access_version
    {
        return Err(ThingsAdminError::StaleDialogCommit {
            expected: exp,
            current: st.access_version,
        });
    }
    Ok(())
}

pub(crate) fn elevation_status_of(st: &ThingsAdminInner, person_id: &str, now_ms: u64) -> ElevationStatus {
    match st.elevations.get(person_id).copied() {
        Some(expires_at) if now_ms < expires_at => ElevationStatus {
            active: true,
            expires_at_ms: Some(expires_at),
            remaining_ms: expires_at.saturating_sub(now_ms),
        },
        _ => ElevationStatus {
            active: false,
            expires_at_ms: None,
            remaining_ms: 0,
        },
    }
}

pub(crate) fn require_elevation(st: &ThingsAdminInner, person_id: &str, now_ms: u64) -> Result<(), ThingsAdminError> {
    if elevation_status_of(st, person_id, now_ms).active {
        Ok(())
    } else {
        Err(ThingsAdminError::ElevationRequired(
            "active elevation required for this protected action".to_owned(),
        ))
    }
}

pub(crate) fn check_duplicate_sibling_name(
    st: &ThingsAdminInner,
    parent_id: Option<&str>,
    name: &str,
    exclude_id: Option<&str>,
) -> Result<(), ThingsAdminError> {
    let target = name.to_ascii_lowercase();
    let dup = st.objects.values().any(|o| {
        !o.archived
            && o.parent_id.as_deref() == parent_id
            && exclude_id.is_none_or(|ex| o.id != ex)
            && o.name.to_ascii_lowercase() == target
    });
    if dup {
        return Err(ThingsAdminError::DuplicateName(format!(
            "an object named '{name}' already exists in this location"
        )));
    }
    Ok(())
}

pub(crate) fn would_create_cycle(st: &ThingsAdminInner, object_id: &str, target_parent_id: &str) -> bool {
    let mut cursor = Some(target_parent_id);
    let mut guard = 0usize;
    while let Some(curr) = cursor {
        if curr == object_id {
            return true;
        }
        guard += 1;
        if guard > st.objects.len() + 1 {
            return true;
        }
        cursor = st.objects.get(curr).and_then(|o| o.parent_id.as_deref());
    }
    false
}

pub(crate) fn explicit_role_on_object(st: &ThingsAdminInner, person_id: &str, object_id: &str) -> ShareRole {
    let mut best = st
        .grants
        .get(&(
            object_id.to_owned(),
            GrantTarget::Person {
                id: person_id.to_owned(),
            },
        ))
        .map_or(ShareRole::None, |g| g.role);
    for group in st.groups.values() {
        if group.member_ids.contains(person_id)
            && let Some(g_grant) = st
                .grants
                .get(&(object_id.to_owned(), GrantTarget::Group { id: group.id.clone() }))
        {
            best = best.max_role(g_grant.role);
        }
    }
    best
}

pub(crate) fn effective_role_for(st: &ThingsAdminInner, session: &AuthSession, object_id: &str) -> ShareRole {
    let Some(obj) = st.objects.get(object_id) else {
        return ShareRole::None;
    };
    if session.role == PersonRole::Owner || obj.owner_id == session.person_id {
        return ShareRole::Admin;
    }
    let mut best = explicit_role_on_object(st, &session.person_id, object_id);
    if obj.is_private {
        return best;
    }
    let mut cursor = obj.parent_id.as_deref();
    let mut guard = 0usize;
    while let Some(parent_id) = cursor {
        guard += 1;
        if guard > st.objects.len() + 1 {
            break;
        }
        best = best.max_role(explicit_role_on_object(st, &session.person_id, parent_id));
        let Some(parent) = st.objects.get(parent_id) else {
            break;
        };
        if parent.is_private {
            break;
        }
        cursor = parent.parent_id.as_deref();
    }
    best
}

pub(crate) fn compute_effective_settings(st: &ThingsAdminInner, object_id: &str) -> Vec<EffectiveSettingView> {
    let mut chain: Vec<&ThingObject> = Vec::new();
    let mut cursor = Some(object_id);
    let mut guard = 0usize;
    while let Some(curr) = cursor {
        guard += 1;
        if guard > st.objects.len() + 1 {
            break;
        }
        let Some(obj) = st.objects.get(curr) else {
            break;
        };
        chain.push(obj);
        cursor = obj.parent_id.as_deref();
    }
    chain.reverse();

    let mut resolved: BTreeMap<String, EffectiveSettingView> = BTreeMap::new();
    for obj in chain {
        let is_self = obj.id == object_id;
        for (key, entry) in &obj.settings {
            let had_parent = resolved.contains_key(key);
            resolved.insert(
                key.clone(),
                EffectiveSettingView {
                    key: key.clone(),
                    value: entry.value.clone(),
                    source_object_id: obj.id.clone(),
                    inherited: !is_self,
                    overridden: is_self && had_parent,
                    disabled: entry.disabled,
                    locked: entry.locked,
                },
            );
        }
    }
    resolved.into_values().collect()
}

pub(crate) fn summarize_object(obj: &ThingObject, role: ShareRole) -> ObjectSummaryView {
    ObjectSummaryView {
        id: obj.id.clone(),
        name: obj.name.clone(),
        kind: obj.kind.clone(),
        parent_id: obj.parent_id.clone(),
        order_index: obj.order_index,
        owner_id: obj.owner_id.clone(),
        is_private: obj.is_private,
        archived: obj.archived,
        effective_role: role,
        visible_actions: role.visible_actions(),
    }
}

pub(crate) fn default_kinds() -> Vec<ThingKindDef> {
    let rows: [(&str, &str, &str, &str, &[&str]); 3] = [
        (
            "workspace",
            "Workspace",
            "Shared top-level container with settings inheritance",
            "grid",
            &["name", "theme", "private"],
        ),
        (
            "folder",
            "Folder",
            "Nested group of objects that can inherit or cut off access",
            "folder",
            &["name", "parentId", "private"],
        ),
        (
            "document",
            "Document",
            "Collaborative document with private details and sharing controls",
            "file-text",
            &["name", "parentId", "privateNote"],
        ),
    ];
    rows.into_iter()
        .map(|(id, title, description, icon, fields)| ThingKindDef {
            id: id.to_owned(),
            title: title.to_owned(),
            description: description.to_owned(),
            icon: icon.to_owned(),
            fields: fields.iter().map(|f| (*f).to_owned()).collect(),
        })
        .collect()
}

pub(crate) fn default_offers() -> Vec<PluginOfferRecord> {
    let rows = [
        (
            "pi.chrome",
            "Chrome Frame",
            "App switcher, Plugins, Me, and responsive phone rail",
            false,
            true,
            true,
            Some("pi.chrome+pi.things"),
        ),
        (
            "pi.things",
            "Things Administration",
            "Settings, kind forms, move/order/archive, and Share dialogs",
            false,
            true,
            true,
            Some("pi.chrome+pi.things"),
        ),
        (
            "pi.canvas",
            "Canvas Boards",
            "Optional spatial board surface for workspaces",
            true,
            false,
            true,
            None,
        ),
        (
            "pi.unavailable-preview",
            "Unavailable Facet Preview",
            "Graceful fallback when a facet bundle is unavailable",
            true,
            false,
            false,
            None,
        ),
    ];
    rows.into_iter()
        .map(
            |(id, title, description, opt_in, enabled, available, unit)| PluginOfferRecord {
                id: id.to_owned(),
                title: title.to_owned(),
                description: description.to_owned(),
                opt_in,
                enabled,
                available,
                activation_unit: unit.map(ToOwned::to_owned),
            },
        )
        .collect()
}

pub(crate) fn seed_default_objects(st: &mut ThingsAdminInner) {
    let mut root_settings = BTreeMap::new();
    root_settings.insert(
        "theme".to_owned(),
        SettingEntry {
            value: "system".to_owned(),
            disabled: false,
            locked: false,
        },
    );
    root_settings.insert(
        "allowExternalInvites".to_owned(),
        SettingEntry {
            value: "enabled".to_owned(),
            disabled: false,
            locked: false,
        },
    );
    let defaults = [
        (
            "root-workspace",
            "Main Workspace",
            "workspace",
            None,
            "Root workspace operational notes",
            root_settings,
        ),
        (
            "child-roadmap",
            "Q4 Roadmap",
            "document",
            Some("root-workspace"),
            "CONFIDENTIAL-ROADMAP-SECRET-42",
            BTreeMap::new(),
        ),
    ];
    for (id, name, kind, parent_id, note, settings) in defaults {
        st.objects.insert(
            id.to_owned(),
            ThingObject {
                id: id.to_owned(),
                name: name.to_owned(),
                kind: kind.to_owned(),
                parent_id: parent_id.map(ToOwned::to_owned),
                order_index: 0,
                owner_id: "owner".to_owned(),
                is_private: false,
                archived: false,
                private_note: note.to_owned(),
                settings,
                created_at_ms: 1,
                updated_at_ms: 1,
            },
        );
    }
}

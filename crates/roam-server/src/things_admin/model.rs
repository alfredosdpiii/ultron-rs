use roam_core::access::Rung;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareRole {
    None,
    Viewer,
    Editor,
    Admin,
}

impl ShareRole {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "viewer" | "see" => Some(Self::Viewer),
            "editor" | "use" => Some(Self::Editor),
            "admin" | "owner" => Some(Self::Admin),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Viewer => "viewer",
            Self::Editor => "editor",
            Self::Admin => "admin",
        }
    }

    pub fn to_rung(self) -> Option<Rung> {
        match self {
            Self::None => None,
            Self::Viewer => Some(Rung::Viewer),
            Self::Editor => Some(Rung::Editor),
            Self::Admin => Some(Rung::Admin),
        }
    }

    pub fn rank(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Viewer => 1,
            Self::Editor => 2,
            Self::Admin => 3,
        }
    }

    pub fn max_role(self, other: Self) -> Self {
        if self.rank() >= other.rank() { self } else { other }
    }

    pub fn visible_actions(self) -> Vec<String> {
        let slice: &[&str] = match self {
            Self::None => &[],
            Self::Viewer => &["read"],
            Self::Editor => &["read", "edit", "add", "move", "reorder"],
            Self::Admin => &[
                "read", "edit", "add", "move", "reorder", "share", "override", "private", "archive",
            ],
        };
        slice.iter().map(|s| (*s).to_owned()).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThingKindDef {
    pub id: String,
    pub title: String,
    pub description: String,
    pub icon: String,
    pub fields: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingEntry {
    pub value: String,
    pub disabled: bool,
    pub locked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThingObject {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub parent_id: Option<String>,
    pub order_index: usize,
    pub owner_id: String,
    pub is_private: bool,
    pub archived: bool,
    pub private_note: String,
    pub settings: BTreeMap<String, SettingEntry>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRecord {
    pub id: String,
    pub name: String,
    pub member_ids: BTreeSet<String>,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberRecord {
    pub person_id: String,
    pub name: String,
    pub role: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum GrantTarget {
    Person { id: String },
    Group { id: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleGrantRecord {
    pub object_id: String,
    pub target: GrantTarget,
    pub role: ShareRole,
    pub granted_by: String,
    pub updated_at_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessRequestStatus {
    Pending,
    Approved,
    Denied,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessRequestRecord {
    pub id: String,
    pub object_id: String,
    pub requester_id: String,
    pub requester_name: String,
    pub requested_role: ShareRole,
    pub note: String,
    pub status: AccessRequestStatus,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareInviteRecord {
    pub invite_id: String,
    pub object_id: String,
    pub role: ShareRole,
    pub url: String,
    pub expires_at_ms: u64,
    pub created_by: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginOfferRecord {
    pub id: String,
    pub title: String,
    pub description: String,
    pub opt_in: bool,
    pub enabled: bool,
    pub available: bool,
    pub activation_unit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElevationStatus {
    pub active: bool,
    pub expires_at_ms: Option<u64>,
    pub remaining_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveSettingView {
    pub key: String,
    pub value: String,
    pub source_object_id: String,
    pub inherited: bool,
    pub overridden: bool,
    pub disabled: bool,
    pub locked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectSummaryView {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub parent_id: Option<String>,
    pub order_index: usize,
    pub owner_id: String,
    pub is_private: bool,
    pub archived: bool,
    pub effective_role: ShareRole,
    pub visible_actions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectDetailView {
    pub object: ObjectSummaryView,
    pub private_note: String,
    pub effective_settings: Vec<EffectiveSettingView>,
    pub access_version: u64,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareStateView {
    pub object: ObjectSummaryView,
    pub private_note: String,
    pub effective_role: ShareRole,
    pub visible_actions: Vec<String>,
    pub effective_settings: Vec<EffectiveSettingView>,
    pub grants: Vec<RoleGrantRecord>,
    pub groups: Vec<GroupRecord>,
    pub members: Vec<MemberRecord>,
    pub requests: Vec<AccessRequestRecord>,
    pub invites: Vec<ShareInviteRecord>,
    pub access_version: u64,
    pub revision: u64,
    pub elevation: ElevationStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThingsSnapshotView {
    pub me: MemberRecord,
    pub elevation: ElevationStatus,
    pub kinds: Vec<ThingKindDef>,
    pub objects: Vec<ObjectSummaryView>,
    pub groups: Vec<GroupRecord>,
    pub members: Vec<MemberRecord>,
    pub offers: Vec<PluginOfferRecord>,
    pub access_version: u64,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddObjectInput<'a> {
    pub name: &'a str,
    pub kind: &'a str,
    pub parent_id: Option<&'a str>,
    pub is_private: bool,
    pub private_note: Option<&'a str>,
    pub expected_access_version: Option<u64>,
    pub now_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateObjectInput<'a> {
    pub object_id: &'a str,
    pub name: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub private_note: Option<&'a str>,
    pub expected_access_version: Option<u64>,
    pub now_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingOverrideInput<'a> {
    pub object_id: &'a str,
    pub key: &'a str,
    pub value: &'a str,
    pub disabled: bool,
    pub locked: bool,
    pub expected_access_version: Option<u64>,
    pub now_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThingsAdminError {
    InvalidInput(String),
    NotFound(String),
    Forbidden(String),
    ElevationRequired(String),
    DuplicateName(String),
    StaleDialogCommit { expected: u64, current: u64 },
    CycleDetected(String),
    ConfirmationRequired(String),
    Internal(String),
}

impl ThingsAdminError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::InvalidInput(_) | Self::CycleDetected(_) | Self::ConfirmationRequired(_) => 400,
            Self::Forbidden(_) | Self::ElevationRequired(_) => 403,
            Self::NotFound(_) => 404,
            Self::DuplicateName(_) | Self::StaleDialogCommit { .. } => 409,
            Self::Internal(_) => 500,
        }
    }

    pub fn code_str(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "invalid_input",
            Self::NotFound(_) => "not_found",
            Self::Forbidden(_) => "forbidden",
            Self::ElevationRequired(_) => "elevation_required",
            Self::DuplicateName(_) => "duplicate_name",
            Self::StaleDialogCommit { .. } => "stale_dialog_commit",
            Self::CycleDetected(_) => "cycle_detected",
            Self::ConfirmationRequired(_) => "confirmation_required",
            Self::Internal(_) => "internal_error",
        }
    }
}

impl fmt::Display for ThingsAdminError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(m)
            | Self::NotFound(m)
            | Self::Forbidden(m)
            | Self::ElevationRequired(m)
            | Self::DuplicateName(m)
            | Self::CycleDetected(m)
            | Self::ConfirmationRequired(m)
            | Self::Internal(m) => f.write_str(m),
            Self::StaleDialogCommit { expected, current } => {
                write!(
                    f,
                    "stale dialog commit: expected access version {expected}, current is {current}"
                )
            }
        }
    }
}

impl std::error::Error for ThingsAdminError {}

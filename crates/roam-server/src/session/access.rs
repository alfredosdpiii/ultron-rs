//! Real `SessionAccess` evaluation for views, sign-in handoffs, subscriptions, submits, and apply.

use super::storage::SessionStorage;
use super::types::{SessionAccessAction, SessionAccessDecision, SessionRecord, SessionStatus, SessionWorkspaceError};
use crate::identity::{AuthSession, PersonRole};
use crate::things_admin::{ShareRole, ThingsAdminStore};

fn role_rank(role: ShareRole) -> u8 {
    match role {
        ShareRole::None => 0,
        ShareRole::Viewer => 1,
        ShareRole::Editor => 2,
        ShareRole::Admin => 3,
    }
}

fn required_role_for(status: SessionStatus, action: SessionAccessAction) -> Result<ShareRole, &'static str> {
    match status {
        SessionStatus::Removed => Err("session has been removed"),
        SessionStatus::Archived => match action {
            SessionAccessAction::View => Ok(ShareRole::Viewer),
            SessionAccessAction::Restore => Ok(ShareRole::Editor),
            SessionAccessAction::Remove => Ok(ShareRole::Admin),
            _ => Err("archived session does not allow live worker or write operations"),
        },
        SessionStatus::Active => match action {
            SessionAccessAction::View | SessionAccessAction::Subscribe => Ok(ShareRole::Viewer),
            SessionAccessAction::Submit
            | SessionAccessAction::Configure
            | SessionAccessAction::Rename
            | SessionAccessAction::Archive
            | SessionAccessAction::Restore => Ok(ShareRole::Editor),
            SessionAccessAction::MovePrivate | SessionAccessAction::Remove | SessionAccessAction::Apply => {
                Ok(ShareRole::Admin)
            }
        },
    }
}

pub struct SessionAccessEvaluator;

impl SessionAccessEvaluator {
    pub fn effective_role(
        storage: &SessionStorage,
        things_admin: &ThingsAdminStore,
        session: &SessionRecord,
        auth: &AuthSession,
    ) -> Result<ShareRole, SessionWorkspaceError> {
        if session.status == SessionStatus::Removed {
            return Ok(ShareRole::None);
        }
        let person_id = auth.person_id.as_str();
        if session.owner_id == person_id {
            return Ok(ShareRole::Admin);
        }
        if let Some(explicit) = storage.get_access_grant(&session.id, person_id)? {
            return Ok(explicit);
        }
        if session.placement.is_private {
            return Ok(ShareRole::None);
        }
        if let Ok(detail) = things_admin.object_detail(auth, &session.thing_id) {
            return Ok(detail.object.effective_role);
        }
        if let Ok(detail) = things_admin.object_detail(auth, &session.placement.workspace_id) {
            return Ok(detail.object.effective_role);
        }
        Ok(match auth.role {
            PersonRole::Owner => ShareRole::Admin,
            PersonRole::Member => ShareRole::Editor,
            PersonRole::Viewer => ShareRole::Viewer,
        })
    }

    pub fn evaluate(
        storage: &SessionStorage,
        things_admin: &ThingsAdminStore,
        session: &SessionRecord,
        auth: &AuthSession,
        action: SessionAccessAction,
    ) -> Result<SessionAccessDecision, SessionWorkspaceError> {
        let role = Self::effective_role(storage, things_admin, session, auth)?;
        let (allowed, reason) = match required_role_for(session.status, action) {
            Err(msg) => (false, msg.to_owned()),
            Ok(min_role) if role_rank(role) >= role_rank(min_role) => (true, "access granted".to_owned()),
            Ok(_) => (false, "caller lacks required SessionAccess role".to_owned()),
        };
        Ok(SessionAccessDecision {
            allowed,
            role,
            session_id: session.id.clone(),
            person_id: auth.person_id.clone(),
            action,
            reason,
            access_version: session.access_version,
        })
    }

    pub fn require(
        storage: &SessionStorage,
        things_admin: &ThingsAdminStore,
        session: &SessionRecord,
        auth: &AuthSession,
        action: SessionAccessAction,
    ) -> Result<SessionAccessDecision, SessionWorkspaceError> {
        let decision = Self::evaluate(storage, things_admin, session, auth, action)?;
        if decision.allowed {
            Ok(decision)
        } else {
            Err(SessionWorkspaceError::Forbidden(decision.reason))
        }
    }
}

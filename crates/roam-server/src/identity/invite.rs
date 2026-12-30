//! `InviteToken` minting (owner-only) and atomic race-safe redemption.

use crate::identity::store::{
    AuthSession, IdentityError, IdentityPerson, IdentityStore, IssuedSignIn, PersonRole, from_i64, mint_sign_in_in_tx,
    query_person_tx, to_i64,
};
use crate::identity::{
    DEFAULT_INVITE_TTL_MS, generate_bearer_token, generate_prefixed_id, token_sha256_hex, verify_token_digest,
};
use crate::origin::SharedHostPolicy;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InviteScope {
    Owner,
    Member,
    Viewer,
}

impl InviteScope {
    pub fn as_role(self) -> PersonRole {
        match self {
            Self::Owner => PersonRole::Owner,
            Self::Member => PersonRole::Member,
            Self::Viewer => PersonRole::Viewer,
        }
    }

    pub fn as_str(self) -> &'static str {
        self.as_role().as_str()
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "owner" => Some(Self::Owner),
            "member" => Some(Self::Member),
            "viewer" => Some(Self::Viewer),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteToken {
    pub invite_id: String,
    pub issuer_person_id: String,
    pub granted_scope: InviteScope,
    pub token_sha256: String,
    pub max_uses: u32,
    pub uses: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_person_id: Option<String>,
    pub expires_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MintedInvite {
    pub invite_id: String,
    pub token: String,
    pub granted_scope: InviteScope,
    pub max_uses: u32,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MintedOwnerLink {
    pub link_id: String,
    pub token: String,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RedeemOutcome {
    SignedIn(IssuedSignIn),
    AlreadySpent,
    Expired,
}

impl IdentityStore {
    /// Mints an invite token. Only a live `Owner` principal may mint invites.
    pub fn mint_invite(
        &self,
        issuer: &AuthSession,
        granted_scope: InviteScope,
        max_uses: u32,
        ttl_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<MintedInvite, IdentityError> {
        if max_uses == 0 {
            return Err(IdentityError::InvalidInput("max_uses must be at least 1".to_owned()));
        }
        let conn = self.lock_conn()?;
        if query_person_tx(&conn, &issuer.person_id)?
            .ok_or(IdentityError::PersonNotFound)?
            .role
            != PersonRole::Owner
        {
            return Err(IdentityError::AccessDenied(
                "only an owner may mint invite tokens".to_owned(),
            ));
        }
        let raw_token = generate_bearer_token()?;
        let invite_id = generate_prefixed_id("inv_")?;
        let expires_at_ms = now_ms.saturating_add(ttl_ms.unwrap_or(DEFAULT_INVITE_TTL_MS));
        conn.execute(
            "INSERT INTO invites (
                invite_id, issuer_person_id, granted_scope, token_sha256,
                max_uses, uses, claimed_person_id, expires_at_ms, spent_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, 0, NULL, ?6, NULL)",
            params![
                invite_id,
                issuer.person_id,
                granted_scope.as_str(),
                token_sha256_hex(raw_token.as_str()),
                i64::from(max_uses),
                to_i64(expires_at_ms),
            ],
        )
        .map_err(|e| IdentityError::Storage(e.to_string()))?;

        Ok(MintedInvite {
            invite_id,
            token: raw_token.to_string(),
            granted_scope,
            max_uses,
            expires_at_ms,
        })
    }

    pub fn get_invite(&self, invite_id: &str) -> Result<Option<InviteToken>, IdentityError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT invite_id, issuer_person_id, granted_scope, token_sha256,
                    max_uses, uses, claimed_person_id, expires_at_ms, spent_at_ms
             FROM invites WHERE invite_id = ?1",
            params![invite_id],
            row_to_invite_token,
        )
        .optional()
        .map_err(|e| IdentityError::Storage(e.to_string()))
    }

    /// Race-safe atomic invite redemption. Two concurrent POSTs on a one-use invite converge so
    /// strictly ONE keeps its sign-in and any loser is refused with `InviteAlreadySpent`.
    pub fn redeem_invite(
        &self,
        raw_token: &str,
        person_name: Option<&str>,
        label: &str,
        now_ms: u64,
        _host_policy: Option<&SharedHostPolicy>,
    ) -> Result<IssuedSignIn, IdentityError> {
        if raw_token.is_empty() {
            return Err(IdentityError::InvalidToken);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| IdentityError::Storage(e.to_string()))?;

        let invite = load_and_verify_invite(&tx, raw_token, now_ms)?;
        let person = claim_invite_person(&tx, &invite, person_name, now_ms)?;
        let issued = mint_sign_in_in_tx(&tx, &person, label, "browser", None, now_ms)?;
        tx.commit().map_err(|e| IdentityError::Storage(e.to_string()))?;
        Ok(issued)
    }

    /// Redeems either an owner link or an invite token (tries owner link first, then invite).
    pub fn redeem_any(
        &self,
        raw_token: &str,
        person_name: Option<&str>,
        label: &str,
        now_ms: u64,
        host_policy: Option<&SharedHostPolicy>,
    ) -> Result<IssuedSignIn, IdentityError> {
        match self.redeem_owner_link(raw_token, label, now_ms) {
            Ok(issued) => Ok(issued),
            Err(IdentityError::InviteNotFound) => {
                self.redeem_invite(raw_token, person_name, label, now_ms, host_policy)
            }
            Err(err) => Err(err),
        }
    }
}

fn load_and_verify_invite(conn: &Connection, raw_token: &str, now_ms: u64) -> Result<InviteToken, IdentityError> {
    let found: Option<InviteToken> = conn
        .query_row(
            "SELECT invite_id, issuer_person_id, granted_scope, token_sha256,
                    max_uses, uses, claimed_person_id, expires_at_ms, spent_at_ms
             FROM invites WHERE token_sha256 = ?1",
            params![token_sha256_hex(raw_token)],
            row_to_invite_token,
        )
        .optional()
        .map_err(|e| IdentityError::Storage(e.to_string()))?;

    let invite = found.ok_or(IdentityError::InviteNotFound)?;
    if !verify_token_digest(raw_token, &invite.token_sha256) {
        return Err(IdentityError::InvalidToken);
    }
    if now_ms >= invite.expires_at_ms {
        return Err(IdentityError::Expired);
    }
    if invite.spent_at_ms.is_some() || invite.uses >= invite.max_uses {
        return Err(IdentityError::InviteAlreadySpent);
    }
    Ok(invite)
}

fn claim_invite_person(
    conn: &Connection,
    invite: &InviteToken,
    person_name: Option<&str>,
    now_ms: u64,
) -> Result<IdentityPerson, IdentityError> {
    let person_id = generate_prefixed_id("per_")?;
    let display_name = person_name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or("Invited Guest");
    let spent_rows = conn
        .execute(
            "UPDATE invites
             SET uses = uses + 1,
                 claimed_person_id = COALESCE(claimed_person_id, ?1),
                 spent_at_ms = CASE WHEN uses + 1 >= max_uses THEN ?2 ELSE spent_at_ms END
             WHERE invite_id = ?3 AND uses < max_uses AND spent_at_ms IS NULL AND expires_at_ms > ?2",
            params![person_id, to_i64(now_ms), invite.invite_id],
        )
        .map_err(|e| IdentityError::Storage(e.to_string()))?;
    if spent_rows == 0 {
        return Err(IdentityError::InviteAlreadySpent);
    }

    let role = invite.granted_scope.as_role();
    conn.execute(
        "INSERT INTO people (person_id, name, role, created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?4)",
        params![person_id, display_name, role.as_str(), to_i64(now_ms)],
    )
    .map_err(|e| IdentityError::Storage(e.to_string()))?;

    Ok(IdentityPerson {
        person_id,
        name: display_name.to_owned(),
        role,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    })
}

fn row_to_invite_token(row: &rusqlite::Row<'_>) -> rusqlite::Result<InviteToken> {
    let scope_str: String = row.get(2)?;
    let granted_scope = InviteScope::parse(&scope_str).unwrap_or(InviteScope::Viewer);
    let max_uses_i: i64 = row.get(4)?;
    let uses_i: i64 = row.get(5)?;
    let spent_i: Option<i64> = row.get(8)?;
    Ok(InviteToken {
        invite_id: row.get(0)?,
        issuer_person_id: row.get(1)?,
        granted_scope,
        token_sha256: row.get(3)?,
        max_uses: u32::try_from(max_uses_i).unwrap_or(1),
        uses: u32::try_from(uses_i).unwrap_or(0),
        claimed_person_id: row.get(6)?,
        expires_at_ms: from_i64(row.get(7)?),
        spent_at_ms: spent_i.map(from_i64),
    })
}

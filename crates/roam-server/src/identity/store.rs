//! SQLite-backed `IdentityStore` for live `people`, token-only `sign_ins`, short-lived `url_tokens`,
//! single-use `owner_links`, and race-safe `invites`.

use crate::identity::{
    OWNER_LINK_TTL_MS, SIGN_IN_IDLE_MS, SIGN_IN_TOUCH_MS, URL_TOKEN_DAY_MS, URL_TOKEN_HOUR_MS, URL_TOKEN_ONCE_MS,
    generate_bearer_token, generate_prefixed_id, token_sha256_hex, verify_token_digest, wall_now_ms,
};
use crate::origin::SharedHostPolicy;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

const SCHEMA_SQL: &str = "
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS people (
    person_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    role TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS sign_ins (
    sign_in_id TEXT PRIMARY KEY,
    person_id TEXT NOT NULL,
    token_sha256 TEXT NOT NULL UNIQUE,
    created_at_ms INTEGER NOT NULL,
    last_used_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    revoked_at_ms INTEGER,
    relayed_provider TEXT,
    relayed_subject TEXT,
    label TEXT NOT NULL,
    kind TEXT NOT NULL,
    FOREIGN KEY(person_id) REFERENCES people(person_id)
);

CREATE INDEX IF NOT EXISTS idx_sign_ins_person ON sign_ins(person_id);

CREATE TABLE IF NOT EXISTS url_tokens (
    token_sha256 TEXT PRIMARY KEY,
    sign_in_id TEXT NOT NULL,
    lasts TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    used_at_ms INTEGER,
    FOREIGN KEY(sign_in_id) REFERENCES sign_ins(sign_in_id)
);

CREATE TABLE IF NOT EXISTS owner_links (
    link_id TEXT PRIMARY KEY,
    token_sha256 TEXT NOT NULL UNIQUE,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    used_at_ms INTEGER
);

CREATE TABLE IF NOT EXISTS invites (
    invite_id TEXT PRIMARY KEY,
    issuer_person_id TEXT NOT NULL,
    granted_scope TEXT NOT NULL,
    token_sha256 TEXT NOT NULL UNIQUE,
    max_uses INTEGER NOT NULL,
    uses INTEGER NOT NULL,
    claimed_person_id TEXT,
    expires_at_ms INTEGER NOT NULL,
    spent_at_ms INTEGER,
    FOREIGN KEY(issuer_person_id) REFERENCES people(person_id)
);
";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PersonRole {
    Owner,
    Member,
    Viewer,
}

impl PersonRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UrlTokenLasts {
    Once,
    Hour,
    Day,
}

impl UrlTokenLasts {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Hour => "hour",
            Self::Day => "day",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "once" => Some(Self::Once),
            "hour" => Some(Self::Hour),
            "day" => Some(Self::Day),
            _ => None,
        }
    }

    pub fn ttl_ms(self) -> u64 {
        match self {
            Self::Once => URL_TOKEN_ONCE_MS,
            Self::Hour => URL_TOKEN_HOUR_MS,
            Self::Day => URL_TOKEN_DAY_MS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityPerson {
    pub person_id: String,
    pub name: String,
    pub role: PersonRole,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInRecord {
    pub sign_in_id: String,
    pub person_id: String,
    pub person_name: String,
    pub role: PersonRole,
    pub token_sha256: String,
    pub created_at_ms: u64,
    pub last_used_at_ms: u64,
    pub expires_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relayed_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relayed_subject: Option<String>,
}

/// Authenticated live session resolved from a bearer or URL token (always bound to live person).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSession {
    pub sign_in_id: String,
    pub person_id: String,
    pub person_name: String,
    pub role: PersonRole,
    pub expires_at_ms: u64,
}

/// Returned once when a sign-in is issued; the plaintext `token` is never stored by the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssuedSignIn {
    pub token: String,
    pub session: AuthSession,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentityError {
    Storage(String),
    Entropy(String),
    InvalidToken,
    Expired,
    Revoked,
    AccessDenied(String),
    InviteAlreadySpent,
    InviteNotFound,
    PersonNotFound,
    InvalidInput(String),
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(msg) => write!(f, "identity storage error: {msg}"),
            Self::Entropy(msg) => write!(f, "entropy error: {msg}"),
            Self::InvalidToken => f.write_str("invalid authentication token"),
            Self::Expired => f.write_str("authentication token expired"),
            Self::Revoked => f.write_str("sign-in revoked"),
            Self::AccessDenied(msg) => write!(f, "access denied: {msg}"),
            Self::InviteAlreadySpent => f.write_str("invite or link has already been redeemed"),
            Self::InviteNotFound => f.write_str("invite or link not found"),
            Self::PersonNotFound => f.write_str("person not found"),
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
        }
    }
}

impl std::error::Error for IdentityError {}

pub(crate) struct NewSignInRow<'a> {
    pub sign_in_id: &'a str,
    pub person_id: &'a str,
    pub token_sha256: &'a str,
    pub now_ms: u64,
    pub expires_at_ms: u64,
    pub relayed: Option<(&'a str, &'a str)>,
    pub label: &'a str,
    pub kind: &'a str,
}

pub struct IdentityStore {
    conn: Mutex<Connection>,
}

impl IdentityStore {
    pub fn open_in_memory() -> Result<Self, IdentityError> {
        let conn = Connection::open_in_memory().map_err(|e| IdentityError::Storage(e.to_string()))?;
        Self::init(conn)
    }

    pub fn open_path(path: &Path) -> Result<Self, IdentityError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| IdentityError::Storage(e.to_string()))?;
        }
        let conn = Connection::open(path).map_err(|e| IdentityError::Storage(e.to_string()))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| IdentityError::Storage(e.to_string()))?;
        conn.pragma_update(None, "busy_timeout", 5_000_i64)
            .map_err(|e| IdentityError::Storage(e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, IdentityError> {
        conn.execute_batch(SCHEMA_SQL)
            .map_err(|e| IdentityError::Storage(e.to_string()))?;
        let store = Self { conn: Mutex::new(conn) };
        let _ = store.ensure_owner("Owner", wall_now_ms())?;
        Ok(store)
    }

    pub(crate) fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, IdentityError> {
        self.conn
            .lock()
            .map_err(|_| IdentityError::Storage("identity database lock poisoned".to_owned()))
    }

    /// Bootstraps the owner person record if none exists yet.
    pub fn ensure_owner(&self, default_name: &str, now_ms: u64) -> Result<IdentityPerson, IdentityError> {
        let conn = self.lock_conn()?;
        if let Some(existing) = query_owner_tx(&conn)? {
            return Ok(existing);
        }
        let person_id = generate_prefixed_id("per_")?;
        let now_i = to_i64(now_ms);
        conn.execute(
            "INSERT INTO people (person_id, name, role, created_at_ms, updated_at_ms) VALUES (?1, ?2, 'owner', ?3, ?3)",
            params![person_id, default_name, now_i],
        )
        .map_err(|e| IdentityError::Storage(e.to_string()))?;
        Ok(IdentityPerson {
            person_id,
            name: default_name.to_owned(),
            role: PersonRole::Owner,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
    }

    pub fn owner(&self) -> Result<IdentityPerson, IdentityError> {
        let conn = self.lock_conn()?;
        query_owner_tx(&conn)?.ok_or(IdentityError::PersonNotFound)
    }

    pub fn create_person(&self, name: &str, role: PersonRole, now_ms: u64) -> Result<IdentityPerson, IdentityError> {
        let display_name = if name.trim().is_empty() { "Guest" } else { name.trim() };
        let person_id = generate_prefixed_id("per_")?;
        let conn = self.lock_conn()?;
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

    pub fn get_person(&self, person_id: &str) -> Result<IdentityPerson, IdentityError> {
        let conn = self.lock_conn()?;
        query_person_tx(&conn, person_id)?.ok_or(IdentityError::PersonNotFound)
    }

    /// Renames a person in-place; all active sign-ins immediately observe the new name.
    pub fn rename_person(&self, person_id: &str, new_name: &str, now_ms: u64) -> Result<IdentityPerson, IdentityError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(IdentityError::InvalidInput("person name cannot be empty".to_owned()));
        }
        let conn = self.lock_conn()?;
        let changed = conn
            .execute(
                "UPDATE people SET name = ?1, updated_at_ms = ?2 WHERE person_id = ?3",
                params![trimmed, to_i64(now_ms), person_id],
            )
            .map_err(|e| IdentityError::Storage(e.to_string()))?;
        if changed == 0 {
            return Err(IdentityError::PersonNotFound);
        }
        query_person_tx(&conn, person_id)?.ok_or(IdentityError::PersonNotFound)
    }

    /// Updates a person's role in-place (e.g. role downgrade); active sign-ins observe it live.
    pub fn set_person_role(
        &self,
        person_id: &str,
        role: PersonRole,
        now_ms: u64,
    ) -> Result<IdentityPerson, IdentityError> {
        let conn = self.lock_conn()?;
        let changed = conn
            .execute(
                "UPDATE people SET role = ?1, updated_at_ms = ?2 WHERE person_id = ?3",
                params![role.as_str(), to_i64(now_ms), person_id],
            )
            .map_err(|e| IdentityError::Storage(e.to_string()))?;
        if changed == 0 {
            return Err(IdentityError::PersonNotFound);
        }
        query_person_tx(&conn, person_id)?.ok_or(IdentityError::PersonNotFound)
    }

    /// Issues a new bearer sign-in bound to `person_id`. Only the SHA-256 hex digest is persisted.
    pub fn issue_sign_in(
        &self,
        person_id: &str,
        label: &str,
        kind: &str,
        relayed: Option<(&str, &str)>,
        now_ms: u64,
    ) -> Result<IssuedSignIn, IdentityError> {
        let conn = self.lock_conn()?;
        let person = query_person_tx(&conn, person_id)?.ok_or(IdentityError::PersonNotFound)?;
        mint_sign_in_in_tx(&conn, &person, label, kind, relayed, now_ms)
    }

    /// Authenticates a bearer token in constant time, binding to the live `people` row.
    pub fn authenticate_bearer(
        &self,
        raw_token: &str,
        relayed: Option<(&str, &str)>,
        now_ms: u64,
    ) -> Result<AuthSession, IdentityError> {
        if raw_token.is_empty() {
            return Err(IdentityError::InvalidToken);
        }
        let conn = self.lock_conn()?;
        let record =
            query_sign_in_by_digest(&conn, &token_sha256_hex(raw_token))?.ok_or(IdentityError::InvalidToken)?;
        validate_bearer_record(&record, raw_token, relayed, now_ms)?;

        let mut next_expires = record.expires_at_ms;
        if now_ms.saturating_sub(record.last_used_at_ms) >= SIGN_IN_TOUCH_MS {
            next_expires = now_ms.saturating_add(SIGN_IN_IDLE_MS);
            let _ = conn.execute(
                "UPDATE sign_ins SET last_used_at_ms = ?1, expires_at_ms = ?2 WHERE sign_in_id = ?3",
                params![to_i64(now_ms), to_i64(next_expires), record.sign_in_id],
            );
        }
        Ok(AuthSession {
            sign_in_id: record.sign_in_id,
            person_id: record.person_id,
            person_name: record.person_name,
            role: record.role,
            expires_at_ms: next_expires,
        })
    }

    /// Issues a short-lived URL navigation or ranged-media token bound to an active sign-in.
    pub fn issue_url_token(
        &self,
        sign_in_id: &str,
        lasts: UrlTokenLasts,
        now_ms: u64,
    ) -> Result<(String, u64), IdentityError> {
        let conn = self.lock_conn()?;
        ensure_sign_in_unrevoked(&conn, sign_in_id)?;
        let raw_token = generate_bearer_token()?;
        let expires_at_ms = now_ms.saturating_add(lasts.ttl_ms());
        conn.execute(
            "INSERT INTO url_tokens (token_sha256, sign_in_id, lasts, expires_at_ms, used_at_ms)
             VALUES (?1, ?2, ?3, ?4, NULL)",
            params![
                token_sha256_hex(raw_token.as_str()),
                sign_in_id,
                lasts.as_str(),
                to_i64(expires_at_ms),
            ],
        )
        .map_err(|e| IdentityError::Storage(e.to_string()))?;
        Ok((raw_token.to_string(), expires_at_ms))
    }

    /// Authenticates a URL navigation/media token. `Once` tokens are atomically spent on first use.
    pub fn authenticate_url_token(&self, raw_token: &str, now_ms: u64) -> Result<AuthSession, IdentityError> {
        if raw_token.is_empty() {
            return Err(IdentityError::InvalidToken);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(|e| IdentityError::Storage(e.to_string()))?;
        let sign_in_id = consume_url_token_in_tx(&tx, raw_token, now_ms)?;
        let record = query_sign_in_by_id(&tx, &sign_in_id)?.ok_or(IdentityError::InvalidToken)?;
        if record.revoked_at_ms.is_some() {
            return Err(IdentityError::Revoked);
        }
        if now_ms >= record.expires_at_ms {
            return Err(IdentityError::Expired);
        }
        tx.commit().map_err(|e| IdentityError::Storage(e.to_string()))?;
        Ok(AuthSession {
            sign_in_id: record.sign_in_id,
            person_id: record.person_id,
            person_name: record.person_name,
            role: record.role,
            expires_at_ms: record.expires_at_ms,
        })
    }

    /// Revokes `sign_in_id`: marks row revoked in SQLite FIRST, then closes ONLY that sign-in's WS links.
    pub fn revoke_sign_in(
        &self,
        sign_in_id: &str,
        now_ms: u64,
        host_policy: Option<&SharedHostPolicy>,
    ) -> Result<usize, IdentityError> {
        {
            let conn = self.lock_conn()?;
            conn.execute(
                "UPDATE sign_ins SET revoked_at_ms = COALESCE(revoked_at_ms, ?1) WHERE sign_in_id = ?2",
                params![to_i64(now_ms), sign_in_id],
            )
            .map_err(|e| IdentityError::Storage(e.to_string()))?;
        }
        Ok(host_policy.map_or(0, |policy| policy.revoke_sign_in(sign_in_id)))
    }

    pub fn is_sign_in_active(&self, sign_in_id: &str, now_ms: u64) -> Result<bool, IdentityError> {
        let conn = self.lock_conn()?;
        let row: Option<(Option<i64>, i64)> = conn
            .query_row(
                "SELECT revoked_at_ms, expires_at_ms FROM sign_ins WHERE sign_in_id = ?1",
                params![sign_in_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| IdentityError::Storage(e.to_string()))?;
        Ok(matches!(row, Some((None, exp)) if now_ms < from_i64(exp)))
    }

    pub fn get_sign_in_record(&self, sign_in_id: &str) -> Result<Option<SignInRecord>, IdentityError> {
        let conn = self.lock_conn()?;
        query_sign_in_by_id(&conn, sign_in_id)
    }

    /// Mints a fresh single-use 10-minute owner link, invalidating any prior unused owner links.
    pub fn mint_owner_link(&self, now_ms: u64) -> Result<(String, String, u64), IdentityError> {
        let raw_token = generate_bearer_token()?;
        let link_id = generate_prefixed_id("own_")?;
        let expires_at_ms = now_ms.saturating_add(OWNER_LINK_TTL_MS);

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(|e| IdentityError::Storage(e.to_string()))?;
        tx.execute(
            "UPDATE owner_links SET used_at_ms = ?1 WHERE used_at_ms IS NULL",
            params![to_i64(now_ms)],
        )
        .map_err(|e| IdentityError::Storage(e.to_string()))?;
        tx.execute(
            "INSERT INTO owner_links (link_id, token_sha256, created_at_ms, expires_at_ms, used_at_ms)
             VALUES (?1, ?2, ?3, ?4, NULL)",
            params![
                link_id,
                token_sha256_hex(raw_token.as_str()),
                to_i64(now_ms),
                to_i64(expires_at_ms),
            ],
        )
        .map_err(|e| IdentityError::Storage(e.to_string()))?;
        tx.commit().map_err(|e| IdentityError::Storage(e.to_string()))?;
        Ok((link_id, raw_token.to_string(), expires_at_ms))
    }

    /// Atomically spends a single-use owner link and issues a bearer sign-in bound to the live owner.
    pub fn redeem_owner_link(&self, raw_token: &str, label: &str, now_ms: u64) -> Result<IssuedSignIn, IdentityError> {
        if raw_token.is_empty() {
            return Err(IdentityError::InvalidToken);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| IdentityError::Storage(e.to_string()))?;
        spend_owner_link_in_tx(&tx, raw_token, now_ms)?;
        let owner = query_owner_tx(&tx)?.ok_or(IdentityError::PersonNotFound)?;
        let issued = mint_sign_in_in_tx(&tx, &owner, label, "browser", None, now_ms)?;
        tx.commit().map_err(|e| IdentityError::Storage(e.to_string()))?;
        Ok(issued)
    }

    /// Counts all non-revoked sign-ins (useful for invariant checks and tests).
    pub fn active_sign_in_count(&self) -> Result<usize, IdentityError> {
        let conn = self.lock_conn()?;
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM sign_ins WHERE revoked_at_ms IS NULL", [], |r| {
                r.get(0)
            })
            .map_err(|e| IdentityError::Storage(e.to_string()))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }
}

pub(crate) fn insert_sign_in_row(conn: &Connection, row: &NewSignInRow<'_>) -> Result<(), IdentityError> {
    let (provider, subject) = match row.relayed {
        Some((p, s)) => (Some(p), Some(s)),
        None => (None, None),
    };
    conn.execute(
        "INSERT INTO sign_ins (
            sign_in_id, person_id, token_sha256, created_at_ms, last_used_at_ms, expires_at_ms,
            revoked_at_ms, relayed_provider, relayed_subject, label, kind
        ) VALUES (?1, ?2, ?3, ?4, ?4, ?5, NULL, ?6, ?7, ?8, ?9)",
        params![
            row.sign_in_id,
            row.person_id,
            row.token_sha256,
            to_i64(row.now_ms),
            to_i64(row.expires_at_ms),
            provider,
            subject,
            row.label,
            row.kind,
        ],
    )
    .map_err(|e| IdentityError::Storage(e.to_string()))?;
    Ok(())
}

pub(crate) fn mint_sign_in_in_tx(
    conn: &Connection,
    person: &IdentityPerson,
    label: &str,
    kind: &str,
    relayed: Option<(&str, &str)>,
    now_ms: u64,
) -> Result<IssuedSignIn, IdentityError> {
    let raw_token = generate_bearer_token()?;
    let sign_in_id = generate_prefixed_id("si_")?;
    let expires_at_ms = now_ms.saturating_add(SIGN_IN_IDLE_MS);
    insert_sign_in_row(
        conn,
        &NewSignInRow {
            sign_in_id: &sign_in_id,
            person_id: &person.person_id,
            token_sha256: &token_sha256_hex(raw_token.as_str()),
            now_ms,
            expires_at_ms,
            relayed,
            label,
            kind,
        },
    )?;
    Ok(IssuedSignIn {
        token: raw_token.to_string(),
        session: AuthSession {
            sign_in_id,
            person_id: person.person_id.clone(),
            person_name: person.name.clone(),
            role: person.role,
            expires_at_ms,
        },
    })
}

fn validate_bearer_record(
    record: &SignInRecord,
    raw_token: &str,
    relayed: Option<(&str, &str)>,
    now_ms: u64,
) -> Result<(), IdentityError> {
    if !verify_token_digest(raw_token, &record.token_sha256) {
        return Err(IdentityError::InvalidToken);
    }
    if record.revoked_at_ms.is_some() {
        return Err(IdentityError::Revoked);
    }
    let effective_expiry = record
        .expires_at_ms
        .min(record.last_used_at_ms.saturating_add(SIGN_IN_IDLE_MS));
    if now_ms >= effective_expiry {
        return Err(IdentityError::Expired);
    }
    if let Some((provider, subject)) = relayed {
        let matches =
            record.relayed_provider.as_deref() == Some(provider) && record.relayed_subject.as_deref() == Some(subject);
        if !matches {
            return Err(IdentityError::AccessDenied(
                "bearer token does not match relayed identity".to_owned(),
            ));
        }
    }
    Ok(())
}

fn ensure_sign_in_unrevoked(conn: &Connection, sign_in_id: &str) -> Result<(), IdentityError> {
    let active: Option<Option<i64>> = conn
        .query_row(
            "SELECT revoked_at_ms FROM sign_ins WHERE sign_in_id = ?1",
            params![sign_in_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| IdentityError::Storage(e.to_string()))?;
    match active {
        None => Err(IdentityError::InvalidToken),
        Some(Some(_)) => Err(IdentityError::Revoked),
        Some(None) => Ok(()),
    }
}

struct UrlTokenRow {
    stored_hash: String,
    sign_in_id: String,
    lasts: UrlTokenLasts,
    expires_at_ms: u64,
    used_at_ms: Option<u64>,
}

struct OwnerLinkRow {
    link_id: String,
    stored_hash: String,
    expires_at_ms: u64,
    used_at_ms: Option<u64>,
}

fn consume_url_token_in_tx(conn: &Connection, raw_token: &str, now_ms: u64) -> Result<String, IdentityError> {
    let row = conn
        .query_row(
            "SELECT token_sha256, sign_in_id, lasts, expires_at_ms, used_at_ms
             FROM url_tokens WHERE token_sha256 = ?1",
            params![token_sha256_hex(raw_token)],
            |r| {
                let lasts_str: String = r.get(2)?;
                let used: Option<i64> = r.get(4)?;
                Ok(UrlTokenRow {
                    stored_hash: r.get(0)?,
                    sign_in_id: r.get(1)?,
                    lasts: UrlTokenLasts::parse(&lasts_str).unwrap_or(UrlTokenLasts::Once),
                    expires_at_ms: from_i64(r.get(3)?),
                    used_at_ms: used.map(from_i64),
                })
            },
        )
        .optional()
        .map_err(|e| IdentityError::Storage(e.to_string()))?
        .ok_or(IdentityError::InvalidToken)?;

    if !verify_token_digest(raw_token, &row.stored_hash) {
        return Err(IdentityError::InvalidToken);
    }
    if now_ms >= row.expires_at_ms {
        return Err(IdentityError::Expired);
    }
    if row.lasts == UrlTokenLasts::Once {
        if row.used_at_ms.is_some() {
            return Err(IdentityError::InviteAlreadySpent);
        }
        let updated = conn
            .execute(
                "UPDATE url_tokens SET used_at_ms = ?1 WHERE token_sha256 = ?2 AND used_at_ms IS NULL",
                params![to_i64(now_ms), row.stored_hash],
            )
            .map_err(|e| IdentityError::Storage(e.to_string()))?;
        if updated == 0 {
            return Err(IdentityError::InviteAlreadySpent);
        }
    }
    Ok(row.sign_in_id)
}

fn spend_owner_link_in_tx(conn: &Connection, raw_token: &str, now_ms: u64) -> Result<(), IdentityError> {
    let row = conn
        .query_row(
            "SELECT link_id, token_sha256, expires_at_ms, used_at_ms FROM owner_links WHERE token_sha256 = ?1",
            params![token_sha256_hex(raw_token)],
            |r| {
                let used: Option<i64> = r.get(3)?;
                Ok(OwnerLinkRow {
                    link_id: r.get(0)?,
                    stored_hash: r.get(1)?,
                    expires_at_ms: from_i64(r.get(2)?),
                    used_at_ms: used.map(from_i64),
                })
            },
        )
        .optional()
        .map_err(|e| IdentityError::Storage(e.to_string()))?
        .ok_or(IdentityError::InviteNotFound)?;

    if !verify_token_digest(raw_token, &row.stored_hash) {
        return Err(IdentityError::InvalidToken);
    }
    if row.used_at_ms.is_some() {
        return Err(IdentityError::InviteAlreadySpent);
    }
    if now_ms >= row.expires_at_ms {
        return Err(IdentityError::Expired);
    }
    let spent = conn
        .execute(
            "UPDATE owner_links SET used_at_ms = ?1 WHERE link_id = ?2 AND used_at_ms IS NULL AND expires_at_ms > ?1",
            params![to_i64(now_ms), row.link_id],
        )
        .map_err(|e| IdentityError::Storage(e.to_string()))?;
    if spent == 0 {
        return Err(IdentityError::InviteAlreadySpent);
    }
    Ok(())
}

pub(crate) fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

pub(crate) fn from_i64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

fn query_owner_tx(conn: &Connection) -> Result<Option<IdentityPerson>, IdentityError> {
    conn.query_row(
        "SELECT person_id, name, role, created_at_ms, updated_at_ms FROM people WHERE role = 'owner' ORDER BY created_at_ms ASC LIMIT 1",
        [],
        row_to_person_record,
    )
    .optional()
    .map_err(|e| IdentityError::Storage(e.to_string()))
}

pub(crate) fn query_person_tx(conn: &Connection, person_id: &str) -> Result<Option<IdentityPerson>, IdentityError> {
    conn.query_row(
        "SELECT person_id, name, role, created_at_ms, updated_at_ms FROM people WHERE person_id = ?1",
        params![person_id],
        row_to_person_record,
    )
    .optional()
    .map_err(|e| IdentityError::Storage(e.to_string()))
}

fn query_sign_in_by_digest(conn: &Connection, digest: &str) -> Result<Option<SignInRecord>, IdentityError> {
    conn.query_row(
        "SELECT s.sign_in_id, s.person_id, p.name, p.role, s.token_sha256,
                s.created_at_ms, s.last_used_at_ms, s.expires_at_ms, s.revoked_at_ms,
                s.relayed_provider, s.relayed_subject
         FROM sign_ins s
         JOIN people p ON p.person_id = s.person_id
         WHERE s.token_sha256 = ?1",
        params![digest],
        row_to_sign_in_record,
    )
    .optional()
    .map_err(|e| IdentityError::Storage(e.to_string()))
}

fn query_sign_in_by_id(conn: &Connection, sign_in_id: &str) -> Result<Option<SignInRecord>, IdentityError> {
    conn.query_row(
        "SELECT s.sign_in_id, s.person_id, p.name, p.role, s.token_sha256,
                s.created_at_ms, s.last_used_at_ms, s.expires_at_ms, s.revoked_at_ms,
                s.relayed_provider, s.relayed_subject
         FROM sign_ins s
         JOIN people p ON p.person_id = s.person_id
         WHERE s.sign_in_id = ?1",
        params![sign_in_id],
        row_to_sign_in_record,
    )
    .optional()
    .map_err(|e| IdentityError::Storage(e.to_string()))
}

fn row_to_person_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<IdentityPerson> {
    let role_str: String = row.get(2)?;
    let role = PersonRole::parse(&role_str).unwrap_or(PersonRole::Viewer);
    Ok(IdentityPerson {
        person_id: row.get(0)?,
        name: row.get(1)?,
        role,
        created_at_ms: from_i64(row.get(3)?),
        updated_at_ms: from_i64(row.get(4)?),
    })
}

fn row_to_sign_in_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<SignInRecord> {
    let role_str: String = row.get(3)?;
    let role = PersonRole::parse(&role_str).unwrap_or(PersonRole::Viewer);
    let revoked_i: Option<i64> = row.get(8)?;
    Ok(SignInRecord {
        sign_in_id: row.get(0)?,
        person_id: row.get(1)?,
        person_name: row.get(2)?,
        role,
        token_sha256: row.get(4)?,
        created_at_ms: from_i64(row.get(5)?),
        last_used_at_ms: from_i64(row.get(6)?),
        expires_at_ms: from_i64(row.get(7)?),
        revoked_at_ms: revoked_i.map(from_i64),
        relayed_provider: row.get(9)?,
        relayed_subject: row.get(10)?,
    })
}

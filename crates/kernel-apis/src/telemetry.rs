//! `telemetry.*` (`telemetry` of telemetry_api.py): this machine's stored sessions projected into the telemetry
//! store ([`telemetry::sync`]) and queried for repeated manual work, tool friction, timelines, cost and frozen
//! scopes ([`telemetry::query`]). Queries sync first unless `sync=False`, so they read every session saved so far.

use crate::util::Clock;
use crate::{ApiModule, Request};
use std::path::PathBuf;
use telemetry::query::{self, CostGroupBy, QueryFilter};
use ultron_json::{JsonEncode, JsonMap, JsonValue};
use ultron_sqlite::Connection;

const DEFAULT_LIMIT: usize = 50;
const DEFAULT_TIMELINE_LIMIT: usize = 200;
const DEFAULT_MIN_COUNT: i64 = 2;
/// `cwd="all"`: every project's sessions.
const ALL: &str = "all";

pub struct TelemetryModule {
    /// Where sessions are stored; every root is synced.
    roots: Vec<PathBuf>,
    /// The SQLite store, created on first use.
    db_path: PathBuf,
    /// This session's cwd, the default scope.
    cwd: String,
    now: Clock,
}

impl TelemetryModule {
    pub fn new(roots: Vec<PathBuf>, db_path: PathBuf, cwd: &str, now: Clock) -> Self {
        let mut unique: Vec<PathBuf> = Vec::new();
        for root in roots {
            if !unique.contains(&root) {
                unique.push(root);
            }
        }
        Self {
            roots: unique,
            db_path,
            cwd: cwd.into(),
            now,
        }
    }

    /// `cwd`: absent for this session's cwd, "all" for every cwd, else an absolute path.
    fn cwd(&self, payload: &JsonMap) -> Result<Option<String>, String> {
        match payload.get("cwd") {
            None | Some(JsonValue::Null) => Ok(Some(self.cwd.clone())),
            Some(JsonValue::String(cwd)) if cwd == ALL => Ok(None),
            Some(JsonValue::String(cwd)) if cwd.starts_with('/') => Ok(Some(cwd.clone())),
            _ => Err("telemetry cwd must be an absolute path or \"all\"".into()),
        }
    }

    fn since(&self, payload: &JsonMap) -> Result<Option<i64>, String> {
        match payload.get("days") {
            None | Some(JsonValue::Null) => Ok(None),
            Some(days) => match days.as_f64() {
                Some(days) if days > 0.0 => {
                    Ok(Some((self.now)() - (days * 86_400_000.0) as i64))
                }
                _ => Err("telemetry days must be a positive number".into()),
            },
        }
    }

    fn open(&self) -> Result<Connection, String> {
        telemetry::open(&self.db_path)
    }

    fn sync_into(
        &self,
        conn: &mut Connection,
        cwd: Option<&str>,
        since_ms: Option<i64>,
    ) -> Result<telemetry::SyncReport, String> {
        telemetry::sync(conn, &self.roots, cwd, since_ms, (self.now)())
    }

    /// The store, synced first (for `cwd` and `days` of the payload) unless `sync=False`.
    fn store(&self, payload: &JsonMap) -> Result<Connection, String> {
        let mut conn = self.open()?;
        if flag(payload, "sync", true)? {
            self.sync_into(
                &mut conn,
                self.cwd(payload)?.as_deref(),
                self.since(payload)?,
            )?;
        }
        Ok(conn)
    }

    fn filter(
        &self,
        payload: &JsonMap,
        limit: Option<usize>,
    ) -> Result<QueryFilter, String> {
        Ok(QueryFilter {
            search: text(payload, "search")?,
            tool: text(payload, "tool")?,
            kind: text(payload, "kind")?,
            status: text(payload, "status")?,
            failed_only: flag(payload, "failed", false)?,
            session_id: text(payload, "session_id")?,
            scope: text(payload, "scope")?,
            cwd: self.cwd(payload)?,
            since_ms: self.since(payload)?,
            limit,
        })
    }

    fn sync(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let mut conn = self.open()?;
        to_value(&self.sync_into(
            &mut conn,
            self.cwd(payload)?.as_deref(),
            self.since(payload)?,
        )?)
    }

    fn summary(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let conn = self.store(payload)?;
        to_value(&query::summary(&conn, &self.filter(payload, None)?)?)
    }

    fn sessions(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let conn = self.store(payload)?;
        let filter = self.filter(payload, Some(count(payload, "limit", DEFAULT_LIMIT)?))?;
        Ok(json!({"sessions": to_value(&query::sessions(&conn, &filter)?)?}))
    }

    fn actions(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let conn = self.store(payload)?;
        let filter = self.filter(payload, Some(count(payload, "limit", DEFAULT_LIMIT)?))?;
        Ok(json!({"actions": to_value(&query::actions(&conn, &filter)?)?}))
    }

    fn action(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let id = required(payload, "id")?;
        let conn = self.store(payload)?;
        Ok(json!({"action": to_value(&query::action(&conn, &id)?)?}))
    }

    fn timeline(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let session_id = required(payload, "session_id")?;
        let limit = count(payload, "limit", DEFAULT_TIMELINE_LIMIT)?;
        let conn = self.store(payload)?;
        Ok(
            json!({"actions": to_value(&query::timeline(&conn, &session_id, Some(limit))?)?}),
        )
    }

    fn patterns(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let min_count = count(payload, "min_count", DEFAULT_MIN_COUNT as usize)? as i64;
        let conn = self.store(payload)?;
        let filter = self.filter(payload, Some(count(payload, "limit", DEFAULT_LIMIT)?))?;
        Ok(json!({"patterns": to_value(&query::patterns(&conn, &filter, min_count)?)?}))
    }

    fn cost(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let by = match text(payload, "by")?.as_deref() {
            None | Some("model") => CostGroupBy::Model,
            Some("session") => CostGroupBy::Session,
            Some(_) => {
                return Err("telemetry.cost by must be \"model\" or \"session\"".into());
            }
        };
        let conn = self.store(payload)?;
        to_value(&query::cost(&conn, &self.filter(payload, None)?, by)?)
    }

    fn scope_freeze(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let name = required(payload, "name")?;
        let conn = self.store(payload)?;
        to_value(&query::scope_freeze(
            &conn,
            &name,
            self.cwd(payload)?.as_deref(),
            (self.now)(),
        )?)
    }

    fn scope_list(&self) -> Result<JsonValue, String> {
        let conn = self.open()?;
        let scopes = query::scope_list(&conn)?;
        Ok(json!({"scopes": to_value(&scopes)?}))
    }

    fn scope_show(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let name = required(payload, "name")?;
        let conn = self.open()?;
        let scope = query::scope_show(&conn, &name)?;
        Ok(json!({"scope": to_value(&scope)?}))
    }

    fn scope_delete(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let name = required(payload, "name")?;
        let conn = self.open()?;
        let deleted = query::scope_delete(&conn, &name)?;
        Ok(json!({"deleted": deleted}))
    }
}

fn to_value(value: &impl JsonEncode) -> Result<JsonValue, String> {
    Ok(value.to_json())
}

fn text(payload: &JsonMap, key: &str) -> Result<Option<String>, String> {
    match payload.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(text)) if !text.is_empty() => Ok(Some(text.clone())),
        _ => Err(format!("telemetry {key} must be a nonempty string")),
    }
}

fn required(payload: &JsonMap, key: &str) -> Result<String, String> {
    text(payload, key)?.ok_or_else(|| format!("telemetry {key} is required"))
}

fn flag(payload: &JsonMap, key: &str, default: bool) -> Result<bool, String> {
    match payload.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(JsonValue::Bool(yes)) => Ok(*yes),
        _ => Err(format!("telemetry {key} must be True or False")),
    }
}

/// A positive integer field, else `default`.
fn count(payload: &JsonMap, key: &str, default: usize) -> Result<usize, String> {
    match payload.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(value) => match value.as_u64() {
            Some(n) if n >= 1 => Ok(n as usize),
            _ => Err(format!("telemetry {key} must be an integer of at least 1")),
        },
    }
}

impl ApiModule for TelemetryModule {
    fn prefixes(&self) -> &[&str] {
        &["telemetry."]
    }

    fn handle(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        let payload = request.payload;
        if kernel::ops::find(request.kind).is_none() {
            return Err(kernel::ops::not_wired(request.kind));
        }
        kernel::ops::fields(request.kind, payload)?;
        match request.kind {
            "telemetry.sync" => self.sync(payload),
            "telemetry.summary" => self.summary(payload),
            "telemetry.sessions" => self.sessions(payload),
            "telemetry.actions" => self.actions(payload),
            "telemetry.action" => self.action(payload),
            "telemetry.timeline" => self.timeline(payload),
            "telemetry.patterns" => self.patterns(payload),
            "telemetry.cost" => self.cost(payload),
            "telemetry.scope_freeze" => self.scope_freeze(payload),
            "telemetry.scope_list" => self.scope_list(),
            "telemetry.scope_show" => self.scope_show(payload),
            "telemetry.scope_delete" => self.scope_delete(payload),
            other => Err(kernel::ops::not_wired(other)),
        }
    }
}

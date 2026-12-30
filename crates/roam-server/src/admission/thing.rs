use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::AccessDecision;
use roam_core::wire::{
    CauseKind, ChordError, ChordErrorCode, ChordErrorReason, FailureCause, HoldPayload, PartLimits, WireError,
};
use roam_core::world::{Caller, ElevationRecord, Party, WorldError};
use roam_data::link::compression::{Compression, RawDeflateCompression, open_part_json};
use roam_data::reactor::{AdmissionHook, ChordReactor, ContractDeclaration, GrantDecision, MemberSpec};
use roam_data::things::{ElevationCommit, GrantElevationArgs, RoleCommit, SetRoleArgs, ThingsWorld};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThingMutationSync {
    pub revoked_holds: usize,
    pub closed_session_private: bool,
}

/// Admits reads, writes, and live Chord subscriptions against `ThingsWorld`, enforcing revoke-before-publish.
#[derive(Clone)]
pub struct ThingAdmission {
    world: Arc<ThingsWorld>,
    reactor: Arc<ChordReactor>,
}

impl ThingAdmission {
    pub fn new(world: Arc<ThingsWorld>, reactor: Arc<ChordReactor>) -> Self {
        Self { world, reactor }
    }

    pub fn world(&self) -> &Arc<ThingsWorld> {
        &self.world
    }

    pub fn reactor(&self) -> &Arc<ChordReactor> {
        &self.reactor
    }

    pub fn admit_read(
        &self,
        caller: &Caller,
        workspace: &WorkspaceId,
        thing: &ThingId,
        required_tick: &str,
    ) -> AccessDecision {
        self.world
            .evaluate_ticks_for_caller(caller, workspace, thing, &[required_tick.to_owned()])
    }

    pub fn admit_write(
        &self,
        caller: &Caller,
        workspace: &WorkspaceId,
        thing: &ThingId,
        required_tick: &str,
    ) -> AccessDecision {
        self.world
            .evaluate_ticks_for_caller(caller, workspace, thing, &[required_tick.to_owned()])
    }

    /// Builds a `ChordReactor` `AdmissionHook` evaluating every incoming hold and revocation check live.
    pub fn admission_hook(&self) -> AdmissionHook {
        let world = Arc::clone(&self.world);
        Arc::new(move |contract, hold| evaluate_hold_admission(&world, contract, hold))
    }

    pub async fn grant_elevation_and_sync(
        &self,
        args: GrantElevationArgs,
        now_ms: i64,
    ) -> Result<(ElevationCommit, usize), WorldError> {
        let commit = self.world.grant_elevation(args, now_ms)?;
        let revoked = self.reactor.revoke_unauthorized_holds().await;
        Ok((commit, revoked))
    }

    pub async fn revoke_elevation_and_sync(
        &self,
        at: &WorkspaceId,
        party: &Party,
        by: Option<PrincipalId>,
    ) -> Result<(Option<ElevationRecord>, usize), WorldError> {
        let removed = self.world.revoke_elevation(at, party, by)?;
        let revoked = self.reactor.revoke_unauthorized_holds().await;
        Ok((removed, revoked))
    }

    pub async fn expire_elevations_and_sync(&self, now_ms: i64) -> Result<(Vec<ElevationRecord>, usize), WorldError> {
        let expired = self.world.expire_elevations(now_ms)?;
        let revoked = self.reactor.revoke_unauthorized_holds().await;
        Ok((expired, revoked))
    }

    pub async fn set_private_and_sync(&self, workspace: &WorkspaceId, private: bool) -> Result<usize, WorldError> {
        self.world.set_private(workspace, private)?;
        Ok(self.reactor.revoke_unauthorized_holds().await)
    }

    pub async fn set_role_and_sync(&self, args: SetRoleArgs) -> Result<ThingMutationSync, WorldError> {
        let commit: RoleCommit = self.world.set_role(args)?;
        let revoked_holds = self.reactor.revoke_unauthorized_holds().await;
        Ok(ThingMutationSync {
            revoked_holds,
            closed_session_private: commit.closed_session_private,
        })
    }

    /// Guarantees unauthorized readers lose their subscription (`Gone`) before any new payload is published.
    pub async fn publish_thing_payload(&self, contract_name: &str, member_name: &str, value: Value) -> usize {
        let revoked = self.reactor.revoke_unauthorized_holds().await;
        let _updated = self.reactor.set_member_value(contract_name, member_name, value);
        revoked
    }

    /// Spawns a loopback HTTP admission server exposing `/admit` and `/role` for live real-surface checks.
    pub async fn spawn_http_fixture(&self) -> Result<HttpAdmissionFixture, std::io::Error> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let world = Arc::clone(&self.world);
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let world = Arc::clone(&world);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let (status, body) = handle_http_request(&world, &request);
                    let resp = format!(
                        "HTTP/1.1 {status}
Content-Type: application/json
Content-Length: {}
Connection: close

{body}",
                        body.len()
                    );
                    if let Err(err) = stream.write_all(resp.as_bytes()).await {
                        drop(err);
                    }
                });
            }
        });
        Ok(HttpAdmissionFixture { addr, task })
    }
}

pub struct HttpAdmissionFixture {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl HttpAdmissionFixture {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn shutdown(self) {
        self.task.abort();
    }
}

pub fn principal_map_for_caller(caller: &Caller) -> Map<String, Value> {
    let mut map = Map::new();
    match caller {
        Caller::Person { person } => {
            map.insert("kind".to_owned(), Value::String("person".to_owned()));
            map.insert("person".to_owned(), Value::String(person.as_str().to_owned()));
        }
        Caller::Agent { session } => {
            map.insert("kind".to_owned(), Value::String("agent".to_owned()));
            map.insert("session".to_owned(), Value::String(session.as_str().to_owned()));
        }
        Caller::Server => {
            map.insert("kind".to_owned(), Value::String("server".to_owned()));
        }
    }
    map
}

pub fn caller_from_principal_map(principal: Option<&Map<String, Value>>) -> Result<Caller, Box<FailureCause>> {
    let Some(map) = principal else {
        return Err(deny_cause(
            ChordErrorCode::Forbidden,
            Some(ChordErrorReason::Revoked),
            "missing principal",
        ));
    };
    let kind = map.get("kind").and_then(Value::as_str).unwrap_or("");
    match kind {
        "server" => Ok(Caller::Server),
        "person" => {
            let raw = map.get("person").and_then(Value::as_str).unwrap_or("");
            let person = PrincipalId::try_from(raw)
                .map_err(|err| deny_cause(ChordErrorCode::Invalid, Some(ChordErrorReason::Args), err.to_string()))?;
            Ok(Caller::Person { person })
        }
        "agent" | "worker" => {
            let raw = map.get("session").and_then(Value::as_str).unwrap_or("");
            let session = WorkspaceId::try_from(raw)
                .map_err(|err| deny_cause(ChordErrorCode::Invalid, Some(ChordErrorReason::Args), err.to_string()))?;
            Ok(Caller::Agent { session })
        }
        other => Err(deny_cause(
            ChordErrorCode::Invalid,
            Some(ChordErrorReason::Args),
            format!("unknown principal kind '{other}'"),
        )),
    }
}

fn evaluate_hold_admission(
    world: &ThingsWorld,
    contract: &ContractDeclaration,
    hold: &HoldPayload,
) -> Result<GrantDecision, Box<FailureCause>> {
    let caller = caller_from_principal_map(hold.principal.as_ref())?;
    let comp: &dyn Compression = &RawDeflateCompression;
    let params = open_part_json(&hold.params, PartLimits::default(), comp)
        .map_err(|err| deny_cause(ChordErrorCode::Invalid, Some(ChordErrorReason::Params), err.to_string()))?;
    let ws_raw = params.get("workspace").and_then(Value::as_str).unwrap_or("");
    let thing_raw = params.get("thing").and_then(Value::as_str).unwrap_or("");
    let workspace = WorkspaceId::try_from(ws_raw)
        .map_err(|err| deny_cause(ChordErrorCode::Invalid, Some(ChordErrorReason::Params), err.to_string()))?;
    let thing = ThingId::try_from(thing_raw)
        .map_err(|err| deny_cause(ChordErrorCode::Invalid, Some(ChordErrorReason::Params), err.to_string()))?;

    let Some(answer) = world.thing_answer(&caller, &workspace, &thing) else {
        return Err(deny_cause(
            ChordErrorCode::Forbidden,
            Some(ChordErrorReason::Revoked),
            "notGiven",
        ));
    };
    if answer.kind != contract.name {
        return Err(deny_cause(
            ChordErrorCode::Forbidden,
            Some(ChordErrorReason::Revoked),
            "notGiven:kind_mismatch",
        ));
    }
    if answer.version != contract.version {
        return Err(deny_cause(
            ChordErrorCode::NotReady,
            None,
            "catchingUp:version_mismatch",
        ));
    }
    Ok(build_grant_decision(contract, &answer.ticks))
}

fn build_grant_decision(contract: &ContractDeclaration, granted_ticks: &[String]) -> GrantDecision {
    let tick_set: BTreeSet<&str> = granted_ticks.iter().map(String::as_str).collect();
    let mut granted_members: BTreeSet<String> = BTreeSet::new();
    for spec in &contract.ticks {
        if tick_set.contains(spec.name.as_str()) {
            for target in &spec.gives {
                granted_members.insert(target.clone());
            }
        }
    }
    if granted_members.is_empty() {
        for name in contract.members.keys() {
            granted_members.insert(name.clone());
        }
    }

    let granted_indices: Vec<u64> = contract
        .grantable
        .iter()
        .enumerate()
        .filter_map(|(idx, name)| {
            (tick_set.contains(name.as_str()) || granted_members.contains(name.as_str())).then_some(idx as u64)
        })
        .collect();
    let mut state_members = Vec::new();
    let mut method_names = Vec::new();
    let mut event_names = Vec::new();
    for (name, spec) in &contract.members {
        if !granted_members.contains(name) {
            continue;
        }
        match spec {
            MemberSpec::State { .. } | MemberSpec::Ordered { .. } => state_members.push(name.clone()),
            MemberSpec::Method { .. } => method_names.push(name.clone()),
            MemberSpec::Event { .. } => event_names.push(name.clone()),
        }
    }
    GrantDecision {
        granted_indices,
        state_members,
        method_names,
        event_names,
    }
}

fn deny_cause(code: ChordErrorCode, reason: Option<ChordErrorReason>, message: impl Into<String>) -> Box<FailureCause> {
    Box::new(FailureCause {
        kind: CauseKind::Denied,
        error: WireError::Chord {
            error: ChordError {
                code,
                reason,
                message: message.into(),
                details: None,
            },
        },
    })
}

fn parse_query_params(target: &str) -> (&str, Vec<(String, String)>) {
    let Some((path, query)) = target.split_once('?') else {
        return (target, Vec::new());
    };
    let pairs = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.replace("%3A", ":").replace("%3a", ":")))
        .collect();
    (path, pairs)
}

fn query_val<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn parse_caller_param(raw: &str) -> Option<Caller> {
    if raw == "server" {
        return Some(Caller::Server);
    }
    if let Some(session_raw) = raw.strip_prefix("agent:").or_else(|| raw.strip_prefix("worker:")) {
        return WorkspaceId::try_from(session_raw)
            .ok()
            .map(|session| Caller::Agent { session });
    }
    PrincipalId::try_from(raw).ok().map(|person| Caller::Person { person })
}

fn handle_http_request(world: &ThingsWorld, request: &str) -> (&'static str, String) {
    let first_line = request.lines().next().unwrap_or("");
    let target = first_line.split_whitespace().nth(1).unwrap_or("/");
    let (path, pairs) = parse_query_params(target);
    let Some(caller_raw) = query_val(&pairs, "caller") else {
        return ("400 Bad Request", json!({ "error": "missing caller" }).to_string());
    };
    let Some(caller) = parse_caller_param(caller_raw) else {
        return ("400 Bad Request", json!({ "error": "invalid caller" }).to_string());
    };
    let Some(ws_raw) = query_val(&pairs, "workspace") else {
        return ("400 Bad Request", json!({ "error": "missing workspace" }).to_string());
    };
    let Ok(workspace) = WorkspaceId::try_from(ws_raw) else {
        return ("400 Bad Request", json!({ "error": "invalid workspace" }).to_string());
    };

    match path {
        "/role" => {
            let answer = match query_val(&pairs, "thing") {
                Some(t_raw) => match ThingId::try_from(t_raw) {
                    Ok(thing) => world.role_on(&caller, &workspace, &thing),
                    Err(_) => return ("400 Bad Request", json!({ "error": "invalid thing" }).to_string()),
                },
                None => world.role_at(&caller, &workspace),
            };
            let is_private = world.is_private(&workspace).unwrap_or(false);
            (
                "200 OK",
                json!({
                    "role": answer.role.as_str(),
                    "extras": answer.extras,
                    "decided": answer.decided,
                    "private": is_private,
                })
                .to_string(),
            )
        }
        "/admit" => {
            let Some(thing_raw) = query_val(&pairs, "thing") else {
                return ("400 Bad Request", json!({ "error": "missing thing" }).to_string());
            };
            let Ok(thing) = ThingId::try_from(thing_raw) else {
                return ("400 Bad Request", json!({ "error": "invalid thing" }).to_string());
            };
            let ticks: Vec<String> = query_val(&pairs, "tick").map_or_default(|t| vec![t.to_owned()]);
            let decision = world.evaluate_ticks_for_caller(&caller, &workspace, &thing, &ticks);
            match &decision {
                AccessDecision::Allow { .. } => ("200 OK", json!(decision).to_string()),
                AccessDecision::Deny { .. } => ("403 Forbidden", json!(decision).to_string()),
            }
        }
        _ => ("404 Not Found", json!({ "error": "not found" }).to_string()),
    }
}

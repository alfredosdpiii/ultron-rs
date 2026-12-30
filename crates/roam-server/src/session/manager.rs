//! First-class `session` workspace lifecycle, worker demand, queue draining, and apply coordination (`PR-33`).

use super::access::SessionAccessEvaluator;
use super::storage::SessionStorage;
use super::types::{
    AgentDemand, ApplyCoordinationReport, ConversationView, CreateSessionInput, ForkSessionInput, HeldResource,
    HistoryEntry, HistoryPage, MoveSessionInput, QueuedPrompt, RemovalReport, SESSION_THING_KIND, SessionAccessAction,
    SessionAccessDecision, SessionBranch, SessionDefaults, SessionPlacement, SessionRecord, SessionStatus,
    SessionWorkspaceError, SessionWsEvent, SubmitPromptInput, SubmitReceipt, UpdateSessionSettingsInput,
};
use crate::apply::ApplyEngine;
use crate::identity::{AuthSession, IdentityStore, wall_now_ms};
use crate::mentions::{ExpandLimits, MentionService, SendMentionContext, resolve_mentions_at_send};
use crate::preferences::{PreferenceWrite, PreferencesStore};
use crate::providers::{ProviderError, ProviderRegistry, RequiredCapabilities};
use crate::things_admin::{ShareRole, ThingsAdminStore};
use crate::turn::ThingHarness;
use crate::workers::WorkerSupervisor;
use roam_core::SessionId;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::broadcast;

type RemovalHookFn = Arc<dyn Fn(&str) + Send + Sync>;

struct TurnExecSpec {
    session_id: String,
    submit_id: String,
    raw_prompt: String,
    resolved_prompt: String,
    model: String,
    model_override: Option<String>,
    endpoint_url: Option<String>,
    simulate_delay_ms: Option<u64>,
}

struct ActiveTurnGuard {
    turn_id: String,
    epoch: u64,
    cancelled: Arc<AtomicBool>,
    parts: Arc<RwLock<Vec<SessionWsEvent>>>,
}

struct SubscriberEntry {
    person_id: String,
}

pub struct SessionWorkspaceDeps {
    pub storage: Arc<SessionStorage>,
    pub identity: Arc<IdentityStore>,
    pub things_admin: Arc<ThingsAdminStore>,
    pub providers: Arc<ProviderRegistry>,
    pub preferences: Arc<PreferencesStore>,
    pub mentions: Arc<MentionService>,
    pub workers: Arc<WorkerSupervisor>,
    pub harness: Arc<ThingHarness>,
    pub apply_engine: Option<Arc<ApplyEngine>>,
}

pub struct SessionWorkspaceManager {
    storage: Arc<SessionStorage>,
    identity: Arc<IdentityStore>,
    things_admin: Arc<ThingsAdminStore>,
    providers: Arc<ProviderRegistry>,
    preferences: Arc<PreferencesStore>,
    mentions: Arc<MentionService>,
    workers: Arc<WorkerSupervisor>,
    harness: Arc<ThingHarness>,
    apply_engine: Option<Arc<ApplyEngine>>,
    id_seq: AtomicU64,
    channels: RwLock<HashMap<String, broadcast::Sender<SessionWsEvent>>>,
    subscribers: RwLock<HashMap<String, HashMap<u64, SubscriberEntry>>>,
    active_turns: RwLock<HashMap<String, ActiveTurnGuard>>,
    removal_hooks: RwLock<Vec<(i32, String, RemovalHookFn)>>,
}

impl SessionWorkspaceManager {
    pub fn new(deps: SessionWorkspaceDeps) -> Self {
        Self {
            storage: deps.storage,
            identity: deps.identity,
            things_admin: deps.things_admin,
            providers: deps.providers,
            preferences: deps.preferences,
            mentions: deps.mentions,
            workers: deps.workers,
            harness: deps.harness,
            apply_engine: deps.apply_engine,
            id_seq: AtomicU64::new(1),
            channels: RwLock::new(HashMap::new()),
            subscribers: RwLock::new(HashMap::new()),
            active_turns: RwLock::new(HashMap::new()),
            removal_hooks: RwLock::new(Vec::new()),
        }
    }

    pub fn open_storage(data_dir: &Path) -> Result<Arc<SessionStorage>, SessionWorkspaceError> {
        SessionStorage::open_path(&data_dir.join("sessions.sqlite")).map(Arc::new)
    }

    pub fn storage(&self) -> &Arc<SessionStorage> {
        &self.storage
    }

    pub fn identity(&self) -> &Arc<IdentityStore> {
        &self.identity
    }

    pub fn things_admin(&self) -> &Arc<ThingsAdminStore> {
        &self.things_admin
    }

    pub fn next_id(&self, prefix: &str) -> String {
        let seq = self.id_seq.fetch_add(1, Ordering::Relaxed);
        let now = wall_now_ms();
        format!("{prefix}-{now:x}-{seq:04x}")
    }

    pub fn register_removal_hook(&self, order: i32, name: impl Into<String>, hook: RemovalHookFn) {
        if let Ok(mut guard) = self.removal_hooks.write() {
            guard.push((order, name.into(), hook));
            guard.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        }
    }

    fn channel_for(&self, session_id: &str) -> broadcast::Sender<SessionWsEvent> {
        if let Ok(guard) = self.channels.read()
            && let Some(tx) = guard.get(session_id)
        {
            return tx.clone();
        }
        let (tx, _) = broadcast::channel(256);
        if let Ok(mut guard) = self.channels.write() {
            return guard.entry(session_id.to_owned()).or_insert_with(|| tx).clone();
        }
        tx
    }

    fn broadcast(&self, session_id: &str, event: SessionWsEvent) {
        if let Ok(guard) = self.channels.read()
            && let Some(tx) = guard.get(session_id)
        {
            drop(tx.send(event));
        }
    }

    pub fn replay_active_stream_parts(&self, session_id: &str, after_part_seq: u64) -> Vec<SessionWsEvent> {
        let parts = self
            .active_turns
            .read()
            .ok()
            .and_then(|g| g.get(session_id).and_then(|a| a.parts.read().ok().map(|b| b.clone())))
            .unwrap_or_default();
        super::stream_turn::filter_replay_parts(&parts, after_part_seq)
    }

    pub fn register_subscriber(
        &self,
        session_id: &str,
        auth: &AuthSession,
    ) -> Result<(u64, broadcast::Receiver<SessionWsEvent>, SessionRecord), SessionWorkspaceError> {
        let session = self.load_session(session_id)?;
        self.require_access(&session, auth, SessionAccessAction::Subscribe)?;
        let sub_id = self.id_seq.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut guard) = self.subscribers.write() {
            guard.entry(session_id.to_owned()).or_default().insert(
                sub_id,
                SubscriberEntry {
                    person_id: auth.person_id.clone(),
                },
            );
        }
        let rx = self.channel_for(session_id).subscribe();
        Ok((sub_id, rx, session))
    }

    pub fn unregister_subscriber(&self, session_id: &str, sub_id: u64) {
        if let Ok(mut guard) = self.subscribers.write()
            && let Some(map) = guard.get_mut(session_id)
        {
            map.remove(&sub_id);
        }
    }

    pub fn subscriber_count(&self, session_id: &str) -> u32 {
        self.subscribers
            .read()
            .ok()
            .and_then(|g| g.get(session_id).map(|m| u32::try_from(m.len()).unwrap_or(u32::MAX)))
            .unwrap_or(0)
    }

    fn fence_unauthorized_subscribers(&self, session: &SessionRecord, reason: &str) -> usize {
        let mut fenced = 0usize;
        if let Ok(mut guard) = self.subscribers.write()
            && let Some(map) = guard.get_mut(&session.id)
        {
            let before = map.len();
            map.retain(|_, sub| {
                session.status == SessionStatus::Active
                    && (sub.person_id == session.owner_id
                        || (!session.placement.is_private
                            && self
                                .storage
                                .get_access_grant(&session.id, &sub.person_id)
                                .ok()
                                .flatten()
                                .is_none_or(|r| r != ShareRole::None)))
            });
            fenced = before.saturating_sub(map.len());
        }
        self.broadcast(
            &session.id,
            SessionWsEvent::AccessRevoked {
                session_id: session.id.clone(),
                reason: reason.to_owned(),
                access_version: session.access_version,
            },
        );
        fenced
    }

    pub fn check_access(
        &self,
        session_id: &str,
        auth: &AuthSession,
        action: SessionAccessAction,
    ) -> Result<SessionAccessDecision, SessionWorkspaceError> {
        let session = self.load_session(session_id)?;
        SessionAccessEvaluator::evaluate(&self.storage, &self.things_admin, &session, auth, action)
    }

    pub fn set_session_access_grant(
        &self,
        session_id: &str,
        auth: &AuthSession,
        target_person_id: &str,
        role: ShareRole,
    ) -> Result<SessionRecord, SessionWorkspaceError> {
        let mut session = self.load_session(session_id)?;
        self.require_access(&session, auth, SessionAccessAction::MovePrivate)?;
        self.storage.set_access_grant(session_id, target_person_id, role)?;
        session.access_version = session.access_version.saturating_add(1);
        session.updated_at_ms = wall_now_ms();
        self.storage.upsert_session(&session)?;
        if role == ShareRole::None {
            self.fence_unauthorized_subscribers(&session, "access grant revoked");
        }
        Ok(session)
    }

    pub fn resolve_defaults(&self, scope_id: &str) -> Result<SessionDefaults, SessionWorkspaceError> {
        if let Some(found) = self.storage.get_defaults(scope_id)? {
            return Ok(found);
        }
        if scope_id != "global"
            && let Some(global) = self.storage.get_defaults("global")?
        {
            return Ok(global);
        }
        Ok(SessionDefaults {
            scope_id: scope_id.to_owned(),
            model: None,
            account_id: None,
            folder_path: Some(".".to_owned()),
            machine: Some("this-device".to_owned()),
            is_private: false,
            updated_at_ms: 0,
            updated_by: "system".to_owned(),
        })
    }

    pub fn set_defaults(
        &self,
        auth: &AuthSession,
        mut defaults: SessionDefaults,
    ) -> Result<SessionDefaults, SessionWorkspaceError> {
        if defaults.scope_id.trim().is_empty() {
            defaults.scope_id = "global".to_owned();
        }
        defaults.updated_at_ms = wall_now_ms();
        defaults.updated_by = auth.person_id.clone();
        self.storage.upsert_defaults(&defaults)?;
        drop(self.preferences.set(PreferenceWrite {
            person_id: &auth.person_id,
            namespace: "pi.sessions.defaults",
            key: &defaults.scope_id,
            schema_version: 1,
            value: serde_json::to_value(&defaults).unwrap_or_default(),
            expected_revision: None,
            now_ms: defaults.updated_at_ms,
        }));
        Ok(defaults)
    }

    pub fn create_session(
        &self,
        auth: &AuthSession,
        input: CreateSessionInput,
    ) -> Result<SessionRecord, SessionWorkspaceError> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(SessionWorkspaceError::InvalidInput(
                "session name cannot be empty".to_owned(),
            ));
        }
        let workspace_id = input
            .workspace_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("global")
            .to_owned();
        let defaults = self.resolve_defaults(&workspace_id)?;
        let now = wall_now_ms();
        let id = self.next_id("sess");
        let rec = SessionRecord {
            id: id.clone(),
            kind: SESSION_THING_KIND.to_owned(),
            thing_id: format!("thing-{id}"),
            name: name.to_owned(),
            status: SessionStatus::Active,
            owner_id: auth.person_id.clone(),
            placement: SessionPlacement {
                workspace_id,
                folder_path: input
                    .folder_path
                    .or(defaults.folder_path)
                    .unwrap_or_else(|| ".".to_owned()),
                machine: input
                    .machine
                    .or(defaults.machine)
                    .unwrap_or_else(|| "this-device".to_owned()),
                is_private: input.is_private.unwrap_or(defaults.is_private),
            },
            model: input.model.or(defaults.model),
            account_id: input.account_id.or(defaults.account_id),
            active_branch_id: "main".to_owned(),
            active_epoch: 1,
            forked_from_session_id: None,
            forked_at_seq: None,
            in_flight_turn_id: None,
            created_at_ms: now,
            updated_at_ms: now,
            archived_at_ms: None,
            removed_at_ms: None,
            access_version: 1,
        };
        self.storage.upsert_session(&rec)?;
        self.storage.upsert_branch(
            &rec.id,
            &SessionBranch {
                id: "main".to_owned(),
                name: "main".to_owned(),
                parent_branch_id: None,
                fork_seq: 0,
                head_seq: 0,
                created_at_ms: now,
            },
        )?;
        self.broadcast(&rec.id, SessionWsEvent::SessionUpdated { session: rec.clone() });
        Ok(rec)
    }

    pub fn list_sessions(&self, auth: &AuthSession) -> Result<Vec<SessionRecord>, SessionWorkspaceError> {
        let all = self.storage.list_sessions(false)?;
        let mut visible = Vec::new();
        for s in all {
            let dec = SessionAccessEvaluator::evaluate(
                &self.storage,
                &self.things_admin,
                &s,
                auth,
                SessionAccessAction::View,
            )?;
            if dec.allowed {
                visible.push(s);
            }
        }
        Ok(visible)
    }

    pub fn get_conversation_view(
        &self,
        session_id: &str,
        auth: &AuthSession,
        page_limit: Option<usize>,
    ) -> Result<ConversationView, SessionWorkspaceError> {
        let session = self.load_session(session_id)?;
        let decision = self.require_access(&session, auth, SessionAccessAction::View)?;
        let branches = self.storage.list_branches(session_id)?;
        let recent_history = self
            .storage
            .paged_history(session_id, &session.active_branch_id, None, page_limit)?;
        let queue = self.storage.list_pending_queue(session_id)?;
        let holds = self.storage.list_active_holds(session_id)?;
        let demand = self.compute_demand(&session, queue.len(), holds.len());
        Ok(ConversationView {
            session,
            branches,
            recent_history,
            queue,
            demand,
            holds,
            effective_role: decision.role,
        })
    }

    pub fn paged_history(
        &self,
        session_id: &str,
        auth: &AuthSession,
        branch_id: Option<&str>,
        before_seq: Option<u64>,
        limit: Option<usize>,
    ) -> Result<HistoryPage, SessionWorkspaceError> {
        let session = self.load_session(session_id)?;
        self.require_access(&session, auth, SessionAccessAction::View)?;
        let branch = branch_id.unwrap_or(&session.active_branch_id);
        self.storage.paged_history(session_id, branch, before_seq, limit)
    }

    pub fn resume_session(
        &self,
        session_id: &str,
        auth: &AuthSession,
    ) -> Result<ConversationView, SessionWorkspaceError> {
        let mut session = self.load_session(session_id)?;
        self.require_access(&session, auth, SessionAccessAction::View)?;
        if let Some(crashed_turn) = session.in_flight_turn_id.take() {
            let now = wall_now_ms();
            session.active_epoch = session.active_epoch.saturating_add(1);
            session.updated_at_ms = now;
            self.storage.upsert_session(&session)?;
            let _entry = self.storage.append_history(HistoryEntry {
                seq: 0,
                entry_id: self.next_id("entry"),
                session_id: session.id.clone(),
                branch_id: session.active_branch_id.clone(),
                turn_id: Some(crashed_turn.clone()),
                epoch: session.active_epoch,
                role: "system".to_owned(),
                content: format!(
                    "recovered crashed in-flight turn {crashed_turn} at epoch {}",
                    session.active_epoch
                ),
                model: session.model.clone(),
                submit_id: None,
                created_at_ms: now,
            })?;
        }
        self.get_conversation_view(session_id, auth, None)
    }

    pub fn fork_session(
        &self,
        src_session_id: &str,
        auth: &AuthSession,
        input: ForkSessionInput,
    ) -> Result<SessionRecord, SessionWorkspaceError> {
        let src = self.load_session(src_session_id)?;
        SessionAccessEvaluator::require(&self.storage, &self.things_admin, &src, auth, SessionAccessAction::View)?;
        let now = wall_now_ms();
        let dst_id = self.next_id("sess");
        let dst_name = input
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("{} (fork)", src.name), str::to_owned);
        let mut dst = SessionRecord {
            id: dst_id.clone(),
            kind: SESSION_THING_KIND.to_owned(),
            thing_id: format!("thing-{dst_id}"),
            name: dst_name,
            status: SessionStatus::Active,
            owner_id: auth.person_id.clone(),
            placement: SessionPlacement {
                workspace_id: src.placement.workspace_id.clone(),
                folder_path: input.folder_path.unwrap_or_else(|| src.placement.folder_path.clone()),
                machine: src.placement.machine.clone(),
                is_private: input.is_private.unwrap_or(src.placement.is_private),
            },
            model: src.model.clone(),
            account_id: src.account_id.clone(),
            active_branch_id: src.active_branch_id.clone(),
            active_epoch: 1,
            forked_from_session_id: Some(src.id.clone()),
            forked_at_seq: input.up_to_seq,
            in_flight_turn_id: None,
            created_at_ms: now,
            updated_at_ms: now,
            archived_at_ms: None,
            removed_at_ms: None,
            access_version: 1,
        };
        self.storage.upsert_session(&dst)?;
        self.storage.upsert_branch(
            &dst.id,
            &SessionBranch {
                id: dst.active_branch_id.clone(),
                name: dst.active_branch_id.clone(),
                parent_branch_id: Some(src.active_branch_id.clone()),
                fork_seq: input.up_to_seq.unwrap_or(0),
                head_seq: 0,
                created_at_ms: now,
            },
        )?;
        let copied_head = self.storage.fork_history_prefix(
            &src.id,
            &src.active_branch_id,
            &dst.id,
            &dst.active_branch_id,
            input.up_to_seq,
        )?;
        dst.forked_at_seq = Some(copied_head);
        self.storage.upsert_session(&dst)?;
        Ok(dst)
    }

    pub async fn submit_prompt(
        &self,
        session_id: &str,
        auth: &AuthSession,
        input: SubmitPromptInput,
    ) -> Result<SubmitReceipt, SessionWorkspaceError> {
        let session = self.load_session(session_id)?;
        self.require_access(&session, auth, SessionAccessAction::Submit)?;
        let submit_id = input
            .submit_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.next_id("sub"));
        if let Some(mut existing) = self.storage.get_submit_receipt(session_id, &submit_id)? {
            existing.deduplicated = true;
            return Ok(existing);
        }
        let target = self.resolve_provider_target(&session, auth, &input)?;
        let resolved_prompt = self.expand_mentions_for_prompt(auth, &input.prompt);
        let spec = TurnExecSpec {
            session_id: session.id.clone(),
            submit_id,
            raw_prompt: input.prompt,
            resolved_prompt,
            model: target.0,
            model_override: input.model,
            endpoint_url: target.1,
            simulate_delay_ms: input.simulate_delay_ms,
        };
        if self.is_turn_active(session_id) {
            return self.enqueue_while_busy(&session, &auth.person_id, &spec);
        }
        self.execute_turn_and_drain(auth, spec).await
    }

    fn resolve_provider_target(
        &self,
        session: &SessionRecord,
        auth: &AuthSession,
        input: &SubmitPromptInput,
    ) -> Result<(String, Option<String>), SessionWorkspaceError> {
        let req_model = input.model.as_deref().or(session.model.as_deref());
        let req_account = input.account_id.as_deref().or(session.account_id.as_deref());
        if let Some(explicit_url) = input.provider_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let model = req_model.unwrap_or("roam-default").to_owned();
            return Ok((model, Some(explicit_url.to_owned())));
        }
        match self.providers.resolve_for_turn(
            &auth.person_id,
            req_account,
            req_model,
            RequiredCapabilities::default(),
            wall_now_ms(),
        ) {
            Ok(resolved) => Ok((resolved.model_id, Some(resolved.endpoint_url))),
            Err(ProviderError::AccountRevoked { account_id }) => Err(SessionWorkspaceError::ProviderRevoked(format!(
                "account `{account_id}` is revoked"
            ))),
            Err(err) => Err(SessionWorkspaceError::NoProvider(err.to_string())),
        }
    }

    fn expand_mentions_for_prompt(&self, _auth: &AuthSession, prompt: &str) -> String {
        if !prompt.contains('@') {
            return prompt.to_owned();
        }
        let ctx = SendMentionContext {
            file_scope: None,
            limits: ExpandLimits::default(),
        };
        let outcome = resolve_mentions_at_send(self.mentions.registry(), self.mentions.transfers(), prompt, &[], &ctx);
        if outcome.rendered_xml.is_empty() {
            outcome.prompt_text
        } else {
            format!(
                "{}
{}",
                outcome.rendered_xml, outcome.prompt_text
            )
        }
    }

    fn is_turn_active(&self, session_id: &str) -> bool {
        self.active_turns
            .read()
            .ok()
            .is_some_and(|g| g.contains_key(session_id))
    }

    fn enqueue_while_busy(
        &self,
        session: &SessionRecord,
        author_id: &str,
        spec: &TurnExecSpec,
    ) -> Result<SubmitReceipt, SessionWorkspaceError> {
        let now = wall_now_ms();
        let item = QueuedPrompt {
            queue_id: self.next_id("q"),
            session_id: session.id.clone(),
            submit_id: spec.submit_id.clone(),
            author_id: author_id.to_owned(),
            prompt: spec.raw_prompt.clone(),
            resolved_prompt: spec.resolved_prompt.clone(),
            model_override: spec.model_override.clone(),
            enqueued_at_ms: now,
            status: "queued".to_owned(),
        };
        self.storage.enqueue_prompt(&item)?;
        let queue = self.storage.list_pending_queue(&session.id)?;
        let receipt = SubmitReceipt {
            session_id: session.id.clone(),
            submit_id: spec.submit_id.clone(),
            turn_id: item.queue_id,
            epoch: session.active_epoch,
            deduplicated: false,
            queued: true,
            queue_position: queue.len(),
            model: spec.model.clone(),
            resolved_prompt: spec.resolved_prompt.clone(),
            assistant_text: None,
            status: "queued".to_owned(),
        };
        self.storage.save_submit_receipt(&receipt, now)?;
        self.broadcast(
            &session.id,
            SessionWsEvent::QueueUpdated {
                session_id: session.id.clone(),
                queue,
            },
        );
        Ok(receipt)
    }

    async fn execute_turn_and_drain(
        &self,
        auth: &AuthSession,
        spec: TurnExecSpec,
    ) -> Result<SubmitReceipt, SessionWorkspaceError> {
        let sid = spec.session_id.clone();
        let fallback_url = spec.endpoint_url.clone();
        let first_receipt = self.run_single_turn(spec).await?;
        self.drain_queued_prompts(&sid, auth, fallback_url).await?;
        Ok(first_receipt)
    }

    async fn drain_queued_prompts(
        &self,
        session_id: &str,
        auth: &AuthSession,
        fallback_endpoint: Option<String>,
    ) -> Result<(), SessionWorkspaceError> {
        while let Some(item) = self.storage.pop_next_queued(session_id)? {
            let latest = self.load_session(session_id)?;
            if latest.status != SessionStatus::Active {
                break;
            }
            let model = item
                .model_override
                .clone()
                .or(latest.model.clone())
                .unwrap_or_else(|| "roam-default".to_owned());
            let endpoint = self
                .providers
                .resolve_for_turn(
                    &auth.person_id,
                    latest.account_id.as_deref(),
                    Some(model.as_str()),
                    RequiredCapabilities::default(),
                    wall_now_ms(),
                )
                .ok()
                .map(|r| r.endpoint_url)
                .or_else(|| fallback_endpoint.clone());
            let spec = TurnExecSpec {
                session_id: session_id.to_owned(),
                submit_id: item.submit_id,
                raw_prompt: item.prompt,
                resolved_prompt: item.resolved_prompt,
                model,
                model_override: item.model_override,
                endpoint_url: endpoint,
                simulate_delay_ms: None,
            };
            let _drained = self.run_single_turn(spec).await?;
            let queue = self.storage.list_pending_queue(session_id)?;
            self.broadcast(
                session_id,
                SessionWsEvent::QueueUpdated {
                    session_id: session_id.to_owned(),
                    queue,
                },
            );
        }
        Ok(())
    }

    fn append_and_broadcast(
        &self,
        session: &SessionRecord,
        turn_id: &str,
        role: &str,
        content: String,
        spec: &TurnExecSpec,
    ) -> Result<(), SessionWorkspaceError> {
        let entry = self.storage.append_history(HistoryEntry {
            seq: 0,
            entry_id: self.next_id("entry"),
            session_id: session.id.clone(),
            branch_id: session.active_branch_id.clone(),
            turn_id: Some(turn_id.to_owned()),
            epoch: session.active_epoch,
            role: role.to_owned(),
            content,
            model: Some(spec.model.clone()),
            submit_id: Some(spec.submit_id.clone()),
            created_at_ms: wall_now_ms(),
        })?;
        self.broadcast(
            &session.id,
            SessionWsEvent::HistoryAppended {
                session_id: session.id.clone(),
                entry,
            },
        );
        Ok(())
    }

    async fn run_single_turn(&self, spec: TurnExecSpec) -> Result<SubmitReceipt, SessionWorkspaceError> {
        let mut session = self.load_session(&spec.session_id)?;
        let turn_id = self.next_id("turn");
        let cancelled = Arc::new(AtomicBool::new(false));
        let epoch = session.active_epoch;
        self.mark_turn_started(&mut session, &turn_id, epoch, Arc::clone(&cancelled))?;
        self.append_and_broadcast(&session, &turn_id, "user", spec.resolved_prompt.clone(), &spec)?;

        if let Some(delay_ms) = spec.simulate_delay_ms
            && delay_ms > 0
        {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }

        let params = super::stream_turn::StreamTurnParams::new(
            &spec.model,
            &spec.resolved_prompt,
            spec.endpoint_url.as_deref(),
            &spec.session_id,
            &turn_id,
        );
        let out = super::stream_turn::stream_assistant_reply(&params, &cancelled, |ev| {
            if let Ok(g) = self.active_turns.read()
                && let Some(a) = g.get(&spec.session_id)
                && let Ok(mut buf) = a.parts.write()
            {
                buf.push(ev.clone());
            }
            self.broadcast(&spec.session_id, ev);
        })
        .await;
        let (status, assistant_text) = if out.cancelled {
            ("cancelled".to_owned(), None)
        } else {
            self.append_and_broadcast(&session, &turn_id, "assistant", out.text.clone(), &spec)?;
            ("completed".to_owned(), Some(out.text))
        };

        self.mark_turn_finished(&spec.session_id)?;
        let receipt = SubmitReceipt {
            session_id: spec.session_id,
            submit_id: spec.submit_id,
            turn_id,
            epoch: session.active_epoch,
            deduplicated: false,
            queued: false,
            queue_position: 0,
            model: spec.model,
            resolved_prompt: spec.resolved_prompt,
            assistant_text,
            status,
        };
        self.storage.save_submit_receipt(&receipt, wall_now_ms())?;
        Ok(receipt)
    }

    fn mark_turn_started(
        &self,
        session: &mut SessionRecord,
        turn_id: &str,
        epoch: u64,
        cancelled: Arc<AtomicBool>,
    ) -> Result<(), SessionWorkspaceError> {
        session.in_flight_turn_id = Some(turn_id.to_owned());
        session.updated_at_ms = wall_now_ms();
        self.storage.upsert_session(session)?;
        if let Ok(mut guard) = self.active_turns.write() {
            guard.insert(
                session.id.clone(),
                ActiveTurnGuard {
                    turn_id: turn_id.to_owned(),
                    epoch,
                    cancelled,
                    parts: Arc::new(RwLock::new(Vec::new())),
                },
            );
        }
        Ok(())
    }

    fn mark_turn_finished(&self, session_id: &str) -> Result<(), SessionWorkspaceError> {
        if let Ok(mut guard) = self.active_turns.write() {
            guard.remove(session_id);
        }
        if let Some(mut session) = self.storage.get_session(session_id)? {
            session.in_flight_turn_id = None;
            session.updated_at_ms = wall_now_ms();
            self.storage.upsert_session(&session)?;
        }
        Ok(())
    }

    pub fn cancel_turn(
        &self,
        session_id: &str,
        auth: &AuthSession,
        reason: &str,
    ) -> Result<Option<String>, SessionWorkspaceError> {
        let session = self.load_session(session_id)?;
        self.require_access(&session, auth, SessionAccessAction::Submit)?;
        let cancelled_id = self.active_turns.read().ok().and_then(|guard| {
            guard.get(session_id).map(|active| {
                active.cancelled.store(true, Ordering::SeqCst);
                let _epoch = active.epoch;
                active.turn_id.clone()
            })
        });
        if let Ok(driver) = self.harness.driver_for(session_id) {
            drop(driver.cancel_active_turn(reason));
        }
        Ok(cancelled_id)
    }

    pub fn update_settings(
        &self,
        session_id: &str,
        auth: &AuthSession,
        input: UpdateSessionSettingsInput,
    ) -> Result<SessionRecord, SessionWorkspaceError> {
        let mut session = self.load_session(session_id)?;
        self.require_access(&session, auth, SessionAccessAction::Configure)?;
        if let Some(model) = input.model {
            session.model = Some(model);
        }
        if let Some(account_id) = input.account_id {
            session.account_id = Some(account_id);
        }
        if let Some(folder) = input.folder_path {
            session.placement.folder_path = folder;
        }
        if let Some(machine) = input.machine {
            session.placement.machine = machine;
        }
        session.updated_at_ms = wall_now_ms();
        self.storage.upsert_session(&session)?;
        self.broadcast(
            &session.id,
            SessionWsEvent::SessionUpdated {
                session: session.clone(),
            },
        );
        Ok(session)
    }

    pub fn rename_session(
        &self,
        session_id: &str,
        auth: &AuthSession,
        new_name: &str,
    ) -> Result<SessionRecord, SessionWorkspaceError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(SessionWorkspaceError::InvalidInput(
                "new session name cannot be empty".to_owned(),
            ));
        }
        let mut session = self.load_session(session_id)?;
        self.require_access(&session, auth, SessionAccessAction::Rename)?;
        session.name = trimmed.to_owned();
        session.updated_at_ms = wall_now_ms();
        self.storage.upsert_session(&session)?;
        self.broadcast(
            &session.id,
            SessionWsEvent::SessionUpdated {
                session: session.clone(),
            },
        );
        Ok(session)
    }

    pub fn archive_session(
        &self,
        session_id: &str,
        auth: &AuthSession,
    ) -> Result<SessionRecord, SessionWorkspaceError> {
        self.set_archive_flag(session_id, auth, true)
    }

    pub fn restore_session(
        &self,
        session_id: &str,
        auth: &AuthSession,
    ) -> Result<SessionRecord, SessionWorkspaceError> {
        self.set_archive_flag(session_id, auth, false)
    }

    fn set_archive_flag(
        &self,
        session_id: &str,
        auth: &AuthSession,
        archive: bool,
    ) -> Result<SessionRecord, SessionWorkspaceError> {
        let mut session = self.load_session(session_id)?;
        let action = if archive {
            SessionAccessAction::Archive
        } else {
            SessionAccessAction::Restore
        };
        SessionAccessEvaluator::require(&self.storage, &self.things_admin, &session, auth, action)?;
        let now = wall_now_ms();
        session.status = if archive {
            SessionStatus::Archived
        } else {
            SessionStatus::Active
        };
        session.archived_at_ms = archive.then_some(now);
        session.updated_at_ms = now;
        session.access_version = session.access_version.saturating_add(1);
        self.storage.upsert_session(&session)?;
        if archive {
            self.fence_unauthorized_subscribers(&session, "session archived");
        }
        self.broadcast(
            &session.id,
            SessionWsEvent::SessionUpdated {
                session: session.clone(),
            },
        );
        Ok(session)
    }

    pub fn move_session(
        &self,
        session_id: &str,
        auth: &AuthSession,
        input: MoveSessionInput,
    ) -> Result<SessionRecord, SessionWorkspaceError> {
        let mut session = self.load_session(session_id)?;
        let action = if input.is_private == Some(true) {
            SessionAccessAction::MovePrivate
        } else {
            SessionAccessAction::Configure
        };
        SessionAccessEvaluator::require(&self.storage, &self.things_admin, &session, auth, action)?;
        if let Some(ws) = input.workspace_id {
            session.placement.workspace_id = ws;
        }
        if let Some(folder) = input.folder_path {
            session.placement.folder_path = folder;
        }
        if let Some(machine) = input.machine {
            session.placement.machine = machine;
        }
        let became_private = input.is_private == Some(true) && !session.placement.is_private;
        if let Some(priv_flag) = input.is_private {
            session.placement.is_private = priv_flag;
        }
        session.updated_at_ms = wall_now_ms();
        if became_private {
            session.access_version = session.access_version.saturating_add(1);
            self.storage.clear_non_owner_grants(&session.id, &session.owner_id)?;
        }
        self.storage.upsert_session(&session)?;
        if became_private {
            self.fence_unauthorized_subscribers(&session, "session moved to private");
        }
        self.broadcast(
            &session.id,
            SessionWsEvent::SessionUpdated {
                session: session.clone(),
            },
        );
        Ok(session)
    }

    pub fn acquire_hold(
        &self,
        session_id: &str,
        auth: &AuthSession,
        kind: &str,
        label: &str,
    ) -> Result<HeldResource, SessionWorkspaceError> {
        let session = self.load_session(session_id)?;
        self.require_access(&session, auth, SessionAccessAction::Configure)?;
        let hold = HeldResource {
            hold_id: self.next_id("hold"),
            session_id: session.id,
            kind: kind.to_owned(),
            label: label.to_owned(),
            acquired_at_ms: wall_now_ms(),
            released_at_ms: None,
        };
        self.storage.insert_hold(&hold)?;
        Ok(hold)
    }

    pub fn release_hold(&self, hold_id: &str) -> Result<bool, SessionWorkspaceError> {
        self.storage.release_hold(hold_id, wall_now_ms())
    }

    pub async fn remove_session(
        &self,
        session_id: &str,
        auth: &AuthSession,
    ) -> Result<RemovalReport, SessionWorkspaceError> {
        let mut session = self.load_session(session_id)?;
        self.require_access(&session, auth, SessionAccessAction::Remove)?;
        let hooks = self.run_removal_hooks(session_id);
        let worker_stopped = self.stop_session_worker(session_id).await;
        let now = wall_now_ms();
        let holds_released = self.storage.release_all_holds(session_id, now)?;
        session.status = SessionStatus::Removed;
        session.active_epoch = 0;
        session.in_flight_turn_id = None;
        session.removed_at_ms = Some(now);
        session.updated_at_ms = now;
        session.access_version = session.access_version.saturating_add(1);
        self.storage.upsert_session(&session)?;
        if let Ok(mut guard) = self.active_turns.write()
            && let Some(active) = guard.remove(session_id)
        {
            active.cancelled.store(true, Ordering::SeqCst);
        }
        let subscribers_fenced = self.evict_all_subscribers(session_id);
        self.broadcast(
            session_id,
            SessionWsEvent::SessionRemoved {
                session_id: session_id.to_owned(),
            },
        );
        Ok(RemovalReport {
            session_id: session_id.to_owned(),
            hooks_executed: hooks,
            worker_stopped,
            holds_released,
            subscribers_fenced,
        })
    }

    fn run_removal_hooks(&self, session_id: &str) -> Vec<String> {
        let snapshot: Vec<(String, RemovalHookFn)> = self
            .removal_hooks
            .read()
            .map_or_default(|g| g.iter().map(|(_, n, f)| (n.clone(), Arc::clone(f))).collect());
        let mut names = Vec::with_capacity(snapshot.len());
        for (name, hook) in snapshot {
            hook(session_id);
            names.push(name);
        }
        names
    }

    async fn stop_session_worker(&self, session_id: &str) -> bool {
        if let Ok(sid) = SessionId::try_from(session_id) {
            drop(self.workers.stop_worker(&sid, Duration::from_secs(2)).await);
        }
        true
    }

    fn evict_all_subscribers(&self, session_id: &str) -> usize {
        self.subscribers
            .write()
            .ok()
            .and_then(|mut g| g.remove(session_id))
            .map_or(0, |m| m.len())
    }

    pub fn apply_plugin_change(
        &self,
        session_id: &str,
        auth: &AuthSession,
    ) -> Result<ApplyCoordinationReport, SessionWorkspaceError> {
        let mut session = self.load_session(session_id)?;
        self.require_access(&session, auth, SessionAccessAction::Apply)?;
        let old_epoch = session.active_epoch;
        let new_epoch = old_epoch.saturating_add(1);
        let in_flight_preserved = self.is_turn_active(session_id) || session.in_flight_turn_id.is_some();
        session.active_epoch = new_epoch;
        session.updated_at_ms = wall_now_ms();
        self.storage.upsert_session(&session)?;
        let generation = self.apply_engine.as_ref().map_or(new_epoch, |eng| {
            eng.current_event().generation_id.parse::<u64>().unwrap_or(new_epoch)
        });
        self.broadcast(
            session_id,
            SessionWsEvent::ApplyCoordinated {
                session_id: session_id.to_owned(),
                generation,
                new_epoch,
            },
        );
        Ok(ApplyCoordinationReport {
            session_id: session_id.to_owned(),
            old_epoch,
            new_epoch,
            in_flight_preserved,
            generation,
        })
    }

    pub fn simulate_crash_in_flight(&self, session_id: &str, turn_id: &str) -> Result<(), SessionWorkspaceError> {
        let mut session = self.load_session(session_id)?;
        session.in_flight_turn_id = Some(turn_id.to_owned());
        session.updated_at_ms = wall_now_ms();
        self.storage.upsert_session(&session)
    }

    fn require_access(
        &self,
        session: &SessionRecord,
        auth: &AuthSession,
        action: SessionAccessAction,
    ) -> Result<SessionAccessDecision, SessionWorkspaceError> {
        SessionAccessEvaluator::require(&self.storage, &self.things_admin, session, auth, action)
    }

    fn load_session(&self, session_id: &str) -> Result<SessionRecord, SessionWorkspaceError> {
        self.storage
            .get_session(session_id)?
            .ok_or_else(|| SessionWorkspaceError::NotFound(format!("session `{session_id}` not found")))
    }

    pub fn build_first_page_event(
        &self,
        session: &SessionRecord,
        open_ts_ms: u64,
        limit: Option<usize>,
    ) -> Option<SessionWsEvent> {
        let page = self
            .storage
            .paged_history(&session.id, &session.active_branch_id, None, limit)
            .ok()?;
        let queue_len = self.storage.list_pending_queue(&session.id).map_or(0, |q| q.len());
        let holds_len = self.storage.list_active_holds(&session.id).map_or(0, |h| h.len());
        let demand = self.compute_demand(session, queue_len, holds_len);
        Some(SessionWsEvent::FirstPage {
            open_ts_ms,
            first_page_ts_ms: wall_now_ms(),
            session: session.clone(),
            page,
            demand,
        })
    }

    pub fn compute_demand(&self, session: &SessionRecord, queued: usize, holds: usize) -> AgentDemand {
        let active_turns = u32::from(self.is_turn_active(&session.id));
        let active_subscribers = self.subscriber_count(&session.id);
        AgentDemand {
            session_id: session.id.clone(),
            active_turns,
            queued_prompts: u32::try_from(queued).unwrap_or(u32::MAX),
            active_subscribers,
            active_holds: u32::try_from(holds).unwrap_or(u32::MAX),
            worker_running: session.status == SessionStatus::Active && session.active_epoch > 0,
            active_epoch: session.active_epoch,
        }
    }
}

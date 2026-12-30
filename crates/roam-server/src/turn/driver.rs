//! `TurnDriver` and `ThingHarness` (`HarnessService`) over `RoamSessionStorage` and `ThingToolRegistry`.
//!
//! Enforces:
//! - `InvOneTerminalResultPerCall`: every accepted tool call gets at most one terminal outcome
//! - `InvNoPostCancelWrite`: once a turn is cancelled, all subsequent writes for that turn are rejected
//! - `InvNoDuplicateExternalEffect`: replay and duplicate `call_id` never re-execute external effects
//! - `InvEpochFencedAppend`: worker restarts rotate `EpochFence`, fencing all prior storage handles

use super::provider::{ProviderChunk, ProviderRequest, StreamingProvider};
use super::storage::{EpochFence, RoamSessionStorage};
use super::tools::{
    DefaultToolAuthorizer, SessionAccessContext, ThingToolRegistry, ToolCallRequest, ToolDefinition, ToolDispatcher,
};
use super::types::{
    CompactionMarker, DEFAULT_MAX_IMAGE_EDGE_PX, HarnessStreamEvent, ImageAttachment, QueuedInputKind, QueuedTurnInput,
    ToolCallOutcome, TurnDeadline, TurnError, TurnPart, TurnProvenance, TurnState, TurnTranscriptSnapshot, TurnUsage,
    fit_image_metadata,
};
use roam_core::ports::session_storage::{MAIN_BRANCH, SessionStoragePort, StorageWriteOp, ns};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, watch};

const NS_HARNESS_TURN: &str = "roam.harness.turn";
const NS_HARNESS_PARTS: &str = "roam.harness.parts";
const NS_HARNESS_QUEUE: &str = "roam.harness.queue";
const NS_HARNESS_COMPACT: &str = "roam.harness.compact";

fn wall_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageInput {
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
    #[serde(default)]
    pub max_edge_px: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartTurnInput {
    pub model: String,
    pub prompt: String,
    #[serde(default)]
    pub deadline: TurnDeadline,
    #[serde(default)]
    pub access: SessionAccessContext,
    #[serde(default)]
    pub image: Option<ImageInput>,
}

struct ActiveTurnHandle {
    turn_id: String,
    cancel_tx: watch::Sender<bool>,
    cancelled: bool,
    in_flight_calls: Vec<(String, String, bool)>, // (call_id, tool_name, has_external_side_effect)
}

/// Drives durable agent turns for a single session over `RoamSessionStorage` and `ThingToolRegistry`.
pub struct TurnDriver {
    session_id: String,
    cwd: String,
    db_path: Option<PathBuf>,
    fence: Arc<EpochFence>,
    storage: RwLock<Arc<RoamSessionStorage>>,
    tools: Arc<ThingToolRegistry>,
    authorizer: Arc<DefaultToolAuthorizer>,
    events_tx: broadcast::Sender<HarnessStreamEvent>,
    active: Mutex<Option<ActiveTurnHandle>>,
    cancelled_turns: RwLock<HashSet<String>>,
    post_cancel_writes_rejected: AtomicU64,
    part_seq: AtomicU64,
}

impl TurnDriver {
    pub fn open_in_memory(session_id: impl Into<String>, cwd: impl Into<String>) -> Result<Self, TurnError> {
        let session_id = session_id.into();
        let cwd = cwd.into();
        let fence = Arc::new(EpochFence::new(1));
        let storage = RoamSessionStorage::open_in_memory(&session_id, &cwd, 1, Arc::clone(&fence))
            .map_err(|e| TurnError::Storage(e.to_string()))?;
        Self::from_storage(session_id, cwd, None, fence, Arc::new(storage))
    }

    pub fn open_file(db_path: &Path, session_id: impl Into<String>, cwd: impl Into<String>) -> Result<Self, TurnError> {
        let session_id = session_id.into();
        let cwd = cwd.into();
        let fence = Arc::new(EpochFence::new(1));
        let storage = RoamSessionStorage::open_file(db_path, &session_id, &cwd, 1, Arc::clone(&fence))
            .map_err(|e| TurnError::Storage(e.to_string()))?;
        Self::from_storage(session_id, cwd, Some(db_path.to_path_buf()), fence, Arc::new(storage))
    }

    fn from_storage(
        session_id: String,
        cwd: String,
        db_path: Option<PathBuf>,
        fence: Arc<EpochFence>,
        storage: Arc<RoamSessionStorage>,
    ) -> Result<Self, TurnError> {
        let authorizer = Arc::new(DefaultToolAuthorizer::new());
        let tools = Arc::new(ThingToolRegistry::new(
            Arc::clone(&authorizer) as Arc<dyn super::tools::ToolAccessAuthorizer>
        ));
        tools.register_default_builtin_tools()?;
        crate::doc_index::register_doc_tools(
            &tools,
            Arc::new(crate::doc_index::DocIndex::default()),
            Arc::new(crate::prompt_sources::PromptAssembler::default()),
        )?;
        let (events_tx, _) = broadcast::channel(512);
        let initial_parts = storage
            .read_list(NS_HARNESS_PARTS, "log", None)
            .map_or(0, |items| items.len() as u64);
        Ok(Self {
            session_id,
            cwd,
            db_path,
            fence,
            storage: RwLock::new(storage),
            tools,
            authorizer,
            events_tx,
            active: Mutex::new(None),
            cancelled_turns: RwLock::new(HashSet::new()),
            post_cancel_writes_rejected: AtomicU64::new(0),
            part_seq: AtomicU64::new(initial_parts),
        })
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn current_epoch(&self) -> u64 {
        self.fence.current()
    }

    pub fn fence(&self) -> &Arc<EpochFence> {
        &self.fence
    }

    pub fn storage(&self) -> Arc<RoamSessionStorage> {
        self.storage
            .read()
            .map_or_else(|e| Arc::clone(&e.into_inner()), |g| Arc::clone(&g))
    }

    pub fn tools(&self) -> &Arc<ThingToolRegistry> {
        &self.tools
    }

    pub fn authorizer(&self) -> &Arc<DefaultToolAuthorizer> {
        &self.authorizer
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HarnessStreamEvent> {
        self.events_tx.subscribe()
    }

    pub fn post_cancel_writes_rejected(&self) -> u64 {
        self.post_cancel_writes_rejected.load(Ordering::Acquire)
    }

    fn is_turn_cancelled(&self, turn_id: &str) -> bool {
        self.cancelled_turns
            .read()
            .ok()
            .is_some_and(|set| set.contains(turn_id))
    }

    fn next_part_seq(&self) -> u64 {
        self.part_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn append_part(
        &self,
        storage: &RoamSessionStorage,
        turn_id: Option<&str>,
        part: TurnPart,
        first_provider_byte_ms: Option<i64>,
    ) -> Result<i64, TurnError> {
        if let Some(tid) = turn_id
            && self.is_turn_cancelled(tid)
        {
            self.post_cancel_writes_rejected.fetch_add(1, Ordering::AcqRel);
            return Err(TurnError::Cancelled);
        }
        let val = serde_json::to_value(&part).map_err(|e| TurnError::Storage(e.to_string()))?;
        storage
            .commit(&[StorageWriteOp::append_list(NS_HARNESS_PARTS, "log", val)])
            .map_err(|e| match e {
                roam_core::ports::session_storage::StoragePortError::Closed => TurnError::EpochFenced {
                    presented: storage.epoch(),
                    current: self.fence.current(),
                },
                other => TurnError::Storage(other.to_string()),
            })?;
        let emitted_at_ms = wall_now_ms();
        let _ = self.events_tx.send(HarnessStreamEvent::Part {
            session_id: self.session_id.clone(),
            turn_id: turn_id.unwrap_or_default().to_owned(),
            worker_epoch: storage.epoch(),
            emitted_at_ms,
            first_provider_byte_ms,
            part: Box::new(part),
        });
        Ok(emitted_at_ms)
    }

    fn persist_provenance(&self, storage: &RoamSessionStorage, prov: &TurnProvenance) -> Result<(), TurnError> {
        let val = serde_json::to_value(prov).map_err(|e| TurnError::Storage(e.to_string()))?;
        storage
            .commit(&[StorageWriteOp::set_value(NS_HARNESS_TURN, &prov.turn_id, val)])
            .map_err(|e| TurnError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Enqueues a steering or follow-up user input into Durable storage.
    pub fn enqueue_input(&self, kind: QueuedInputKind, text: impl Into<String>) -> Result<QueuedTurnInput, TurnError> {
        let storage = self.storage();
        let item = QueuedTurnInput {
            id: storage.next_id(),
            kind,
            text: text.into(),
            enqueued_at_ms: wall_now_ms(),
            drained: false,
        };
        let val = serde_json::to_value(&item).map_err(|e| TurnError::Storage(e.to_string()))?;
        storage
            .commit(&[StorageWriteOp::set_value(NS_HARNESS_QUEUE, &item.id, val)])
            .map_err(|e| TurnError::Storage(e.to_string()))?;
        let queued = self.list_queued_inputs(&storage);
        let _ = self.events_tx.send(HarnessStreamEvent::QueueUpdated {
            session_id: self.session_id.clone(),
            queued_inputs: queued,
        });
        Ok(item)
    }

    fn list_queued_inputs(&self, storage: &RoamSessionStorage) -> Vec<QueuedTurnInput> {
        storage
            .scan_values(NS_HARNESS_QUEUE, "")
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| serde_json::from_value::<QueuedTurnInput>(s.value).ok())
            .collect()
    }

    fn drain_steering_inputs(&self, storage: &RoamSessionStorage) -> Vec<String> {
        let items = self.list_queued_inputs(storage);
        let mut drained_texts = Vec::new();
        let mut ops = Vec::new();
        for mut item in items {
            if !item.drained && item.kind == QueuedInputKind::Steering {
                drained_texts.push(item.text.clone());
                item.drained = true;
                if let Ok(val) = serde_json::to_value(&item) {
                    ops.push(StorageWriteOp::set_value(NS_HARNESS_QUEUE, &item.id, val));
                }
            }
        }
        if !ops.is_empty() {
            let _ = storage.commit(&ops);
        }
        drained_texts
    }

    /// Writes a compaction boundary marker into Durable storage.
    pub fn compact(&self, summary: impl Into<String>) -> Result<CompactionMarker, TurnError> {
        let storage = self.storage();
        let summary = summary.into();
        let count = storage.entry_count().unwrap_or(0);
        let entry_id = storage
            .append_custom(
                MAIN_BRANCH,
                "compaction",
                Some(json!({ "summary": summary, "compactedEntryCount": count })),
            )
            .map_err(|e| TurnError::Storage(e.to_string()))?;
        let marker = CompactionMarker {
            entry_id: entry_id.clone(),
            summary: summary.clone(),
            compacted_entry_count: count,
            created_at_ms: wall_now_ms(),
        };
        let val = serde_json::to_value(&marker).map_err(|e| TurnError::Storage(e.to_string()))?;
        storage
            .commit(&[StorageWriteOp::set_value(NS_HARNESS_COMPACT, &entry_id, val)])
            .map_err(|e| TurnError::Storage(e.to_string()))?;
        let _ = self.append_part(
            &storage,
            None,
            TurnPart::Compaction {
                entry_id,
                summary,
                compacted_entry_count: count,
            },
            None,
        );
        let _ = self.events_tx.send(HarnessStreamEvent::Compacted {
            session_id: self.session_id.clone(),
            marker: marker.clone(),
        });
        Ok(marker)
    }

    /// Cancels the currently active turn (if any), marking any in-flight external tool calls as
    /// `AmbiguousSideEffect` (or `Cancelled` for pure tools) and fencing all post-cancel writes.
    pub fn cancel_active_turn(&self, reason: impl Into<String>) -> Result<Option<String>, TurnError> {
        let reason = reason.into();
        let (turn_id, in_flight) = {
            let mut guard = self
                .active
                .lock()
                .map_err(|_| TurnError::Storage("active turn lock poisoned".to_owned()))?;
            let Some(handle) = guard.as_mut() else {
                return Ok(None);
            };
            handle.cancelled = true;
            let _ = handle.cancel_tx.send(true);
            let tid = handle.turn_id.clone();
            let calls = std::mem::take(&mut handle.in_flight_calls);
            (tid, calls)
        };

        let storage = self.storage();
        // Record exactly one terminal outcome for any in-flight accepted call BEFORE locking out
        // post-cancel writes for this turn.
        for (call_id, tool_name, has_side_effect) in in_flight {
            if storage.value(ns::OP_RESULT, &call_id).ok().flatten().is_none() {
                let outcome = if has_side_effect {
                    ToolCallOutcome::AmbiguousSideEffect {
                        call_id: call_id.clone(),
                        reason: format!("turn cancelled mid-tool: {reason}"),
                    }
                } else {
                    ToolCallOutcome::Cancelled { reason: reason.clone() }
                };
                if let Ok(val) = serde_json::to_value(&outcome) {
                    let _ = storage.commit(&[
                        StorageWriteOp::set_value(ns::OP_RESULT, &call_id, val),
                        StorageWriteOp::set_value(
                            ns::OP_STATE,
                            &call_id,
                            Value::String(outcome.status_label().to_owned()),
                        ),
                    ]);
                }
                let seq = self.next_part_seq();
                let _ = self.append_part(
                    &storage,
                    Some(&turn_id),
                    TurnPart::ToolResult {
                        turn_id: turn_id.clone(),
                        seq,
                        call_id,
                        tool_name,
                        outcome,
                    },
                    None,
                );
            }
        }

        // Fence all further writes for this turn (`InvNoPostCancelWrite`).
        if let Ok(mut set) = self.cancelled_turns.write() {
            set.insert(turn_id.clone());
        }
        if let Ok(Some(raw)) = storage.value(NS_HARNESS_TURN, &turn_id)
            && let Ok(mut prov) = serde_json::from_value::<TurnProvenance>(raw)
        {
            prov.state = TurnState::Cancelled;
            prov.completed_at_ms = Some(wall_now_ms());
            let _ = self.persist_provenance(&storage, &prov);
        }
        let _ = self.events_tx.send(HarnessStreamEvent::TurnFinished {
            session_id: self.session_id.clone(),
            turn_id: turn_id.clone(),
            worker_epoch: storage.epoch(),
            state: TurnState::Cancelled,
            completed_at_ms: wall_now_ms(),
        });
        Ok(Some(turn_id))
    }

    /// Simulates a worker restart / reopen: rotates `EpochFence` (fencing old storage handles),
    /// reopens Durable storage on the new epoch, recovers any orphaned `accepted` tool calls as
    /// `AmbiguousSideEffect` (one terminal result, never re-executing external effects), and returns
    /// the deterministic replayed transcript.
    pub fn reopen_worker(&self) -> Result<(u64, Vec<String>, TurnTranscriptSnapshot), TurnError> {
        // Cancel any active in-process stream handle from the old epoch.
        if let Ok(mut guard) = self.active.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.cancel_tx.send(true);
            if let Ok(mut set) = self.cancelled_turns.write() {
                set.insert(handle.turn_id);
            }
        }

        let old_storage = self.storage();
        old_storage.hand_over();
        let new_epoch = self.fence.advance();

        let new_storage = match &self.db_path {
            Some(path) => {
                RoamSessionStorage::open_file(path, &self.session_id, &self.cwd, new_epoch, Arc::clone(&self.fence))
            }
            None => {
                // For in-memory sessions, copy durable entries/values/lists/usage into a fresh
                // epoch handle so tests can verify both epoch fencing and exact replay.
                let fresh = RoamSessionStorage::open_in_memory(
                    &self.session_id,
                    &self.cwd,
                    new_epoch,
                    Arc::clone(&self.fence),
                )?;
                let mut ops = Vec::new();
                for entry in old_storage.entries().unwrap_or_default() {
                    if let Some(obj) = entry.as_object() {
                        ops.push(StorageWriteOp::InsertEntry(obj.clone()));
                    }
                }
                for row in old_storage.usage_rows().unwrap_or_default() {
                    if let Some(obj) = row.as_object() {
                        ops.push(StorageWriteOp::InsertUsage(obj.clone()));
                    }
                }
                for ns_name in [
                    ns::BRANCH_TIP,
                    ns::OP_STATE,
                    ns::OP_META,
                    ns::OP_RESULT,
                    NS_HARNESS_TURN,
                    NS_HARNESS_QUEUE,
                    NS_HARNESS_COMPACT,
                ] {
                    for scalar in old_storage.scan_values(ns_name, "").unwrap_or_default() {
                        ops.push(StorageWriteOp::set_value(scalar.namespace, scalar.key, scalar.value));
                    }
                }
                for item in old_storage.read_list(NS_HARNESS_PARTS, "log", None).unwrap_or_default() {
                    ops.push(StorageWriteOp::append_list(NS_HARNESS_PARTS, "log", item.value));
                }
                if !ops.is_empty() {
                    fresh.commit(&ops).map_err(|e| TurnError::Storage(e.to_string()))?;
                }
                Ok(fresh)
            }
        }?;

        let new_storage = Arc::new(new_storage);
        // Recover any orphaned `accepted` tool calls without a terminal result as `AmbiguousSideEffect`.
        let mut recovered = Vec::new();
        let states = new_storage.scan_values(ns::OP_STATE, "").unwrap_or_default();
        for scalar in states {
            if scalar.value.as_str() == Some("accepted")
                && new_storage.value(ns::OP_RESULT, &scalar.key).ok().flatten().is_none()
            {
                let meta = new_storage.value(ns::OP_META, &scalar.key).ok().flatten();
                let turn_id = meta
                    .as_ref()
                    .and_then(|m| m.get("turnId"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let tool_name = meta
                    .as_ref()
                    .and_then(|m| m.get("toolName"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned();
                let outcome = ToolCallOutcome::AmbiguousSideEffect {
                    call_id: scalar.key.clone(),
                    reason: format!("worker restarted to epoch {new_epoch} while tool call was in flight"),
                };
                if let Ok(val) = serde_json::to_value(&outcome) {
                    let _ = new_storage.commit(&[
                        StorageWriteOp::set_value(ns::OP_RESULT, &scalar.key, val),
                        StorageWriteOp::set_value(
                            ns::OP_STATE,
                            &scalar.key,
                            Value::String(outcome.status_label().to_owned()),
                        ),
                    ]);
                }
                let seq = self.next_part_seq();
                let part = TurnPart::ToolResult {
                    turn_id,
                    seq,
                    call_id: scalar.key.clone(),
                    tool_name,
                    outcome,
                };
                if let Ok(val) = serde_json::to_value(&part) {
                    let _ = new_storage.commit(&[StorageWriteOp::append_list(NS_HARNESS_PARTS, "log", val)]);
                }
                recovered.push(scalar.key);
            }
        }

        if let Ok(mut guard) = self.storage.write() {
            *guard = Arc::clone(&new_storage);
        }
        let _ = self.events_tx.send(HarnessStreamEvent::WorkerRestarted {
            session_id: self.session_id.clone(),
            worker_epoch: new_epoch,
            recovered_ambiguous_calls: recovered.clone(),
        });
        let snap = self.snapshot();
        Ok((new_epoch, recovered, snap))
    }

    /// Drives one complete durable agent turn from `provider` to completion, cancellation, or error.
    pub async fn run_turn(
        &self,
        provider: &dyn StreamingProvider,
        input: StartTurnInput,
    ) -> Result<TurnProvenance, TurnError> {
        let storage = self.storage();
        let turn_id = storage.next_id();
        let (cancel_tx, mut cancel_rx) = watch::channel(false);

        {
            let mut guard = self
                .active
                .lock()
                .map_err(|_| TurnError::Storage("active turn lock poisoned".to_owned()))?;
            if let Some(existing) = guard.as_ref() {
                return Err(TurnError::AlreadyRunning {
                    turn_id: existing.turn_id.clone(),
                });
            }
            *guard = Some(ActiveTurnHandle {
                turn_id: turn_id.clone(),
                cancel_tx,
                cancelled: false,
                in_flight_calls: Vec::new(),
            });
        }

        let result = self
            .execute_turn_inner(&storage, provider, &turn_id, input, &mut cancel_rx)
            .await;

        if let Ok(mut guard) = self.active.lock()
            && guard.as_ref().is_some_and(|h| h.turn_id == turn_id)
        {
            *guard = None;
        }
        result
    }

    async fn execute_turn_inner(
        &self,
        storage: &RoamSessionStorage,
        provider: &dyn StreamingProvider,
        turn_id: &str,
        input: StartTurnInput,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<TurnProvenance, TurnError> {
        let started_at_ms = wall_now_ms();
        let parent_entry_id = storage
            .append_message(
                MAIN_BRANCH,
                json!({
                    "role": "user",
                    "content": input.prompt,
                    "turnId": turn_id,
                }),
            )
            .map_err(|e| TurnError::Storage(e.to_string()))?;

        let mut prov = TurnProvenance {
            turn_id: turn_id.to_owned(),
            session_id: self.session_id.clone(),
            worker_epoch: storage.epoch(),
            provider: provider.provider_label(),
            model: input.model.clone(),
            started_at_ms,
            first_provider_byte_ms: None,
            first_ws_part_ms: None,
            completed_at_ms: None,
            parent_entry_id: Some(parent_entry_id),
            state: TurnState::Streaming,
        };
        self.persist_provenance(storage, &prov)?;
        let _ = self.events_tx.send(HarnessStreamEvent::TurnStarted {
            session_id: self.session_id.clone(),
            turn_id: turn_id.to_owned(),
            worker_epoch: storage.epoch(),
            started_at_ms,
        });

        if let Some(img) = &input.image {
            let fit = fit_image_metadata(
                img.width,
                img.height,
                img.max_edge_px.unwrap_or(DEFAULT_MAX_IMAGE_EDGE_PX),
            );
            let seq = self.next_part_seq();
            let _ = self.append_part(
                storage,
                Some(turn_id),
                TurnPart::ImageAttachment {
                    turn_id: turn_id.to_owned(),
                    seq,
                    attachment: ImageAttachment {
                        mime_type: img.mime_type.clone(),
                        byte_len: img.byte_len,
                        ref_digest: None,
                        fit,
                    },
                },
                None,
            );
        }

        let steering = self.drain_steering_inputs(storage);
        let provider_req = ProviderRequest {
            session_id: self.session_id.clone(),
            turn_id: turn_id.to_owned(),
            model: input.model.clone(),
            prompt: input.prompt.clone(),
            steering,
            tools: self.tools.definitions().into_iter().map(|d| d.name).collect(),
        };

        let mut rx = provider.stream_turn(provider_req).await?;
        let mut assistant_text = String::new();
        let mut turn_usage = TurnUsage::default();
        let mut stop_reason = "end_turn".to_owned();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(input.deadline.turn_timeout_ms.max(1));

        loop {
            let next_ev = tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    prov.state = TurnState::Cancelled;
                    break;
                }
                _ = tokio::time::sleep_until(deadline) => {
                    let seq = self.next_part_seq();
                    let _ = self.append_part(
                        storage,
                        Some(turn_id),
                        TurnPart::Error {
                            turn_id: turn_id.to_owned(),
                            seq,
                            message: format!("turn exceeded deadline of {} ms", input.deadline.turn_timeout_ms),
                        },
                        prov.first_provider_byte_ms,
                    );
                    prov.state = TurnState::Failed;
                    break;
                }
                maybe_ev = rx.recv() => match maybe_ev {
                    Some(ev) => ev,
                    None => break,
                }
            };

            if self.is_turn_cancelled(turn_id) || *cancel_rx.borrow() {
                self.post_cancel_writes_rejected.fetch_add(1, Ordering::AcqRel);
                prov.state = TurnState::Cancelled;
                break;
            }

            if next_ev.is_first_byte && prov.first_provider_byte_ms.is_none() {
                prov.first_provider_byte_ms = Some(next_ev.received_at_ms);
            }

            match next_ev.chunk {
                ProviderChunk::TextDelta { text } => {
                    assistant_text.push_str(&text);
                    let seq = self.next_part_seq();
                    let emitted = self.append_part(
                        storage,
                        Some(turn_id),
                        TurnPart::TextDelta {
                            turn_id: turn_id.to_owned(),
                            seq,
                            text,
                        },
                        prov.first_provider_byte_ms,
                    )?;
                    if prov.first_ws_part_ms.is_none() {
                        prov.first_ws_part_ms = Some(emitted);
                    }
                }
                ProviderChunk::ThinkingDelta { text } => {
                    let seq = self.next_part_seq();
                    let emitted = self.append_part(
                        storage,
                        Some(turn_id),
                        TurnPart::ThinkingDelta {
                            turn_id: turn_id.to_owned(),
                            seq,
                            text,
                        },
                        prov.first_provider_byte_ms,
                    )?;
                    if prov.first_ws_part_ms.is_none() {
                        prov.first_ws_part_ms = Some(emitted);
                    }
                }
                ProviderChunk::ToolCall {
                    call_id,
                    tool_name,
                    arguments,
                } => {
                    let seq = self.next_part_seq();
                    let emitted = self.append_part(
                        storage,
                        Some(turn_id),
                        TurnPart::ToolCall {
                            turn_id: turn_id.to_owned(),
                            seq,
                            call_id: call_id.clone(),
                            tool_name: tool_name.clone(),
                            arguments: arguments.clone(),
                        },
                        prov.first_provider_byte_ms,
                    )?;
                    if prov.first_ws_part_ms.is_none() {
                        prov.first_ws_part_ms = Some(emitted);
                    }

                    let has_side_effect = self
                        .tools
                        .definition(&tool_name)
                        .is_some_and(|d| d.has_external_side_effect);
                    if let Ok(mut guard) = self.active.lock()
                        && let Some(h) = guard.as_mut()
                    {
                        h.in_flight_calls
                            .push((call_id.clone(), tool_name.clone(), has_side_effect));
                    }

                    let req = ToolCallRequest {
                        call_id: call_id.clone(),
                        turn_id: turn_id.to_owned(),
                        session_id: self.session_id.clone(),
                        tool_name: tool_name.clone(),
                        arguments,
                        caller_access: input.access.clone(),
                        deadline_ms: Some(input.deadline.tool_timeout_ms),
                    };
                    let outcome = self.tools.dispatch(storage, req, cancel_rx.clone()).await;

                    if let Ok(mut guard) = self.active.lock()
                        && let Some(h) = guard.as_mut()
                    {
                        h.in_flight_calls.retain(|(cid, _, _)| cid != &call_id);
                    }

                    // If `cancel_active_turn` already emitted the terminal ToolResult part and fenced
                    // the turn, do not emit a duplicate result or post-cancel write.
                    if self.is_turn_cancelled(turn_id) {
                        prov.state = TurnState::Cancelled;
                        break;
                    }
                    let res_seq = self.next_part_seq();
                    let _ = self.append_part(
                        storage,
                        Some(turn_id),
                        TurnPart::ToolResult {
                            turn_id: turn_id.to_owned(),
                            seq: res_seq,
                            call_id,
                            tool_name,
                            outcome,
                        },
                        prov.first_provider_byte_ms,
                    );
                }
                ProviderChunk::Usage { usage } => {
                    turn_usage.accumulate(&usage);
                    let seq = self.next_part_seq();
                    let _ = self.append_part(
                        storage,
                        Some(turn_id),
                        TurnPart::Usage {
                            turn_id: turn_id.to_owned(),
                            seq,
                            usage,
                        },
                        prov.first_provider_byte_ms,
                    );
                }
                ProviderChunk::Stop { reason } => {
                    stop_reason = reason.clone();
                    let seq = self.next_part_seq();
                    let _ = self.append_part(
                        storage,
                        Some(turn_id),
                        TurnPart::StopReason {
                            turn_id: turn_id.to_owned(),
                            seq,
                            reason,
                        },
                        prov.first_provider_byte_ms,
                    );
                }
                ProviderChunk::Error { message } => {
                    let seq = self.next_part_seq();
                    let _ = self.append_part(
                        storage,
                        Some(turn_id),
                        TurnPart::Error {
                            turn_id: turn_id.to_owned(),
                            seq,
                            message,
                        },
                        prov.first_provider_byte_ms,
                    );
                    prov.state = TurnState::Failed;
                    break;
                }
            }
        }

        if prov.state == TurnState::Streaming {
            prov.state = TurnState::Completed;
        }
        prov.completed_at_ms = Some(wall_now_ms());

        if prov.state == TurnState::Completed && !self.is_turn_cancelled(turn_id) {
            let assistant_entry_id = storage
                .append_message(
                    MAIN_BRANCH,
                    json!({
                        "role": "assistant",
                        "content": assistant_text,
                        "stopReason": stop_reason,
                        "turnId": turn_id,
                    }),
                )
                .map_err(|e| TurnError::Storage(e.to_string()))?;
            let usage_id = storage.next_id();
            let usage_val = serde_json::to_value(&turn_usage).map_err(|e| TurnError::Storage(e.to_string()))?;
            let _ = storage.commit(&[StorageWriteOp::usage_row(
                &usage_id,
                usage_val,
                Some(&assistant_entry_id),
                false,
                Some(json!({ "turnId": turn_id, "model": input.model })),
            )]);
        }

        if !self.is_turn_cancelled(turn_id) {
            let _ = self.persist_provenance(storage, &prov);
            let _ = self.events_tx.send(HarnessStreamEvent::TurnFinished {
                session_id: self.session_id.clone(),
                turn_id: turn_id.to_owned(),
                worker_epoch: storage.epoch(),
                state: prov.state,
                completed_at_ms: prov.completed_at_ms.unwrap_or_else(wall_now_ms),
            });
        }
        Ok(prov)
    }

    /// Reconstructs the full deterministic transcript snapshot from Durable storage.
    pub fn snapshot(&self) -> TurnTranscriptSnapshot {
        let storage = self.storage();
        let mut turns: Vec<TurnProvenance> = storage
            .scan_values(NS_HARNESS_TURN, "")
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| serde_json::from_value::<TurnProvenance>(s.value).ok())
            .collect();
        turns.sort_by_key(|t| t.started_at_ms);

        let parts: Vec<TurnPart> = storage
            .read_list(NS_HARNESS_PARTS, "log", None)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|item| serde_json::from_value::<TurnPart>(item.value).ok())
            .collect();

        let queued_inputs = self.list_queued_inputs(&storage);
        let mut compactions: Vec<CompactionMarker> = storage
            .scan_values(NS_HARNESS_COMPACT, "")
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| serde_json::from_value::<CompactionMarker>(s.value).ok())
            .collect();
        compactions.sort_by_key(|c| c.created_at_ms);

        let mut usage_total = TurnUsage::default();
        for p in &parts {
            if let TurnPart::Usage { usage, .. } = p {
                usage_total.accumulate(usage);
            }
        }

        let (active_state, active_turn_id) = self
            .active
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref().map(|h| {
                    let st = if h.cancelled {
                        TurnState::Cancelled
                    } else if !h.in_flight_calls.is_empty() {
                        TurnState::WaitingTool
                    } else {
                        TurnState::Streaming
                    };
                    (st, Some(h.turn_id.clone()))
                })
            })
            .unwrap_or_else(|| {
                let last_state = turns.last().map_or(TurnState::Idle, |t| t.state);
                (last_state, None)
            });

        TurnTranscriptSnapshot {
            session_id: self.session_id.clone(),
            worker_epoch: self.current_epoch(),
            active_state,
            active_turn_id,
            turns,
            parts,
            queued_inputs,
            compactions,
            usage_total,
            post_cancel_writes_rejected: self.post_cancel_writes_rejected(),
            stale_epoch_writes_rejected: self.fence.stale_rejections(),
        }
    }
}

/// Multi-session `thingHarness` coordinator managing durable `TurnDriver` instances.
pub struct ThingHarness {
    data_dir: PathBuf,
    drivers: RwLock<HashMap<String, Arc<TurnDriver>>>,
    providers: Option<Arc<crate::providers::ProviderRegistry>>,
    rlm: Option<Arc<crate::rlm::ScopedRlmManager>>,
}

impl ThingHarness {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            drivers: RwLock::new(HashMap::new()),
            providers: None,
            rlm: None,
        }
    }

    pub fn with_providers(data_dir: PathBuf, providers: Arc<crate::providers::ProviderRegistry>) -> Self {
        Self {
            data_dir,
            drivers: RwLock::new(HashMap::new()),
            providers: Some(providers),
            rlm: None,
        }
    }

    pub fn with_rlm(mut self, rlm: Arc<crate::rlm::ScopedRlmManager>) -> Self {
        self.rlm = Some(rlm);
        self
    }

    pub fn providers(&self) -> Option<&Arc<crate::providers::ProviderRegistry>> {
        self.providers.as_ref()
    }

    pub fn rlm(&self) -> Option<&Arc<crate::rlm::ScopedRlmManager>> {
        self.rlm.as_ref()
    }

    pub fn driver_for(&self, session_id: &str) -> Result<Arc<TurnDriver>, TurnError> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return Err(TurnError::InvalidRequest("sessionId cannot be empty".to_owned()));
        }
        if let Ok(guard) = self.drivers.read()
            && let Some(existing) = guard.get(trimmed)
        {
            return Ok(Arc::clone(existing));
        }
        let mut guard = self
            .drivers
            .write()
            .map_err(|_| TurnError::Storage("harness drivers lock poisoned".to_owned()))?;
        if let Some(existing) = guard.get(trimmed) {
            return Ok(Arc::clone(existing));
        }
        let db_path = self.data_dir.join("harness").join("turns.sqlite3");
        let driver = Arc::new(TurnDriver::open_file(&db_path, trimmed, ".")?);
        if let Some(rlm) = &self.rlm {
            let _ = rlm.register_tool(driver.tools().as_ref());
        }
        guard.insert(trimmed.to_owned(), Arc::clone(&driver));
        Ok(driver)
    }

    pub fn list_tools(&self, session_id: &str) -> Result<Vec<ToolDefinition>, TurnError> {
        Ok(self.driver_for(session_id)?.tools().definitions())
    }

    pub fn active_sessions(&self) -> Vec<String> {
        self.drivers.read().map_or_default(|g| {
            let mut keys: Vec<String> = g.keys().cloned().collect();
            keys.sort();
            keys
        })
    }

    pub fn summary_map(&self) -> BTreeMap<String, Value> {
        let mut out = BTreeMap::new();
        for sid in self.active_sessions() {
            if let Ok(drv) = self.driver_for(&sid) {
                let snap = drv.snapshot();
                out.insert(
                    sid,
                    json!({
                        "workerEpoch": snap.worker_epoch,
                        "activeState": snap.active_state,
                        "turnCount": snap.turns.len(),
                        "partCount": snap.parts.len(),
                    }),
                );
            }
        }
        out
    }
}

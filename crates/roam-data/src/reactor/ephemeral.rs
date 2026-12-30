//! Built-in `/chord` ephemeral contract wiring live presence, transient `Event` (`0x12`), and chunked binary attachments.

use super::{CallInvocation, CallReply, ChordReactor, ContractDeclaration, chord_wire_error};
use crate::attachments::{AttachmentContext, AttachmentError, AttachmentId, AttachmentStore, ByteRange, UploadSession};
use crate::presence::{PresenceEntry, PresenceError, PresenceKey};
use roam_core::wire::{ChordErrorCode, WireError};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const EPHEMERAL_CONTRACT_NAME: &str = "chord.ephemeral";
pub const EPHEMERAL_DEFAULT_SCOPE: &str = "default";

struct ActiveLinkUpload {
    link_id: u64,
    session: UploadSession,
}

/// Manages per-link chunked attachment uploads so disconnects abort every unfinished staging file.
#[derive(Clone)]
pub struct EphemeralService {
    uploads: Arc<Mutex<HashMap<String, ActiveLinkUpload>>>,
    attachments: Option<AttachmentStore>,
}

impl EphemeralService {
    pub fn new(attachments: Option<AttachmentStore>) -> Self {
        Self {
            uploads: Arc::new(Mutex::new(HashMap::new())),
            attachments,
        }
    }

    pub fn active_uploads(&self) -> usize {
        self.uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub fn abort_link_uploads(&self, link_id: u64) {
        let doomed: Vec<ActiveLinkUpload> = {
            let mut map = self.uploads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let keys: Vec<String> = map
                .iter()
                .filter(|(_, v)| v.link_id == link_id)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter().filter_map(|k| map.remove(&k)).collect()
        };
        for item in doomed {
            drop(item.session.abort());
        }
    }
}

/// Canonical contract declaration for `chord.ephemeral` v1.
///
/// Method indices (alphabetical):
/// 0: `attachment_abort`, 1: `attachment_begin`, 2: `attachment_chunk`, 3: `attachment_delete`,
/// 4: `attachment_finalize`, 5: `attachment_meta`, 6: `attachment_read_range`,
/// 7: `emit_signal`, 8: `presence_clear`, 9: `presence_upsert`.
pub fn ephemeral_contract_declaration() -> ContractDeclaration {
    let obj = json!({"type": "object"});
    let mut decl = ContractDeclaration::remote(EPHEMERAL_CONTRACT_NAME, 1, json!([]))
        .with_state("presence", obj.clone(), json!({}))
        .with_event("signal", obj.clone());
    let methods = [
        "attachment_abort",
        "attachment_begin",
        "attachment_chunk",
        "attachment_delete",
        "attachment_finalize",
        "attachment_meta",
        "attachment_read_range",
        "emit_signal",
        "presence_clear",
        "presence_upsert",
    ];
    for m in methods {
        decl = decl.with_method(m, obj.clone(), obj.clone());
    }
    let mut all_members: Vec<String> = vec!["presence".into(), "signal".into()];
    all_members.extend(methods.into_iter().map(str::to_owned));
    decl.with_tick("all", all_members)
}

type SyncMethodFn = fn(&ChordReactor, &EphemeralService, &str, CallInvocation) -> CallReply;

const EPHEMERAL_METHODS: [(&str, SyncMethodFn); 10] = [
    ("presence_upsert", |r, _, s, inv| handle_presence_upsert(r, s, inv)),
    ("presence_clear", |r, _, s, inv| handle_presence_clear(r, s, inv)),
    ("emit_signal", |r, _, _, inv| handle_emit_signal(r, inv)),
    ("attachment_begin", |_, svc, s, inv| {
        handle_attachment_begin(svc, s, inv)
    }),
    ("attachment_chunk", |_, svc, _, inv| handle_attachment_chunk(svc, inv)),
    ("attachment_finalize", |_, svc, _, inv| {
        handle_attachment_finalize(svc, inv)
    }),
    ("attachment_abort", |_, svc, _, inv| handle_attachment_abort(svc, inv)),
    ("attachment_read_range", |_, svc, s, inv| {
        handle_attachment_read_range(svc, s, inv)
    }),
    ("attachment_meta", |_, svc, s, inv| handle_attachment_meta(svc, s, inv)),
    ("attachment_delete", |_, svc, s, inv| {
        handle_attachment_delete(svc, s, inv)
    }),
];

/// Register the `chord.ephemeral` contract, presence view bridge, event emitter, and attachment handlers.
pub fn register_ephemeral_contract(
    reactor: &ChordReactor,
    default_scope: &str,
    attachments: Option<AttachmentStore>,
) -> (ContractDeclaration, EphemeralService) {
    let contract = ephemeral_contract_declaration();
    reactor.register_contract(contract.clone());
    reactor.link_presence_view(default_scope, EPHEMERAL_CONTRACT_NAME, "presence");

    let service = EphemeralService::new(attachments);
    let teardown_svc = service.clone();
    reactor.on_teardown(Arc::new(move |link_id| teardown_svc.abort_link_uploads(link_id)));

    bind_method_table(reactor, &service, Arc::from(default_scope));
    (contract, service)
}

fn bind_method_table(reactor: &ChordReactor, service: &EphemeralService, scope: Arc<str>) {
    for (name, handler) in EPHEMERAL_METHODS {
        let r = reactor.clone();
        let svc = service.clone();
        let sc = scope.clone();
        reactor.register_method(
            EPHEMERAL_CONTRACT_NAME,
            name,
            Arc::new(move |inv: CallInvocation| {
                let r = r.clone();
                let svc = svc.clone();
                let sc = sc.clone();
                Box::pin(async move { handler(&r, &svc, &sc, inv) })
            }),
        );
    }
}

fn handle_presence_upsert(reactor: &ChordReactor, default_scope: &str, inv: CallInvocation) -> CallReply {
    let args = inv.args.unwrap_or_else(|| json!({}));
    let scope = args.get("scope").and_then(Value::as_str).unwrap_or(default_scope);
    let cursor_id = args.get("cursor_id").and_then(Value::as_str).unwrap_or("cursor");
    let ttl_ms = args.get("ttl_ms").and_then(Value::as_u64).unwrap_or(30_000);
    let payload = args.get("payload").cloned().unwrap_or(Value::Null);
    let entry = args
        .get("entry")
        .and_then(|v| serde_json::from_value::<PresenceEntry>(v.clone()).ok());
    let key = PresenceKey::new(scope, inv.link_id, cursor_id);

    match reactor.upsert_presence(key, payload, ttl_ms, entry) {
        Ok(change) => CallReply::Value(Some(json!({ "ok": true, "link_id": inv.link_id, "change": change }))),
        Err(err) => CallReply::Error(map_presence_err(err)),
    }
}

fn handle_presence_clear(reactor: &ChordReactor, default_scope: &str, inv: CallInvocation) -> CallReply {
    let args = inv.args.unwrap_or_else(|| json!({}));
    let scope = args.get("scope").and_then(Value::as_str).unwrap_or(default_scope);
    let cursor_id = args.get("cursor_id").and_then(Value::as_str).unwrap_or("cursor");
    let cleared = reactor
        .clear_presence(&PresenceKey::new(scope, inv.link_id, cursor_id))
        .is_some();
    CallReply::Value(Some(json!({ "ok": true, "cleared": cleared })))
}

fn handle_emit_signal(reactor: &ChordReactor, inv: CallInvocation) -> CallReply {
    let args = inv.args.unwrap_or_else(|| json!({}));
    let payload = args.get("payload").cloned().unwrap_or(Value::Null);
    let at_ms = args.get("at_ms").and_then(Value::as_u64).unwrap_or(0);
    match reactor.emit_event(EPHEMERAL_CONTRACT_NAME, "signal", Some(inv.link_id), payload, at_ms) {
        Ok(frame) => CallReply::Value(Some(json!({ "ok": true, "seq": frame.seq, "channel": frame.channel }))),
        Err(err) => CallReply::Error(chord_wire_error(ChordErrorCode::Invalid, None, err.to_string())),
    }
}

fn attachment_ctx(args: &Value, default_scope: &str) -> AttachmentContext {
    let scope = args.get("scope").and_then(Value::as_str).unwrap_or(default_scope);
    let principal = args.get("principal").and_then(Value::as_str).map(ToOwned::to_owned);
    AttachmentContext::new(scope, principal)
}

fn with_store_id(
    svc: &EphemeralService,
    default_scope: &str,
    inv: CallInvocation,
    op: impl FnOnce(&AttachmentStore, &AttachmentContext, &AttachmentId, &Value) -> Result<CallReply, AttachmentError>,
) -> CallReply {
    let Some(store) = &svc.attachments else {
        return CallReply::Error(chord_wire_error(
            ChordErrorCode::Unavailable,
            None,
            "attachment store not configured",
        ));
    };
    let args = inv.args.unwrap_or_else(|| json!({}));
    let Some(raw) = args.get("id").and_then(Value::as_str) else {
        return CallReply::Error(chord_wire_error(ChordErrorCode::Invalid, None, "missing id"));
    };
    let id = match AttachmentId::parse(raw) {
        Ok(id) => id,
        Err(err) => return CallReply::Error(map_attachment_err(err)),
    };
    let ctx = attachment_ctx(&args, default_scope);
    match op(store, &ctx, &id, &args) {
        Ok(reply) => reply,
        Err(err) => CallReply::Error(map_attachment_err(err)),
    }
}

fn take_owned_upload(svc: &EphemeralService, args: &Value, link_id: u64) -> Result<ActiveLinkUpload, WireError> {
    let upload_id = args
        .get("upload_id")
        .and_then(Value::as_str)
        .ok_or_else(|| chord_wire_error(ChordErrorCode::Invalid, None, "missing upload_id"))?;
    let mut map = svc.uploads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match map.get(upload_id) {
        Some(entry) if entry.link_id != link_id => Err(chord_wire_error(
            ChordErrorCode::Forbidden,
            None,
            "upload owned by another link",
        )),
        Some(_) => map
            .remove(upload_id)
            .ok_or_else(|| chord_wire_error(ChordErrorCode::Gone, None, format!("unknown upload_id '{upload_id}'"))),
        None => Err(chord_wire_error(
            ChordErrorCode::Gone,
            None,
            format!("unknown upload_id '{upload_id}'"),
        )),
    }
}

fn handle_attachment_begin(svc: &EphemeralService, default_scope: &str, inv: CallInvocation) -> CallReply {
    let Some(store) = &svc.attachments else {
        return CallReply::Error(chord_wire_error(
            ChordErrorCode::Unavailable,
            None,
            "attachment store not configured",
        ));
    };
    let args = inv.args.unwrap_or_else(|| json!({}));
    let session = match store.begin_upload(
        &attachment_ctx(&args, default_scope),
        args.get("content_type")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream"),
        args.get("expected_sha256")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        args.get("declared_size").and_then(Value::as_u64),
        args.get("now_ms").and_then(Value::as_u64).unwrap_or(0),
    ) {
        Ok(session) => session,
        Err(err) => return CallReply::Error(map_attachment_err(err)),
    };
    let upload_id = session.upload_id().to_owned();
    svc.uploads
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            upload_id.clone(),
            ActiveLinkUpload {
                link_id: inv.link_id,
                session,
            },
        );
    CallReply::Value(Some(json!({ "ok": true, "upload_id": upload_id })))
}

fn handle_attachment_chunk(svc: &EphemeralService, inv: CallInvocation) -> CallReply {
    let args = inv.args.unwrap_or_else(|| json!({}));
    let Some(upload_id) = args.get("upload_id").and_then(Value::as_str) else {
        return CallReply::Error(chord_wire_error(ChordErrorCode::Invalid, None, "missing upload_id"));
    };
    let chunk: &[u8] = inv
        .segments
        .as_deref()
        .and_then(|segs| segs.first())
        .map_or(&[], Vec::as_slice);

    let mut map = svc.uploads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(active) = map.get_mut(upload_id) else {
        return CallReply::Error(chord_wire_error(
            ChordErrorCode::Gone,
            None,
            format!("unknown upload_id '{upload_id}'"),
        ));
    };
    if active.link_id != inv.link_id {
        return CallReply::Error(chord_wire_error(
            ChordErrorCode::Forbidden,
            None,
            "upload owned by another link",
        ));
    }
    match active.session.write_chunk(chunk) {
        Ok(bytes_written) => CallReply::Value(Some(json!({ "ok": true, "bytes_written": bytes_written }))),
        Err(err) => {
            map.remove(upload_id);
            CallReply::Error(map_attachment_err(err))
        }
    }
}

fn handle_attachment_finalize(svc: &EphemeralService, inv: CallInvocation) -> CallReply {
    let args = inv.args.unwrap_or_else(|| json!({}));
    let active = match take_owned_upload(svc, &args, inv.link_id) {
        Ok(active) => active,
        Err(err) => return CallReply::Error(err),
    };
    match active.session.finalize() {
        Ok((id, meta)) => CallReply::Value(Some(json!({ "ok": true, "id": id.as_str(), "meta": meta }))),
        Err(err) => CallReply::Error(map_attachment_err(err)),
    }
}

fn handle_attachment_abort(svc: &EphemeralService, inv: CallInvocation) -> CallReply {
    let args = inv.args.unwrap_or_else(|| json!({}));
    match take_owned_upload(svc, &args, inv.link_id) {
        Ok(active) => {
            drop(active.session.abort());
            CallReply::Value(Some(json!({ "ok": true, "aborted": true })))
        }
        Err(err) => CallReply::Error(err),
    }
}

fn handle_attachment_read_range(svc: &EphemeralService, default_scope: &str, inv: CallInvocation) -> CallReply {
    with_store_id(svc, default_scope, inv, |store, ctx, id, args| {
        let start = args.get("start").and_then(Value::as_u64).unwrap_or(0);
        let end = args.get("end").and_then(Value::as_u64).unwrap_or(0);
        let bytes = store.read_range(ctx, id, ByteRange::new(start, end))?;
        Ok(CallReply::ValueWithSegments {
            value: Some(json!({ "ok": true, "start": start, "end": end, "len": bytes.len() })),
            segments: vec![bytes],
        })
    })
}

fn handle_attachment_meta(svc: &EphemeralService, default_scope: &str, inv: CallInvocation) -> CallReply {
    with_store_id(svc, default_scope, inv, |store, ctx, id, _| {
        let meta = store.metadata(ctx, id)?;
        Ok(CallReply::Value(Some(json!({ "ok": true, "meta": meta }))))
    })
}

fn handle_attachment_delete(svc: &EphemeralService, default_scope: &str, inv: CallInvocation) -> CallReply {
    with_store_id(svc, default_scope, inv, |store, ctx, id, _| {
        let deleted = store.delete(ctx, id)?;
        Ok(CallReply::Value(Some(json!({ "ok": true, "deleted": deleted }))))
    })
}

fn map_presence_err(err: PresenceError) -> WireError {
    let code = match err {
        PresenceError::PayloadTooLarge { .. } => ChordErrorCode::TooLarge,
        PresenceError::ScopeCapacityExceeded { .. } | PresenceError::ScopeLimitExceeded { .. } => {
            ChordErrorCode::Unavailable
        }
        _ => ChordErrorCode::Invalid,
    };
    chord_wire_error(code, None, err.to_string())
}

fn map_attachment_err(err: AttachmentError) -> WireError {
    let code = match err {
        AttachmentError::Unauthorized(_) => ChordErrorCode::Forbidden,
        AttachmentError::NotFound(_) => ChordErrorCode::Gone,
        AttachmentError::MaxBytesExceeded { .. } | AttachmentError::ChunkTooLarge { .. } => ChordErrorCode::TooLarge,
        AttachmentError::TooManyConcurrentUploads { .. } => ChordErrorCode::Unavailable,
        _ => ChordErrorCode::Invalid,
    };
    chord_wire_error(code, None, err.to_string())
}

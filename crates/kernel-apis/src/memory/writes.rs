use super::{
    ErrorCode, MemoryError, MemoryService, Quote, RECEIPT_STATUSES, Result, check_abort,
    evidence_class_of, evidence_refs, gate_decision, hash, require_text, same_tags,
    scope_of, split_evidence,
};
use crate::memory_records::{IndexEntry, Typed, content_cap, typed_fields};
use crate::util::JsonExt;
use kernel::Signal;
use ultron_json::{JsonMap, JsonValue};

impl MemoryService {
    /// The content of the mental model `id`, created from `query` over the memories tagged `tags` on first use.
    pub(super) fn brief(
        &self,
        id: &str,
        name: &str,
        query: &str,
        tags: &[String],
        signal: &Signal,
    ) -> Result<Option<JsonValue>> {
        let model = self
            .backend
            .mental_model(id, signal)
            .map_err(|error| MemoryError::of(&error))?;
        if model.is_null() {
            let trigger = json!({
                "refresh_after_consolidation": true,
                "min_refresh_interval_seconds": 3600,
                "mode": "delta",
                "budget": "low",
                "tags_match": "any_strict",
                "exclude_mental_models": true,
            });
            let request = json!({
                "id": id,
                "name": name,
                "source_query": query,
                "tags": tags.to_vec(),
                "max_tokens": 1024,
                "trigger": trigger,
            });
            self.backend
                .create_mental_model(&request, signal)
                .map_err(|error| MemoryError::of(&error))?;
            return Ok(None);
        }
        let content = model
            .get("content")
            .and_then(JsonValue::as_str)
            .map(jsrt::string::trim);
        Ok(content.filter(|content| !content.is_empty()).map(|content| {
            let refreshed_at = model
                .get("last_refreshed_at")
                .cloned()
                .unwrap_or(JsonValue::Null);
            let mut brief = json!({
                "id": id,
                "content": content,
                "refreshedAt": refreshed_at,
            });
            if let Some(writer) = model.get("writer").and_then(JsonValue::as_str) {
                brief.set("writer", writer.into());
            }
            brief
        }))
    }
}

struct ProposeInputs<'a> {
    text: &'a str,
    scope: &'static str,
    refs: Vec<JsonValue>,
    quotes: Vec<Quote>,
    class: String,
    typed: Option<Typed>,
    tags: Vec<String>,
}

fn retain_start_fields(
    memory_id: Option<&str>,
    scope: &str,
    text: &str,
    evidence: &[JsonValue],
    class: &str,
    previous: Option<&JsonValue>,
) -> Vec<(&'static str, JsonValue)> {
    let mut fields = Vec::new();
    if let Some(memory_id) = memory_id {
        fields.push(("memoryId", JsonValue::from(memory_id)));
    }
    fields.extend([
        ("scope", JsonValue::from(scope)),
        ("textHash", hash(text).into()),
        ("evidence", JsonValue::Array(evidence.to_vec())),
        ("evidenceClass", class.into()),
    ]);
    if let Some(previous) = previous {
        fields.push(("supersedes", previous.at("id").clone()));
    }
    fields
}

fn build_retain_metadata(
    id: &str,
    class: &str,
    typed: Option<&Typed>,
    quotes: &[Quote],
    evidence: &[JsonValue],
) -> JsonValue {
    let mut metadata = json!({"ultron_operation": id, "ultron_evidence_class": class});
    if let Some(typed) = typed {
        metadata.set("ultron_type", typed.kind.clone().into());
        metadata.set("ultron_situation", typed.situation.clone().into());
        if let Some(key) = &typed.key {
            metadata.set("ultron_key", key.clone().into());
        }
    }
    if !quotes.is_empty() {
        let quotes: Vec<JsonValue> = quotes
            .iter()
            .map(|quote| json!({"path": quote.path, "quote": quote.quote}))
            .collect();
        metadata.set("ultron_quotes", JsonValue::Array(quotes).to_string().into());
    }
    let spans: Vec<&JsonValue> = evidence
        .iter()
        .map(|item| item.at("ref"))
        .filter(|r| r.as_str().is_some_and(|r| r.starts_with("session://")))
        .collect();
    if !spans.is_empty() {
        metadata.set("ultron_spans", json!(spans).to_string().into());
    }
    metadata
}

fn parse_operation_ids(response: &JsonValue) -> Result<Vec<JsonValue>> {
    let response_id = response.at("operation_id").as_str();
    let ids: Vec<JsonValue> = match response.get("operation_ids") {
        None | Some(JsonValue::Null) => {
            response_id.map_or_else(Default::default, |id| vec![JsonValue::from(id)])
        }
        Some(JsonValue::Array(ids)) => ids.clone(),
        Some(_) => Vec::new(),
    };
    if ids.is_empty()
        || !ids.iter().all(super::nonempty)
        || response_id.is_some_and(|response_id| {
            !ids.iter().any(|id| id.as_str() == Some(response_id))
        })
    {
        return Err(MemoryError::code(ErrorCode::InvalidResponse));
    }
    let mut unique: Vec<JsonValue> = Vec::new();
    for id in ids {
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    Ok(unique)
}

fn resolve_receipts_state(receipts: &[(String, String)]) -> &'static str {
    let has = |status: &str| receipts.iter().any(|(_, s)| s == status);
    if has("not_found") {
        "unknown"
    } else if has("pending") || has("processing") {
        "accepted"
    } else if has("failed") {
        "failed"
    } else if has("cancelled") {
        "cancelled"
    } else {
        "stored"
    }
}

impl MemoryService {
    fn parse_propose_inputs<'a>(&self, payload: &'a JsonMap) -> Result<ProposeInputs<'a>> {
        let text = payload.get("text").unwrap_or(&JsonValue::Null);
        require_text(text)?;
        let text = text.as_str().unwrap_or("");
        let scope = scope_of(payload.get("scope").unwrap_or(&json!("session")))?;
        let (evidence, quotes) =
            split_evidence(payload.get("evidence").unwrap_or(&JsonValue::Null))?;
        let refs = evidence_refs(&evidence)?;
        let class = evidence_class_of(payload.get("evidenceClass"), "hypothesis")?;
        let typed = typed_fields(payload, text)?;
        let tags = self.tags(scope)?;
        Ok(ProposeInputs {
            text,
            scope,
            refs,
            quotes,
            class,
            typed,
            tags,
        })
    }

    pub fn propose(&self, payload: &JsonMap, signal: &Signal) -> Result<JsonValue> {
        let inputs = self.parse_propose_inputs(payload)?;
        self.load()?;

        let existing = match inputs.typed.as_ref().and_then(|typed| typed.key.as_deref()) {
            Some(key) => self
                .records
                .by_key(key, inputs.scope, &self.filters)
                .map_err(|_| MemoryError::code(ErrorCode::StoreError))?,
            None => None,
        };

        let Some(entry) = existing else {
            let written = self.retain(
                "propose",
                None,
                inputs.text,
                inputs.refs,
                &inputs.quotes,
                &inputs.class,
                inputs.scope,
                inputs.tags,
                inputs.typed.as_ref(),
                signal,
            )?;
            return Ok(self.index_written(written, inputs.typed.as_ref(), inputs.text));
        };

        let kind = if self.journal_owns(&entry.id) {
            "correct"
        } else {
            "propose"
        };
        let memory_id = entry.id;
        let written = self.locked(&memory_id, || {
            self.retain(
                kind,
                Some(&memory_id),
                inputs.text,
                inputs.refs,
                &inputs.quotes,
                &inputs.class,
                inputs.scope,
                inputs.tags,
                inputs.typed.as_ref(),
                signal,
            )
        })?;
        Ok(self.index_written(written, inputs.typed.as_ref(), inputs.text))
    }

    pub fn correct(&self, payload: &JsonMap, signal: &Signal) -> Result<JsonValue> {
        let id = payload.get("id").cloned().unwrap_or(JsonValue::Null);
        let text = payload.get("text").cloned().unwrap_or(JsonValue::Null);
        require_text(&text)?;
        let (evidence, quotes) =
            split_evidence(payload.get("evidence").unwrap_or(&JsonValue::Null))?;
        let refs = evidence_refs(&evidence)?;
        let class = evidence_class_of(payload.get("evidenceClass"), "user_statement")?;
        self.load()?;
        let (scope, tags) = self.owned(&id)?;
        let memory_id = id.as_str().unwrap_or("").to_string();
        let text = text.as_str().unwrap_or("");
        let typed = self.indexed(&memory_id).map(|entry| entry.typed);
        if typed
            .as_ref()
            .is_some_and(|typed| text.len() > content_cap(&typed.kind))
        {
            return Err(MemoryError::code(ErrorCode::InvalidInput));
        }
        let written = self.locked(&memory_id, || {
            self.retain(
                "correct",
                Some(&memory_id),
                text,
                refs,
                &quotes,
                &class,
                &scope,
                tags,
                typed.as_ref(),
                signal,
            )
        })?;
        Ok(self.index_written(written, typed.as_ref(), text))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal wiring helper; parameters match distinct caller inputs"
    )]
    fn screen_retain(
        &self,
        id: &str,
        text: &str,
        evidence: &[JsonValue],
        scope: &str,
        typed: Option<&Typed>,
        quotes: &[Quote],
        signal: &Signal,
    ) -> Result<Option<JsonValue>> {
        let mut request = json!({
            "action": "retain",
            "text": text,
            "evidence": evidence.to_vec(),
            "scope": scope,
        });
        let mut screened: Vec<String> = typed.map(Typed::screened).into_iter().collect();
        screened.extend(quotes.iter().map(|quote| quote.quote.clone()));
        if !screened.is_empty() {
            request.set("situation", screened.join("\n").into());
        }
        let decision = gate_decision(
            &(self.gate)(&request, signal)
                .map_err(|_| MemoryError::code(ErrorCode::OperationError))?,
            false,
        )?;
        check_abort(signal)?;
        self.update(id, vec![("gate", decision.clone())])?;
        match decision.at("action").as_str() {
            Some("keep") => Ok(None),
            Some("skip") => self.update(id, vec![("state", "skipped".into())]).map(Some),
            _ => self
                .update(id, vec![("state", "sensitive".into())])
                .map(Some),
        }
    }

    fn finish_retain_response(&self, id: &str, response: &JsonValue) -> Result<JsonValue> {
        if !response.is_object()
            || response.at("success").as_bool() != Some(true)
            || !response.at("async").is_boolean()
        {
            return Err(MemoryError::code(ErrorCode::InvalidResponse));
        }
        if response.at("async").as_bool() == Some(false) {
            return self.update(
                id,
                vec![("state", "stored".into()), ("operationIds", json!([]))],
            );
        }
        let unique = parse_operation_ids(response)?;
        self.update(
            id,
            vec![
                ("state", "accepted".into()),
                ("operationIds", JsonValue::Array(unique)),
            ],
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal wiring helper; parameters match distinct caller inputs"
    )]
    fn send_retain_backend(
        &self,
        id: &str,
        memory_id: &str,
        text: &str,
        evidence: &[JsonValue],
        quotes: &[Quote],
        class: &str,
        tags: &[String],
        typed: Option<&Typed>,
        signal: &Signal,
    ) -> Result<JsonValue> {
        if !self.backend.supports("retain") {
            return Err(MemoryError::code(ErrorCode::UnsupportedApi));
        }
        self.update(
            id,
            vec![
                ("memoryId", memory_id.into()),
                ("tags", json!(tags.to_vec())),
                ("operationIds", json!([id])),
                ("phase", "backend".into()),
            ],
        )?;
        jsrt::sync::lock(&self.inner).reuse.clear();
        check_abort(signal)?;
        let metadata = build_retain_metadata(id, class, typed, quotes, evidence);
        let mut request = json!({
            "async": true,
            "operation_id": id,
            "items": [{
                "content": text,
                "document_id": memory_id,
                "tags": tags.to_vec(),
                "observation_scopes": [tags.to_vec()],
                "update_mode": "replace",
                "metadata": metadata,
            }],
        });
        let files = self.quoted_files(quotes);
        if !files.is_empty()
            && let Some(first) = request
                .get_mut("items")
                .and_then(JsonValue::as_array_mut)
                .and_then(|items| items.get_mut(0))
        {
            first.set("evidence", JsonValue::Array(files));
        }
        let response = self
            .backend
            .retain(&request, signal)
            .map_err(|error| MemoryError::of(&error))?;
        check_abort(signal)?;
        self.finish_retain_response(id, &response)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal wiring helper; parameters match distinct caller inputs"
    )]
    fn retain(
        &self,
        kind: &str,
        memory_id: Option<&str>,
        text: &str,
        evidence: Vec<JsonValue>,
        quotes: &[Quote],
        class: &str,
        scope: &str,
        tags: Vec<String>,
        typed: Option<&Typed>,
        signal: &Signal,
    ) -> Result<JsonValue> {
        let previous = memory_id
            .filter(|_| kind == "correct")
            .and_then(|id| Self::current_claim(&jsrt::sync::lock(&self.inner).records, id));
        let fields = retain_start_fields(
            memory_id,
            scope,
            text,
            &evidence,
            class,
            previous.as_ref(),
        );
        let id = self.start(kind, fields)?;
        self.attempt(&id, signal, || {
            if let Some(memory_id) = memory_id.filter(|_| kind == "correct") {
                self.editable(memory_id)?;
            }
            if let Some(early) =
                self.screen_retain(&id, text, &evidence, scope, typed, quotes, signal)?
            {
                return Ok(early);
            }
            let memory_id = memory_id.map_or_else(jsrt::random::uuid_v4, str::to_string);
            self.send_retain_backend(
                &id, &memory_id, text, &evidence, quotes, class, &tags, typed, signal,
            )
        })
    }

    pub fn forget(&self, payload: &JsonMap, signal: &Signal) -> Result<JsonValue> {
        let id = payload.get("id").cloned().unwrap_or(JsonValue::Null);
        self.load()?;
        let (scope, tags) = self.owned(&id)?;
        let memory_id = id.as_str().unwrap_or("").to_string();
        let outcome = self.forget_owned(&memory_id, scope, tags, signal);
        if Self::withdrawn(&jsrt::sync::lock(&self.inner).records, &memory_id)
            && self.indexed(&memory_id).is_some()
        {
            let _ = self.records.remove(&memory_id);
        }
        outcome
    }

    fn delete_in_backend(
        &self,
        op: &str,
        memory_id: &str,
        signal: &Signal,
    ) -> Result<JsonValue> {
        self.editable(memory_id)?;
        if !self.backend.supports("delete") {
            return Err(MemoryError::code(ErrorCode::UnsupportedApi));
        }
        self.update(op, vec![("phase", "backend".into())])?;
        jsrt::sync::lock(&self.inner).reuse.clear();
        check_abort(signal)?;
        let response = self
            .backend
            .delete(memory_id, signal)
            .map_err(|error| MemoryError::of(&error))?;
        check_abort(signal)?;
        if !response.is_object()
            || response.at("success").as_bool() != Some(true)
            || response.at("document_id").as_str() != Some(memory_id)
        {
            return Err(MemoryError::code(ErrorCode::InvalidResponse));
        }
        self.update(op, vec![("state", "forgotten".into())])
    }

    fn forget_owned(
        &self,
        memory_id: &str,
        scope: String,
        tags: Vec<String>,
        signal: &Signal,
    ) -> Result<JsonValue> {
        let memory_id = memory_id.to_string();
        self.locked(&memory_id, || {
            let op = self.start(
                "forget",
                vec![
                    ("memoryId", memory_id.clone().into()),
                    ("scope", scope.clone().into()),
                    ("tags", json!(tags.to_vec())),
                ],
            )?;
            self.attempt(&op, signal, || {
                self.delete_in_backend(&op, &memory_id, signal)
            })
        })
    }

    pub fn get(&self, payload: &JsonMap, signal: &Signal) -> Result<JsonValue> {
        let id = payload.get("id").cloned().unwrap_or(JsonValue::Null);
        self.load()?;
        let memory_id = id.as_str().unwrap_or("").to_string();
        let entry = self.indexed(&memory_id);
        let (scope, tags) = match (self.owned(&id), &entry) {
            (Ok(owned), _) => owned,
            (Err(error), Some(entry)) if error.code == ErrorCode::UnknownMemory => {
                return self.get_indexed(entry, signal);
            }
            (Err(error), None) if error.code == ErrorCode::UnknownMemory => {
                return self.get_from_backend(&memory_id, signal);
            }
            (Err(error), _) => return Err(error),
        };
        let mut read = self.get_owned(&memory_id, scope, tags, signal)?;
        if let Some(entry) = entry {
            read.set("record", entry.typed.to_json());
        }
        Ok(read)
    }

    fn get_from_backend(&self, memory_id: &str, signal: &Signal) -> Result<JsonValue> {
        check_abort(signal)?;
        if !self.backend.supports("get") {
            return Err(MemoryError::code(ErrorCode::UnsupportedApi));
        }
        let document = self.backend.get(memory_id, signal).map_err(|error| {
            let err = MemoryError::of(&error);
            if matches!(err.code, ErrorCode::UnknownMemory | ErrorCode::HttpError) {
                MemoryError::code(ErrorCode::UnknownMemory)
            } else {
                err
            }
        })?;
        check_abort(signal)?;
        if !document.is_object()
            || document.at("id").as_str() != Some(memory_id)
            || !(document.at("original_text").is_null()
                || document.at("original_text").is_string())
        {
            return Err(MemoryError::code(ErrorCode::InvalidResponse));
        }
        let Some(scope) = super::dispatch::SCOPES.iter().copied().find(|scope| {
            self.tags(scope)
                .is_ok_and(|own| same_tags(document.at("tags"), &own))
        }) else {
            return Err(MemoryError::code(ErrorCode::UnknownMemory));
        };
        Ok(json!({
            "id": memory_id,
            "scope": scope,
            "state": "stored",
            "operation": null,
            "content": document.at("original_text"),
        }))
    }

    /// `get` of an indexed record whose propose is not in this session's journal.
    fn get_indexed(&self, entry: &IndexEntry, signal: &Signal) -> Result<JsonValue> {
        check_abort(signal)?;
        if !self.backend.supports("get") {
            return Err(MemoryError::code(ErrorCode::UnsupportedApi));
        }
        let document = self
            .backend
            .get(&entry.id, signal)
            .map_err(|error| MemoryError::of(&error))?;
        check_abort(signal)?;
        if !document.is_object()
            || document.at("id").as_str() != Some(entry.id.as_str())
            || !same_tags(document.at("tags"), &entry.tags)
            || !(document.at("original_text").is_null()
                || document.at("original_text").is_string())
        {
            return Err(MemoryError::code(ErrorCode::InvalidResponse));
        }
        Ok(json!({
            "id": entry.id, "scope": entry.scope, "state": "stored", "operation": null,
            "content": document.at("original_text"), "record": entry.typed.to_json(),
        }))
    }

    fn poll_pending_operations(
        &self,
        op: &str,
        current: &JsonValue,
        signal: &Signal,
    ) -> Result<JsonValue> {
        let ids: Vec<String> = current
            .at("operationIds")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str().map(str::to_string))
            .collect();
        self.update(op, vec![("phase", "backend".into())])?;
        let mut receipts = Vec::new();
        for operation_id in &ids {
            check_abort(signal)?;
            let receipt = self
                .backend
                .operation(operation_id, signal)
                .map_err(|error| MemoryError::of(&error))?;
            check_abort(signal)?;
            let status = receipt
                .at("status")
                .as_str()
                .filter(|status| RECEIPT_STATUSES.contains(status));
            let Some(status) = status.filter(|_| {
                receipt.at("operation_id").as_str() == Some(operation_id.as_str())
            }) else {
                return Err(MemoryError::code(ErrorCode::InvalidResponse));
            };
            receipts.push((operation_id.clone(), status.to_string()));
        }
        let state = resolve_receipts_state(&receipts);
        let receipts: Vec<JsonValue> = receipts
            .iter()
            .map(|(id, status)| json!({"id": id, "status": status}))
            .collect();
        let current_id = current.at("id").as_str().unwrap_or("").to_string();
        self.update(
            &current_id,
            vec![
                ("state", state.into()),
                ("receipts", JsonValue::Array(receipts)),
            ],
        )
    }

    fn valid_document(document: &JsonValue, memory_id: &str, tags: &[String]) -> bool {
        document.is_object()
            && document.at("id").as_str() == Some(memory_id)
            && same_tags(document.at("tags"), tags)
            && (document.at("original_text").is_null()
                || document.at("original_text").is_string())
    }

    fn fetch_stored_content(
        &self,
        op: &str,
        memory_id: &str,
        tags: &[String],
        signal: &Signal,
    ) -> Result<JsonValue> {
        if !self.backend.supports("get") {
            return Err(MemoryError::code(ErrorCode::UnsupportedApi));
        }
        self.update(op, vec![("phase", "backend".into())])?;
        check_abort(signal)?;
        let document = self
            .backend
            .get(memory_id, signal)
            .map_err(|error| MemoryError::of(&error))?;
        check_abort(signal)?;
        if !Self::valid_document(&document, memory_id, tags) {
            return Err(MemoryError::code(ErrorCode::InvalidResponse));
        }
        Ok(document.at("original_text").clone())
    }

    fn read_owned_record(
        &self,
        op: &str,
        memory_id: &str,
        scope: &str,
        tags: &[String],
        signal: &Signal,
    ) -> Result<JsonValue> {
        let mut current = Self::latest(&jsrt::sync::lock(&self.inner).records, memory_id)?;
        if current.at("state").as_str() == Some("forgotten") {
            return Err(MemoryError::code(ErrorCode::Forgotten));
        }
        if matches!(current.at("state").as_str(), Some("accepted" | "unknown"))
            && current.at("kind").as_str() != Some("forget")
            && self.backend.supports("operation")
        {
            current = self.poll_pending_operations(op, &current, signal)?;
        }
        let content = if current.at("state").as_str() == Some("stored") {
            self.fetch_stored_content(op, memory_id, tags, signal)?
        } else {
            JsonValue::Null
        };
        self.update(
            op,
            vec![
                ("state", "read".into()),
                ("observedState", current.at("state").clone()),
            ],
        )?;
        Ok(json!({
            "id": memory_id,
            "scope": scope,
            "state": current.at("state"),
            "operation": current,
            "content": content,
        }))
    }

    fn get_owned(
        &self,
        memory_id: &str,
        scope: String,
        tags: Vec<String>,
        signal: &Signal,
    ) -> Result<JsonValue> {
        let memory_id = memory_id.to_string();
        self.locked(&memory_id, || {
            let op = self.start(
                "get",
                vec![
                    ("memoryId", memory_id.clone().into()),
                    ("scope", scope.clone().into()),
                ],
            )?;
            self.attempt(&op, signal, || {
                self.read_owned_record(&op, &memory_id, &scope, &tags, signal)
            })
        })
    }
}

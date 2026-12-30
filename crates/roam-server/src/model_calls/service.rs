use super::provider::{
    GeneratedImageBytes, HttpModelToolProvider, ModelToolProvider, validate_classification_answers,
    validate_image_output,
};
use super::store::{ModelCallStore, StoredBlob};
use super::types::{
    ClassifyRequest, CostConsent, DEFAULT_MAX_PROMPT_BYTES, ImageGenRequest, ModelCallError, ModelCallOutcome,
    ModelCallRecord, ModelCallStatus, ModelCallUsage, ModelCapability, ModelEndpointSpec,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

pub struct ModelCallService {
    store: RwLock<ModelCallStore>,
    provider: Arc<dyn ModelToolProvider>,
    cancels: Mutex<HashMap<String, watch::Sender<bool>>>,
}

impl ModelCallService {
    pub fn open(base_dir: &Path) -> Result<Self, ModelCallError> {
        Self::open_with_provider(base_dir, Arc::new(HttpModelToolProvider::default()))
    }

    pub fn open_with_provider(base_dir: &Path, provider: Arc<dyn ModelToolProvider>) -> Result<Self, ModelCallError> {
        let store = ModelCallStore::open(base_dir)?;
        Ok(Self {
            store: RwLock::new(store),
            provider,
            cancels: Mutex::new(HashMap::new()),
        })
    }

    fn read_store(&self) -> Result<RwLockReadGuard<'_, ModelCallStore>, ModelCallError> {
        self.store
            .read()
            .map_err(|_| ModelCallError::StorageIo("store lock poisoned".to_owned()))
    }

    fn write_store(&self) -> Result<RwLockWriteGuard<'_, ModelCallStore>, ModelCallError> {
        self.store
            .write()
            .map_err(|_| ModelCallError::StorageIo("store lock poisoned".to_owned()))
    }

    pub fn register_model(&self, spec: ModelEndpointSpec) -> Result<ModelEndpointSpec, ModelCallError> {
        if spec.model_id.trim().is_empty() || spec.provider_id.trim().is_empty() {
            return Err(ModelCallError::InvalidRequest(
                "modelId and providerId must be non-empty".to_owned(),
            ));
        }
        self.write_store()?.upsert_model(spec)
    }

    pub fn set_model_enabled(&self, model_id: &str, enabled: bool) -> Result<ModelEndpointSpec, ModelCallError> {
        self.write_store()?.set_model_enabled(model_id, enabled)
    }

    pub fn list_eligible_models(
        &self,
        capability: Option<ModelCapability>,
        include_disabled: bool,
    ) -> Result<Vec<ModelEndpointSpec>, ModelCallError> {
        let guard = self.read_store()?;
        Ok(guard
            .list_models()
            .into_iter()
            .filter(|m| include_disabled || m.enabled)
            .filter(|m| capability.is_none_or(|cap| m.supports(cap)))
            .collect())
    }

    pub fn get_record(&self, call_id: &str, account_id: Option<&str>) -> Result<ModelCallRecord, ModelCallError> {
        let guard = self.read_store()?;
        let Some(rec) = guard.get_record(call_id).cloned() else {
            return Err(ModelCallError::CallNotFound(call_id.to_owned()));
        };
        check_account(&rec, account_id)?;
        Ok(rec)
    }

    pub fn list_records(&self, account_id: Option<&str>) -> Result<Vec<ModelCallRecord>, ModelCallError> {
        Ok(self.read_store()?.list_records(account_id))
    }

    pub fn get_blob(&self, sha256: &str) -> Result<Option<StoredBlob>, ModelCallError> {
        self.read_store()?.get_blob(sha256)
    }

    pub fn cancel(&self, call_id: &str, account_id: Option<&str>) -> Result<ModelCallRecord, ModelCallError> {
        if let Ok(cancels) = self.cancels.lock()
            && let Some(tx) = cancels.get(call_id)
        {
            tx.send_replace(true);
        }
        let mut guard = self.write_store()?;
        let Some(mut rec) = guard.get_record(call_id).cloned() else {
            return Err(ModelCallError::CallNotFound(call_id.to_owned()));
        };
        check_account(&rec, account_id)?;
        if matches!(rec.status, ModelCallStatus::Pending | ModelCallStatus::Running) {
            rec.status = ModelCallStatus::Cancelled;
            rec.error_code = Some("cancelled".to_owned());
            rec.error_message = Some("model call cancelled".to_owned());
            rec.updated_at_ms = now_ms();
            guard.put_record(rec.clone())?;
        }
        Ok(rec)
    }

    pub async fn invoke_image_gen(&self, req: ImageGenRequest) -> Result<ModelCallRecord, ModelCallError> {
        validate_image_gen_request(&req)?;
        let req_meta = DispatchMeta {
            call_id: &req.call_id,
            account_id: &req.account_id,
            model_id: &req.model_id,
            capability: ModelCapability::ImageGen,
            consent: &req.cost_consent,
            explicit_retry: req.explicit_retry,
        };
        let (model, mut cancel_rx) = match self.prepare_dispatch(&req_meta)? {
            DispatchPlan::Existing(record) => return Ok(record),
            DispatchPlan::Dispatch { model, cancel_rx } => (model, cancel_rx),
        };

        let result = tokio::select! {
            () = wait_cancelled(&mut cancel_rx) => {
                self.remove_cancel_slot(&req.call_id);
                return self.get_record(&req.call_id, Some(&req.account_id));
            }
            res = self.provider.invoke_image_gen(&model, &req) => res,
        };
        self.remove_cancel_slot(&req.call_id);

        match result {
            Ok(out) => {
                if let Err(err) = validate_image_output(&model, &out.images) {
                    self.record_failure(&req.call_id, &err)?;
                    return Err(err);
                }
                let refs = self.store_images(&out.images)?;
                self.finalize_outcome(
                    &req.call_id,
                    ModelCallOutcome::ImageGen {
                        images: refs,
                        revised_prompt: out.revised_prompt,
                    },
                    out.usage,
                )
            }
            Err(err) => {
                self.record_failure(&req.call_id, &err)?;
                Err(err)
            }
        }
    }

    pub async fn invoke_classify(&self, req: ClassifyRequest) -> Result<ModelCallRecord, ModelCallError> {
        validate_classify_request(&req)?;
        let req_meta = DispatchMeta {
            call_id: &req.call_id,
            account_id: &req.account_id,
            model_id: &req.model_id,
            capability: ModelCapability::Classify,
            consent: &req.cost_consent,
            explicit_retry: req.explicit_retry,
        };
        let (model, mut cancel_rx) = match self.prepare_dispatch(&req_meta)? {
            DispatchPlan::Existing(record) => return Ok(record),
            DispatchPlan::Dispatch { model, cancel_rx } => (model, cancel_rx),
        };

        let result = tokio::select! {
            () = wait_cancelled(&mut cancel_rx) => {
                self.remove_cancel_slot(&req.call_id);
                return self.get_record(&req.call_id, Some(&req.account_id));
            }
            res = self.provider.invoke_classify(&model, &req) => res,
        };
        self.remove_cancel_slot(&req.call_id);

        match result {
            Ok(out) => {
                if let Err(err) = validate_classification_answers(&req, &out.answers) {
                    self.record_failure(&req.call_id, &err)?;
                    return Err(err);
                }
                self.finalize_outcome(
                    &req.call_id,
                    ModelCallOutcome::Classify { answers: out.answers },
                    out.usage,
                )
            }
            Err(err) => {
                self.record_failure(&req.call_id, &err)?;
                Err(err)
            }
        }
    }

    fn prepare_dispatch(&self, meta: &DispatchMeta<'_>) -> Result<DispatchPlan, ModelCallError> {
        let mut guard = self.write_store()?;
        if let Some(existing) = guard.get_record(meta.call_id).cloned() {
            check_account(&existing, Some(meta.account_id))?;
            if !meta.explicit_retry || existing.status == ModelCallStatus::Completed {
                return Ok(DispatchPlan::Existing(existing));
            }
        }
        let model = resolve_dispatch_model(&guard, meta)?;
        let record = build_running_record(guard.get_record(meta.call_id), meta, &model.model_id);
        guard.put_record(record)?;
        let cancel_rx = self.insert_cancel_slot(meta.call_id);
        Ok(DispatchPlan::Dispatch { model, cancel_rx })
    }

    fn store_images(&self, images: &[GeneratedImageBytes]) -> Result<Vec<super::types::ImageBlobRef>, ModelCallError> {
        let guard = self.read_store()?;
        let mut refs = Vec::with_capacity(images.len());
        for img in images {
            refs.push(guard.put_blob(&img.mime_type, &img.bytes)?);
        }
        Ok(refs)
    }

    fn finalize_outcome(
        &self,
        call_id: &str,
        outcome: ModelCallOutcome,
        usage: ModelCallUsage,
    ) -> Result<ModelCallRecord, ModelCallError> {
        let mut guard = self.write_store()?;
        let Some(mut rec) = guard.get_record(call_id).cloned() else {
            return Err(ModelCallError::CallNotFound(call_id.to_owned()));
        };
        if rec.status != ModelCallStatus::Running {
            return Ok(rec);
        }
        rec.status = ModelCallStatus::Completed;
        rec.outcome = Some(outcome);
        rec.usage = Some(usage);
        rec.error_code = None;
        rec.error_message = None;
        rec.updated_at_ms = now_ms();
        guard.put_record(rec.clone())?;
        Ok(rec)
    }

    fn record_failure(&self, call_id: &str, err: &ModelCallError) -> Result<(), ModelCallError> {
        let mut guard = self.write_store()?;
        if let Some(mut rec) = guard.get_record(call_id).cloned()
            && rec.status == ModelCallStatus::Running
        {
            rec.status = ModelCallStatus::Failed;
            rec.error_code = Some(err.code().to_owned());
            rec.error_message = Some(err.to_string());
            rec.updated_at_ms = now_ms();
            guard.put_record(rec)?;
        }
        Ok(())
    }

    fn insert_cancel_slot(&self, call_id: &str) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(false);
        if let Ok(mut cancels) = self.cancels.lock() {
            cancels.insert(call_id.to_owned(), tx);
        }
        rx
    }

    fn remove_cancel_slot(&self, call_id: &str) {
        if let Ok(mut cancels) = self.cancels.lock() {
            cancels.remove(call_id);
        }
    }
}

struct DispatchMeta<'a> {
    call_id: &'a str,
    account_id: &'a str,
    model_id: &'a str,
    capability: ModelCapability,
    consent: &'a CostConsent,
    explicit_retry: bool,
}

enum DispatchPlan {
    Existing(ModelCallRecord),
    Dispatch {
        model: ModelEndpointSpec,
        cancel_rx: watch::Receiver<bool>,
    },
}

fn check_account(rec: &ModelCallRecord, account_id: Option<&str>) -> Result<(), ModelCallError> {
    if let Some(acc) = account_id
        && rec.account_id != acc
    {
        return Err(ModelCallError::AccountChanged {
            expected: rec.account_id.clone(),
            actual: acc.to_owned(),
        });
    }
    Ok(())
}

fn resolve_dispatch_model(
    store: &ModelCallStore,
    meta: &DispatchMeta<'_>,
) -> Result<ModelEndpointSpec, ModelCallError> {
    let Some(model) = store.get_model(meta.model_id).cloned() else {
        return Err(ModelCallError::ModelNotFound(meta.model_id.to_owned()));
    };
    if !model.enabled {
        return Err(ModelCallError::ModelDisabled(meta.model_id.to_owned()));
    }
    if !model.supports(meta.capability) {
        return Err(ModelCallError::CapabilityMismatch {
            model_id: model.model_id,
            required: meta.capability,
            declared: model.capabilities,
        });
    }
    check_cost_consent(&model, meta.consent)?;
    Ok(model)
}

fn build_running_record(prev: Option<&ModelCallRecord>, meta: &DispatchMeta<'_>, model_id: &str) -> ModelCallRecord {
    let ts = now_ms();
    ModelCallRecord {
        call_id: meta.call_id.to_owned(),
        account_id: meta.account_id.to_owned(),
        model_id: model_id.to_owned(),
        capability: meta.capability,
        status: ModelCallStatus::Running,
        dispatch_count: prev.map_or(0, |r| r.dispatch_count).saturating_add(1),
        cost_consent: meta.consent.clone(),
        outcome: None,
        usage: None,
        error_code: None,
        error_message: None,
        created_at_ms: prev.map_or(ts, |r| r.created_at_ms),
        updated_at_ms: ts,
    }
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn check_cost_consent(model: &ModelEndpointSpec, consent: &CostConsent) -> Result<(), ModelCallError> {
    if !consent.accepted {
        return Err(ModelCallError::CostConsentRequired(format!(
            "model {} requires explicit cost consent (estimated {} micro-USD)",
            model.model_id, model.estimated_cost_usd_micros
        )));
    }
    if let Some(max_micros) = consent.max_cost_usd_micros
        && model.estimated_cost_usd_micros > max_micros
    {
        return Err(ModelCallError::CostConsentRequired(format!(
            "estimated cost {} exceeds consented cap {}",
            model.estimated_cost_usd_micros, max_micros
        )));
    }
    Ok(())
}

fn validate_image_gen_request(req: &ImageGenRequest) -> Result<(), ModelCallError> {
    if req.call_id.trim().is_empty() || req.account_id.trim().is_empty() {
        return Err(ModelCallError::InvalidRequest(
            "callId and accountId must be non-empty".to_owned(),
        ));
    }
    let prompt = req.prompt.trim();
    if prompt.is_empty() {
        return Err(ModelCallError::BoundsViolation("prompt must be non-empty".to_owned()));
    }
    if prompt.len() > DEFAULT_MAX_PROMPT_BYTES {
        return Err(ModelCallError::BoundsViolation(format!(
            "prompt length {} exceeds limit {DEFAULT_MAX_PROMPT_BYTES}",
            prompt.len()
        )));
    }
    Ok(())
}

fn validate_classify_request(req: &ClassifyRequest) -> Result<(), ModelCallError> {
    if req.call_id.trim().is_empty() || req.account_id.trim().is_empty() {
        return Err(ModelCallError::InvalidRequest(
            "callId and accountId must be non-empty".to_owned(),
        ));
    }
    if req.questions.is_empty() {
        return Err(ModelCallError::BoundsViolation(
            "classify requires at least one question".to_owned(),
        ));
    }
    for q in &req.questions {
        if q.id.trim().is_empty() || q.allowed_labels.is_empty() {
            return Err(ModelCallError::BoundsViolation(
                "each classification question must have a non-empty id and allowedLabels".to_owned(),
            ));
        }
    }
    Ok(())
}

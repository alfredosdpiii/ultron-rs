use super::service::ModelCallService;
use super::types::{ClassifyRequest, ImageGenRequest, ModelCallError, ModelCallRecord};
use crate::ShareRole;
use crate::turn::{FnToolHandler, ThingToolRegistry, ToolCallRequest, ToolDefinition, ToolDispatcher, TurnError};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;
use tokio::sync::watch;

pub const MODEL_TOOL_GENERATE_IMAGE: &str = "generate_image";
pub const MODEL_TOOL_CLASSIFY: &str = "classify";

async fn await_or_cancel<F>(
    svc: Arc<ModelCallService>,
    call_id: String,
    account_id: String,
    mut cancel: watch::Receiver<bool>,
    work: F,
) -> Result<Value, String>
where
    F: Future<Output = Result<ModelCallRecord, ModelCallError>>,
{
    let cancel_watch = async move {
        while !*cancel.borrow() {
            if cancel.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        drop(svc.cancel(&call_id, Some(&account_id)));
    };
    tokio::select! {
        () = cancel_watch => Err("cancelled".to_owned()),
        res = work => match res {
            Ok(record) => serde_json::to_value(record).map_err(|e| e.to_string()),
            Err(err) => Err(format!("{}: {}", err.code(), err)),
        }
    }
}

pub fn register_model_call_tools(
    registry: &ThingToolRegistry,
    service: Arc<ModelCallService>,
) -> Result<(), TurnError> {
    let img_svc = Arc::clone(&service);
    let img_def = ToolDefinition {
        name: MODEL_TOOL_GENERATE_IMAGE.to_owned(),
        namespace: "pi.model-tools".to_owned(),
        description: "Generate images using a capability-filtered image model with explicit cost consent.".to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["callId", "accountId", "modelId", "prompt", "costConsent"],
            "properties": {
                "callId": { "type": "string" },
                "accountId": { "type": "string" },
                "modelId": { "type": "string" },
                "prompt": { "type": "string" },
                "aspectRatio": { "type": "string" },
                "size": { "type": "string" },
                "costConsent": { "type": "object" },
                "explicitRetry": { "type": "boolean" }
            }
        }),
        required_role: ShareRole::Editor,
        has_external_side_effect: true,
        default_timeout_ms: 60_000,
    };
    registry.register(
        img_def,
        Arc::new(FnToolHandler::new(
            move |req: ToolCallRequest, cancel: watch::Receiver<bool>| {
                let svc = Arc::clone(&img_svc);
                Box::pin(async move {
                    let parsed: ImageGenRequest = serde_json::from_value(req.arguments).map_err(|e| e.to_string())?;
                    let cid = parsed.call_id.clone();
                    let acc = parsed.account_id.clone();
                    await_or_cancel(Arc::clone(&svc), cid, acc, cancel, svc.invoke_image_gen(parsed)).await
                })
            },
        )),
    )?;

    let cls_def = ToolDefinition {
        name: MODEL_TOOL_CLASSIFY.to_owned(),
        namespace: "pi.model-tools".to_owned(),
        description: "Run structured classification using a capability-filtered classifier model.".to_owned(),
        input_schema: json!({
            "type": "object",
            "required": ["callId", "accountId", "modelId", "state", "questions", "costConsent"],
            "properties": {
                "callId": { "type": "string" },
                "accountId": { "type": "string" },
                "modelId": { "type": "string" },
                "state": {},
                "questions": { "type": "array" },
                "costConsent": { "type": "object" },
                "explicitRetry": { "type": "boolean" }
            }
        }),
        required_role: ShareRole::Viewer,
        has_external_side_effect: true,
        default_timeout_ms: 30_000,
    };
    registry.register(
        cls_def,
        Arc::new(FnToolHandler::new(
            move |req: ToolCallRequest, cancel: watch::Receiver<bool>| {
                let svc = Arc::clone(&service);
                Box::pin(async move {
                    let parsed: ClassifyRequest = serde_json::from_value(req.arguments).map_err(|e| e.to_string())?;
                    let cid = parsed.call_id.clone();
                    let acc = parsed.account_id.clone();
                    await_or_cancel(Arc::clone(&svc), cid, acc, cancel, svc.invoke_classify(parsed)).await
                })
            },
        )),
    )
}

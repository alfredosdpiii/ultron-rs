pub mod http;
pub mod provider;
pub mod service;
pub mod store;
pub mod tools;
pub mod types;

pub use http::{
    MODEL_CALLS_BLOBS_PATH, MODEL_CALLS_CANCEL_PATH, MODEL_CALLS_CLASSIFY_PATH, MODEL_CALLS_IMAGE_GEN_PATH,
    MODEL_CALLS_MODELS_PATH, MODEL_CALLS_MODELS_TOGGLE_PATH, MODEL_CALLS_RECORDS_PATH, register_model_call_routes,
};
pub use provider::{
    BoxModelFuture, GeneratedImageBytes, HttpModelToolProvider, ModelToolProvider, ProviderClassifyResult,
    ProviderImageGenResult, validate_classification_answers, validate_image_output,
};
pub use service::ModelCallService;
pub use store::{ModelCallStore, StoredBlob};
pub use tools::{MODEL_TOOL_CLASSIFY, MODEL_TOOL_GENERATE_IMAGE, register_model_call_tools};
pub use types::{
    ClassificationAnswer, ClassifyQuestion, ClassifyRequest, CostConsent, DEFAULT_ALLOWED_IMAGE_MIMES,
    DEFAULT_MAX_IMAGE_BYTES, DEFAULT_MAX_PROMPT_BYTES, DEFAULT_PROVIDER_TIMEOUT_MS, ImageBlobRef, ImageGenRequest,
    ModelCallError, ModelCallOutcome, ModelCallRecord, ModelCallStatus, ModelCallUsage, ModelCapability,
    ModelEndpointSpec,
};

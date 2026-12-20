//! Built-in model catalog, `models.json` loader and schema validator, remote catalog refresh,
//! model registry composition, CLI/scope model resolver, constrained sampling, and image models.

#![forbid(unsafe_code)]

pub mod claude_code;
pub mod claude_subscription_catalog;
pub mod constrained;
pub mod images;
pub mod model_config;
pub mod model_refresh;
pub mod model_registry;
pub mod model_resolver;
pub mod models;

pub use images::{AssistantImages, ImagesContent, ImagesContext, ImagesModel, ImagesOptions};
pub use model_config::ModelConfig;
pub use model_registry::{ModelRegistry, RequestAuth, prepare_request};
pub use model_resolver::{CliModel, InitialSettings, ParsedModel, ScopedModel};
pub use models::{builtin_model, builtin_models, builtin_providers, calculate_cost};

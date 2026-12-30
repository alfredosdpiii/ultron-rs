pub mod apply;
pub mod caller;
pub mod closure;
pub mod manifest;
pub mod policy;

pub use apply::{ApplyDiff, BaseBuildFingerprint, PluginSnapshot, plan_apply_diff};
pub use caller::{CallContext, CallerIdentity, CancelToken, FacetError};
pub use closure::{
    ActivationPlan, ActivationStage, ContractRequirement, PluginNode, check_schema_compatibility, plan_activation,
};
pub use manifest::{PluginManifestSpec, parse_manifest_json, validate_manifest};
pub use policy::{
    AdminSource, BASE_REQUIRED, BaseJob, CompiledPattern, FacetKind, PluginPolicy, PluginPolicyProblem,
    PolicyCandidate, PolicyEvaluation, PolicyNames, RequiredPlugins, RequiredWhy, base_job_for, evaluate_policy,
};

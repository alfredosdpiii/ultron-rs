//! Layered configuration formats, redacted snapshots, precedence merging, and origin attribution.

pub mod format;
pub mod origin;
pub mod snapshot;

pub use format::{ConfigFormat, ParseDiagnostic, ParseErrorKind, ParsedConfig, parse_config_text};
pub use origin::{
    LayeredState, MergedConfig, config_origin, config_origin_in_order, decides_pointer, merge_json_values,
    merge_layer_sources, merge_layers, pointer_of, segments_of, value_at,
};
pub use snapshot::{
    CONFIG_LAYERS, ConfigDiagnostic, ConfigDisplay, ConfigEntry, ConfigLayer, ConfigOrigin, ConfigSnapshot,
    ConfigSource, DiagnosticSeverity, DisplayRule, LayerApplied, LayerRead, LayerSourceValue, OwnerAck, PolicyLock,
    TrustStatus,
};

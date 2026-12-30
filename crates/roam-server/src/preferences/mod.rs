//! Versioned per-principal preferences, optimistic revision reconciliation, `v1 -> v2`
//! schema migrations, layered `keybindings.json` resolution, and authenticated HTTP routes.

pub mod http;
pub mod keybindings;
pub mod store;

pub use http::{
    COMMANDS_BINDINGS_PATH, COMMANDS_KEYBINDINGS_JSON_PATH, COMMANDS_RESET_PATH, PREFERENCES_MIGRATE_PATH,
    PREFERENCES_PATH, register_preferences_routes,
};
pub use keybindings::{
    CommandDefault, CommandScope, KeyPlatform, KeybindingChange, KeybindingConflict, KeybindingsLayerMap,
    ResolvedBinding, ResolvedKeybindings, RestrictedControlPolicy, default_command_catalog, is_reserved_chord,
    normalize_chord, parse_keybindings_json, resolve_chord_for_platform, resolve_keybindings, validate_layer_map,
};
pub use store::{
    CURRENT_SCHEMA_VERSION, PreferenceError, PreferenceMigrationReport, PreferenceRecord, PreferenceWrite,
    PreferencesStore,
};

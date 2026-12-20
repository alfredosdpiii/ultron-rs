//! Pinned native routes for `claude-subscription`, re-exported from [`ai_catalog`].

pub use ai_catalog::claude_subscription_catalog::{
    ACCESS_GATED, ALIASES, API, CONTEXT_WINDOWS, LONG, LONG_MAX_OUTPUT, LONG_WINDOW,
    MANDATORY_THINKING, MIN_CLI_VERSIONS, NO_ADAPTIVE_THINKING, PLAIN_MAX_OUTPUT, PLAIN_WINDOW,
    PROVIDER, UPSTREAM, accepts_thinking_disable, canonical, catalog_label, context_window,
    interned, model, native_model, pinned_routes, pinned_window, supports_adaptive_thinking,
    valid_id, version_hint,
};

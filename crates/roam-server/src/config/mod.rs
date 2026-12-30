//! Server-side layered config trust walking, reading, half-write settling, and revision publishing.

pub mod private_dir;
pub mod publisher;
pub mod reader;
pub mod trust_walk;

pub use private_dir::{
    check_own_place, detect_user_private_group, ensure_private_dir, parse_private_group, verify_private_dir_0700,
};
pub use publisher::{
    ConfigCommandReport, ConfigPublisher, ConfigUpdateEvent, DEFAULT_CHECK_TIMEOUT, DEFAULT_WATCH_INTERVAL,
    SyncOwnerHandler,
};
pub use reader::{
    COMPAT_CONFIG_FILE, ConfigEnv, ConfigError, ConfigFileSpec, ConfigReader, DEFAULT_LINUX_DEVICE_POLICY_DIR,
    DEFAULT_MACOS_DEVICE_POLICY_DIR, LayerAttempt, POLICY_DROPIN_DIR, PRIMARY_CONFIG_FILE, ResolvedFile,
    SETTLE_POLL_INTERVAL, SETTLE_WINDOW, discover_layer_sources, observe_layer_once, observe_layer_settled,
};
pub use trust_walk::{
    AncestorWalk, Ownership, PosixConfigTrustWalker, TrustError, device_policy_trust_policy,
    device_policy_trust_policy_with_owners, distrust, user_trust_policy,
};

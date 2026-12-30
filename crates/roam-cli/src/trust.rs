//! Re-exports the shared Gate C POSIX symlink-ancestor config trust walker from `roam_server`.

pub use roam_server::config::{
    AncestorWalk, Ownership, PosixConfigTrustWalker, TrustError, check_own_place, detect_user_private_group,
    device_policy_trust_policy, device_policy_trust_policy_with_owners, distrust, ensure_private_dir,
    parse_private_group, user_trust_policy, verify_private_dir_0700,
};

//! Machine authorization rules (`MachineAccess`, `MachineRule`), protected path containment,
//! and POSIX/Windows path normalization and shell quoting.

pub mod access;
pub mod paths;

pub use access::{MachineAccessError, MachineRow, MachineRule, THIS_DEVICE_KIND, THIS_DEVICE_LABEL, access_of_ticks};
pub use paths::{
    PathRuleError, PiFolders, ProtectedPaths, normalize_lexical_path, normalize_platform_path, pi_folders_on,
    platform_path_is_within, resolve_best_effort, shell_quote_posix, shell_quote_windows,
};

//! Server-side secret vault custody (`FileVaultBackend`, `OsKeychainBackend`), SQLite encrypted
//! value store (`SecretVault`), backup exclusion policy, and atomic crash-safe migration.

pub mod backend;
pub mod file_backend;
pub mod os_keychain;
pub mod store;

pub use backend::{
    FILE_VAULT_KIND, OS_KEYCHAIN_KIND, PendingMigrationSummary, SecretReference, VaultBackend, VaultBackendKind,
    VaultHealthSnapshot, VaultHealthState, is_backup_excluded,
};
pub use file_backend::FileVaultBackend;
pub use os_keychain::{InMemoryKeychainDriver, KeychainDriver, OsKeychainBackend, SystemKeychainDriver};
pub use store::{MigrationFaultHook, MigrationReport, SecretVault};

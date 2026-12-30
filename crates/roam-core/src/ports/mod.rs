pub mod access;
pub mod machine;
pub mod plugins;
pub mod secrets;
pub mod security;
pub mod session_storage;
pub mod storage;

pub use access::{
    AccessDecision, AccessHandle, AgentElevation, DecidingRow, Elevation, PluginRole, Role, RoleAnswer, StoredElevation,
};
pub use machine::{
    ForwardCarrier, ForwardOpen, ForwardPublic, ForwardRecord, Machine, MachineAccess, MachineConnector, MachineDenial,
    MachineHost, MachinePlatform, MachineStatus, PortCarrier,
};
pub use plugins::{
    BoxFuture, BuiltInServerFacet, BuiltInWorkerFacet, CallId, CapabilityDescriptor, CapabilityKind, ChordTxHandle,
    CompatibilityChange, CompatibilityHistory, CompatibilitySide, CompatibilityVersion, Generation, GuestCall,
    GuestOffers, GuestReply, GuestStoreCallback, MANIFEST_DESCRIPTION_MAX_LEN, MANIFEST_FILE_MAX_BYTES,
    MANIFEST_NAME_MAX_LEN, MANIFEST_TITLE_MAX_LEN, MANIFEST_VERSION_MAX_LEN, MigrateChunkReply, MigrateChunkReq,
    Offers, Permit, PluginDefault, PluginManifest, PluginOrigin, ServerRegistrar, StagedWrite, ThirdPartyNodeHost,
    WorkerRegistrar,
};
pub use secrets::{MAX_SECRET_VALUE_BYTES, SECRET_FINGERPRINT_HEX_LEN, Sealed, SecretVault, check_secret_value_size};
pub use security::{
    AdmittedOrigin, ConfigTrustPolicy, ConfigTrustWalker, FileStamp, HttpAdmissionDecision, HttpAdmissionPolicy,
    HttpAdmissionRequest, LINUX_SUN_PATH_MAX, LocalSocketConfig, LocalSocketEndpoint, MACOS_SUN_PATH_MAX,
    MAX_SYMLINK_HOPS, PRIVATE_DIR_MODE, PeerCredentials, TrustRole, VerifiedFileRead,
};
pub use session_storage::{
    BranchScanQuery, CommitReceipt, DurableBackingMode, MAIN_BRANCH, PortResult, SessionForkOptions, SessionLocator,
    SessionMetadata, SessionRepositoryPort, SessionStoragePort, SessionSummary, SharedSessionStorage, StoragePortError,
    StorageWriteOp, StoredListItem, StoredScalar, ns,
};
pub use storage::{
    BatchReceipt, CHORD_MIGRATION_CHUNK_SIZE, CHORD_ROW_VERSION_COLUMN, CHORD_SQLITE_SCHEMA_VERSION,
    CHORD_SYSTEM_TABLES, CHORD_WAL_AUTOCHECKPOINT_PAGES, ChordStoreConfig, CommitBatch, CommitResult,
    DURABLE_SQLITE_SCHEMA_VERSION, DurableStoragePort, DurableSubmissionRecord, DurableTaskRecord, SubmissionType,
    TaskSignalWait, TaskState, validate_durable_plain_text,
};

macro_rules! assert_send_sync_traits {
    ($($trait_path:path),* $(,)?) => {
        const _: fn() = || {
            fn check<T: ?Sized + Send + Sync>() {}
            $(check::<dyn $trait_path>();)*
        };
    };
}

assert_send_sync_traits!(
    BuiltInServerFacet,
    BuiltInWorkerFacet,
    ThirdPartyNodeHost,
    SessionStoragePort,
    SessionRepositoryPort,
    DurableStoragePort,
    LocalSocketEndpoint,
    ConfigTrustWalker,
    HttpAdmissionPolicy,
    AccessHandle,
    Machine,
    MachineConnector,
    PortCarrier,
    SecretVault,
);
